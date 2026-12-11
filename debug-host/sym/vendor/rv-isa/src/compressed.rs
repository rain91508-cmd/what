//! Extensión C: instrucciones comprimidas de 16 bits (RV32C y RV64C sin coma flotante).
//!
//! Cada comprimida es una forma corta de una instrucción de 32 bits. La tabla
//! [`COMPRESSED_INSTRUCTIONS`] dice, para cada una, qué bits la identifican, dónde van sus
//! registros, cómo se reparten los bits del inmediato y en qué se expande; el decodificador, el
//! codificador, el ensamblador y la chuleta salen de ella (ADR 0007).

use serde::Serialize;

use crate::instruction::{DecodeError, EncodeError, Instruction};
use crate::isa::Base;
use crate::register::{Reg, RegisterStyle};
use crate::table::{Mnemonic, Operands};

/// Comprimidas admitidas. El orden coincide con el de [`COMPRESSED_INSTRUCTIONS`]; un test lo
/// vigila.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CMnemonic {
    CAddi4spn,
    CLw,
    CSw,
    CNop,
    CAddi,
    CJal,
    CLi,
    CAddi16sp,
    CLui,
    CSrli,
    CSrai,
    CAndi,
    CSub,
    CXor,
    COr,
    CAnd,
    CJ,
    CBeqz,
    CBnez,
    CSlli,
    CLwsp,
    CJr,
    CMv,
    CEbreak,
    CJalr,
    CAdd,
    CSwsp,
    // Solo RV64. Van al final para no mover los índices de las de RV32.
    CLd,
    CSd,
    CAddiw,
    CSubw,
    CAddw,
    CLdsp,
    CSdsp,
}

/// Bases en las que existe una comprimida: `c.jal` solo en RV32 (en RV64 su hueco es
/// `c.addiw`) y las de doble palabra y las `*w` solo en RV64.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CBases {
    Both,
    Rv32Only,
    Rv64Only,
}

impl CBases {
    pub fn contains(self, base: Base) -> bool {
        match self {
            CBases::Both => true,
            CBases::Rv32Only => base == Base::Rv32,
            CBases::Rv64Only => base == Base::Rv64,
        }
    }
}

/// Bits fijos e inmediato de una comprimida en una base. Solo los desplazamientos cambian de
/// forma con la base: en RV64 el bit 12 deja de ser un cero obligatorio y pasa a ser `shamt[5]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CForm {
    pub fixed: &'static [FixedBits],
    pub immediate: Option<CImmediate>,
}

/// Formatos de 16 bits de la especificación.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CFormat {
    Cr,
    Ci,
    Css,
    Ciw,
    Cl,
    Cs,
    Ca,
    Cb,
    Cj,
}

/// Dónde va un registro dentro de la palabra de 16 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CRegField {
    /// Bits 11..7: cualquiera de los 32 registros.
    Bits11To7,
    /// Bits 6..2: cualquiera de los 32 registros.
    Bits6To2,
    /// Bits 9..7: solo de x8 a x15.
    Bits9To7,
    /// Bits 4..2: solo de x8 a x15.
    Bits4To2,
}

impl CRegField {
    pub fn high(self) -> u8 {
        match self {
            CRegField::Bits11To7 => 11,
            CRegField::Bits6To2 => 6,
            CRegField::Bits9To7 => 9,
            CRegField::Bits4To2 => 4,
        }
    }

    pub fn low(self) -> u8 {
        match self {
            CRegField::Bits11To7 | CRegField::Bits9To7 => 7,
            CRegField::Bits6To2 | CRegField::Bits4To2 => 2,
        }
    }

    /// Los campos de tres bits (rd', rs1', rs2') solo llegan a x8..x15.
    pub fn is_prime(self) -> bool {
        matches!(self, CRegField::Bits9To7 | CRegField::Bits4To2)
    }

    fn read(self, half: u16) -> Reg {
        let value = u32::from(bits16(half, self.high(), self.low()));
        Reg::from_field(if self.is_prime() { value + 8 } else { value })
    }

    /// Bits del registro ya colocados, o `None` si el campo no puede representarlo.
    fn write(self, reg: Reg) -> Option<u16> {
        let index = u16::try_from(reg.index()).ok()?;
        let value = if self.is_prime() {
            if !(8..=15).contains(&index) {
                return None;
            }
            index - 8
        } else {
            index
        };
        Some(value << self.low())
    }
}

/// Qué registros admite un campo además de lo que permita su anchura. Los valores excluidos son
/// formas HINT o reservadas, que rvscope trata como ilegales (ADR 0007).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegRule {
    Any,
    NotZero,
    NotZeroNorSp,
}

impl RegRule {
    fn allows(self, reg: Reg) -> bool {
        match self {
            RegRule::Any => true,
            RegRule::NotZero => reg != Reg::ZERO,
            RegRule::NotZeroNorSp => reg != Reg::ZERO && reg != Reg::SP,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CRegSlot {
    pub field: CRegField,
    pub rule: RegRule,
}

/// Bits `high..=low` que valen siempre `value` en esta instrucción.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FixedBits {
    pub high: u8,
    pub low: u8,
    pub value: u16,
}

/// Los bits `high..=low` de la palabra son los bits del inmediato que empiezan en `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ImmPiece {
    pub high: u8,
    pub low: u8,
    pub to: u8,
}

/// Inmediato repartido en trozos. Los trozos cubren sin huecos desde el bit de la escala (los de
/// debajo valen cero: desplazamientos múltiplos de 2, 4…) hasta el más alto.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CImmediate {
    pub pieces: &'static [ImmPiece],
    pub signed: bool,
    /// Cero es una forma HINT o reservada, así que no es válido.
    pub nonzero: bool,
}

impl CImmediate {
    /// Bits del inmediato contando los de la escala.
    pub fn width(&self) -> u32 {
        self.pieces
            .iter()
            .map(|piece| u32::from(piece.to + piece.high - piece.low) + 1)
            .max()
            .unwrap_or(0)
    }

    /// Múltiplo del que tiene que ser el valor.
    pub fn scale(&self) -> i64 {
        let lowest = self.pieces.iter().map(|piece| piece.to).min().unwrap_or(0);
        1i64 << lowest
    }

    /// Valores mínimo y máximo representables.
    pub fn range(&self) -> (i64, i64) {
        let width = self.width();
        if self.signed {
            let half = 1i64 << (width - 1);
            (-half, half - self.scale())
        } else {
            (0, (1i64 << width) - self.scale())
        }
    }

    fn extract(&self, half: u16) -> i32 {
        let mut value = 0u32;
        for piece in self.pieces {
            value |= u32::from(bits16(half, piece.high, piece.low)) << piece.to;
        }
        if self.signed {
            let shift = 32 - self.width();
            ((value << shift) as i32) >> shift
        } else {
            value as i32
        }
    }

    /// Bits del inmediato ya colocados. Quien llama ya comprobó rango y escala.
    fn insert(&self, value: i32) -> u16 {
        let value = value as u32;
        let mut half = 0u16;
        for piece in self.pieces {
            let width = u32::from(piece.high - piece.low) + 1;
            let chunk = (value >> piece.to) & ((1 << width) - 1);
            half |= (chunk as u16) << piece.low;
        }
        half
    }
}

/// Forma de los operandos en ensamblador, con la sintaxis de gas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum COperands {
    /// Sin operandos.
    None,
    /// `rd, rs2`
    RdRs2,
    /// `rd, imm`
    RdImm,
    /// `sp, imm`: el registro está fijo, pero gas lo pide escrito.
    SpImm,
    /// `rd, sp, imm`
    RdSpImm,
    /// `rd, offset(rs1)`
    RdOffsetRs1,
    /// `rs2, offset(rs1)`
    Rs2OffsetRs1,
    /// `rd, offset(sp)`
    RdOffsetSp,
    /// `rs2, offset(sp)`
    Rs2OffsetSp,
    /// `rs1, etiqueta`
    Rs1Target,
    /// `etiqueta`
    Target,
    /// `rs1`
    Rs1,
}

/// De dónde sale cada registro de la instrucción expandida.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Rd,
    Rs1,
    Rs2,
    Fixed(Reg),
}

/// Instrucción de 32 bits equivalente. El inmediato es el mismo valor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Expansion {
    pub mnemonic: Mnemonic,
    pub rd: Source,
    pub rs1: Source,
    pub rs2: Source,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct CompressedSpec {
    pub mnemonic: CMnemonic,
    pub name: &'static str,
    pub format: CFormat,
    pub operands: COperands,
    /// Bits que identifican la instrucción, incluidos el cuadrante (1..0) y `funct3` (15..13).
    pub fixed: &'static [FixedBits],
    pub rd: Option<CRegSlot>,
    pub rs1: Option<CRegSlot>,
    pub rs2: Option<CRegSlot>,
    pub immediate: Option<CImmediate>,
    pub expansion: Expansion,
    /// Qué hace, en una frase.
    pub summary: &'static str,
    pub bases: CBases,
    /// Forma en RV64 cuando no es la de `fixed` e `immediate`.
    pub rv64: Option<CForm>,
}

impl CompressedSpec {
    pub fn available_in(&self, base: Base) -> bool {
        self.bases.contains(base)
    }

    /// La base en la que se enseña en la chuleta: RV32 salvo las que solo existen en RV64.
    pub fn home_base(&self) -> Base {
        match self.bases {
            CBases::Rv64Only => Base::Rv64,
            CBases::Both | CBases::Rv32Only => Base::Rv32,
        }
    }

    pub fn form(&self, base: Base) -> CForm {
        match (base, self.rv64) {
            (Base::Rv64, Some(form)) => form,
            _ => CForm {
                fixed: self.fixed,
                immediate: self.immediate,
            },
        }
    }

    /// Sintaxis completa, p. ej. `c.addi rd, imm`. Los registros de tres bits llevan prima.
    pub fn syntax(&self) -> String {
        let reg = |slot: Option<CRegSlot>, name: &str| self.slot_name(slot, name);
        let imm = self.immediate_kind();
        let rd = reg(self.rd, "rd");
        let rs1 = reg(self.rs1, "rs1");
        let rs2 = reg(self.rs2, "rs2");
        let operands = match self.operands {
            COperands::None => String::new(),
            COperands::RdRs2 => format!("{rd}, {rs2}"),
            COperands::RdImm => format!("{rd}, {imm}"),
            COperands::SpImm => format!("sp, {imm}"),
            COperands::RdSpImm => format!("{rd}, sp, {imm}"),
            COperands::RdOffsetRs1 => format!("{rd}, {imm}({rs1})"),
            COperands::Rs2OffsetRs1 => format!("{rs2}, {imm}({rs1})"),
            COperands::RdOffsetSp => format!("{rd}, {imm}(sp)"),
            COperands::Rs2OffsetSp => format!("{rs2}, {imm}(sp)"),
            COperands::Rs1Target => format!("{rs1}, label"),
            COperands::Target => "label".to_owned(),
            COperands::Rs1 => rs1,
        };
        if operands.is_empty() {
            self.name.to_owned()
        } else {
            format!("{} {operands}", self.name)
        }
    }

    /// Instrucción equivalente con los nombres de los operandos, p. ej. `addi rd, rd, nzimm`.
    pub fn expansion_syntax(&self) -> String {
        let syntax = self.syntax();
        let imm = syntax
            .split([' ', ',', '('])
            .find(|word| word.ends_with("imm"))
            .unwrap_or("imm")
            .to_owned();
        let name = |source: Source| match source {
            Source::Rd => self.slot_name(self.rd, "rd"),
            // En los formatos de dos operandos rs1 es el mismo campo que rd.
            Source::Rs1 if self.tied() => self.slot_name(self.rd, "rd"),
            Source::Rs1 => self.slot_name(self.rs1, "rs1"),
            Source::Rs2 => self.slot_name(self.rs2, "rs2"),
            Source::Fixed(reg) => reg.abi_name().to_owned(),
        };
        let expansion = self.expansion;
        let base = expansion.mnemonic.spec();
        let (rd, rs1, rs2) = (name(expansion.rd), name(expansion.rs1), name(expansion.rs2));
        let offset = if self.immediate.is_some() {
            imm.as_str()
        } else {
            "0"
        };
        let operands = match base.operands {
            Operands::RdRs1Rs2 => format!("{rd}, {rs1}, {rs2}"),
            Operands::RdRs1Imm | Operands::RdRs1Shamt => format!("{rd}, {rs1}, {offset}"),
            Operands::RdOffsetRs1 => format!("{rd}, {offset}({rs1})"),
            Operands::Rs2OffsetRs1 => format!("{rs2}, {offset}({rs1})"),
            Operands::Rs1Rs2Target => format!("{rs1}, {rs2}, label"),
            Operands::RdUpper => format!("{rd}, {offset}"),
            Operands::RdTarget => format!("{rd}, label"),
            Operands::Fence | Operands::None => String::new(),
        };
        if operands.is_empty() {
            base.name.to_owned()
        } else {
            format!("{} {operands}", base.name)
        }
    }

    /// Cómo llama la especificación al inmediato según sea con signo y pueda valer cero:
    /// `imm`, `uimm`, `nzimm` o `nzuimm`.
    pub fn immediate_kind(&self) -> &'static str {
        match self.immediate {
            Some(immediate) if immediate.nonzero => {
                if immediate.signed {
                    "nzimm"
                } else {
                    "nzuimm"
                }
            }
            Some(immediate) if !immediate.signed => "uimm",
            _ => "imm",
        }
    }

    /// rd y rs1 son el mismo campo: la instrucción lee y escribe el mismo registro.
    pub fn tied(&self) -> bool {
        matches!((self.rd, self.rs1), (Some(rd), Some(rs1)) if rd.field == rs1.field)
    }

    pub(crate) fn slot_name(&self, slot: Option<CRegSlot>, name: &str) -> String {
        match slot {
            Some(slot) if slot.field.is_prime() => format!("{name}'"),
            _ => name.to_owned(),
        }
    }

    fn matches(&self, half: u16, base: Base) -> bool {
        if !self.available_in(base) {
            return false;
        }
        let form = self.form(base);
        let fixed = form
            .fixed
            .iter()
            .all(|bits| bits16(half, bits.high, bits.low) == bits.value);
        let registers = [self.rd, self.rs1, self.rs2]
            .into_iter()
            .flatten()
            .all(|slot| slot.rule.allows(slot.field.read(half)));
        let immediate = form
            .immediate
            .is_none_or(|immediate| !immediate.nonzero || immediate.extract(half) != 0);
        fixed && registers && immediate
    }
}

impl CMnemonic {
    pub fn spec(self) -> &'static CompressedSpec {
        &COMPRESSED_INSTRUCTIONS[self as usize]
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }
}

/// Busca una comprimida por su nombre (`c.addi`…), sin distinguir mayúsculas.
pub fn find_compressed(name: &str) -> Option<&'static CompressedSpec> {
    COMPRESSED_INSTRUCTIONS
        .iter()
        .find(|spec| spec.name.eq_ignore_ascii_case(name))
}

/// Comprimida con sus operandos. Los registros que no usa valen `x0`; `imm` es el valor que
/// usa el hardware, como en [`Instruction`] (en `c.lui`, ya desplazado 12 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct CompressedInstruction {
    pub mnemonic: CMnemonic,
    pub rd: Reg,
    pub rs1: Reg,
    pub rs2: Reg,
    pub imm: i32,
}

impl CompressedInstruction {
    pub fn new(mnemonic: CMnemonic, rd: Reg, rs1: Reg, rs2: Reg, imm: i32) -> Self {
        CompressedInstruction {
            mnemonic,
            rd,
            rs1,
            rs2,
            imm,
        }
    }

    pub fn spec(&self) -> &'static CompressedSpec {
        self.mnemonic.spec()
    }

    /// Decodifica una media palabra de RV32C.
    pub fn decode(half: u16) -> Result<CompressedInstruction, DecodeError> {
        CompressedInstruction::decode_for(half, Base::Rv32)
    }

    /// Decodifica una media palabra de la extensión C sobre `base`: el mismo patrón es `c.jal`
    /// en RV32 y `c.addiw` en RV64, y lo reservado en una base puede ser legal en la otra.
    pub fn decode_for(half: u16, base: Base) -> Result<CompressedInstruction, DecodeError> {
        let spec = COMPRESSED_INSTRUCTIONS
            .iter()
            .find(|spec| spec.matches(half, base))
            .ok_or(DecodeError::IllegalCompressed(half))?;
        let read = |slot: Option<CRegSlot>| slot.map_or(Reg::ZERO, |slot| slot.field.read(half));
        let imm = spec
            .form(base)
            .immediate
            .map_or(0, |immediate| immediate.extract(half));
        Ok(CompressedInstruction::new(
            spec.mnemonic,
            read(spec.rd),
            read(spec.rs1),
            read(spec.rs2),
            imm,
        ))
    }

    /// Codifica para RV32C.
    pub fn encode(&self) -> Result<u16, EncodeError> {
        self.encode_for(Base::Rv32)
    }

    /// Codifica para `base`: las que no existen en ella son un error que lo dice, y en RV64 los
    /// desplazamientos llegan hasta 63.
    pub fn encode_for(&self, base: Base) -> Result<u16, EncodeError> {
        let spec = self.spec();
        if !spec.available_in(base) {
            let mnemonic = spec.name;
            return Err(match base {
                Base::Rv32 => EncodeError::NeedsRv64 { mnemonic },
                Base::Rv64 => EncodeError::OnlyRv32 { mnemonic },
            });
        }
        let form = spec.form(base);
        let mut half = form
            .fixed
            .iter()
            .fold(0u16, |half, bits| half | (bits.value << bits.low));
        if spec.tied() && self.rd != self.rs1 {
            return Err(EncodeError::TiedRegisters {
                mnemonic: spec.name,
            });
        }
        for (slot, reg) in [
            (spec.rd, self.rd),
            (spec.rs1, self.rs1),
            (spec.rs2, self.rs2),
        ] {
            let Some(slot) = slot else {
                continue;
            };
            let bits = slot
                .field
                .write(reg)
                .ok_or(EncodeError::RegisterNotCompressible {
                    mnemonic: spec.name,
                    register: reg.abi_name(),
                })?;
            if !slot.rule.allows(reg) {
                return Err(EncodeError::RegisterNotAllowed {
                    mnemonic: spec.name,
                    register: reg.abi_name(),
                });
            }
            half |= bits;
        }
        if let Some(immediate) = form.immediate {
            let value = i64::from(self.imm);
            let (min, max) = immediate.range();
            if immediate.nonzero && value == 0 {
                return Err(EncodeError::ZeroImmediate {
                    mnemonic: spec.name,
                });
            }
            if !(min..=max).contains(&value) {
                return Err(EncodeError::ImmediateOutOfRange {
                    mnemonic: spec.name,
                    value,
                    min,
                    max,
                });
            }
            let scale = immediate.scale();
            if value % scale != 0 {
                return Err(EncodeError::NotMultiple {
                    mnemonic: spec.name,
                    value,
                    multiple: scale,
                });
            }
            half |= immediate.insert(self.imm);
        }
        Ok(half)
    }

    /// Instrucción de 32 bits que hace lo mismo; es lo que ejecutan los modelos.
    pub fn expand(&self) -> Instruction {
        let expansion = self.spec().expansion;
        let pick = |source: Source| match source {
            Source::Rd => self.rd,
            Source::Rs1 => self.rs1,
            Source::Rs2 => self.rs2,
            Source::Fixed(reg) => reg,
        };
        Instruction::new(
            expansion.mnemonic,
            pick(expansion.rd),
            pick(expansion.rs1),
            pick(expansion.rs2),
            self.imm,
        )
    }

    /// Texto en ensamblador, con los destinos de salto absolutos como en [`Instruction`].
    pub fn disassemble(&self, pc: u32, style: RegisterStyle) -> String {
        let spec = self.spec();
        let name = spec.name;
        let rd = self.rd.name(style);
        let rs1 = self.rs1.name(style);
        let rs2 = self.rs2.name(style);
        let sp = Reg::SP.name(style);
        let imm = self.imm;
        let target = pc.wrapping_add(imm as u32);
        match spec.operands {
            COperands::None => name.to_owned(),
            COperands::RdRs2 => format!("{name} {rd}, {rs2}"),
            COperands::RdImm if spec.expansion.mnemonic == Mnemonic::Lui => {
                format!("{name} {rd}, 0x{:x}", (imm as u32) >> 12)
            }
            COperands::RdImm => format!("{name} {rd}, {imm}"),
            COperands::SpImm => format!("{name} {sp}, {imm}"),
            COperands::RdSpImm => format!("{name} {rd}, {sp}, {imm}"),
            COperands::RdOffsetRs1 => format!("{name} {rd}, {imm}({rs1})"),
            COperands::Rs2OffsetRs1 => format!("{name} {rs2}, {imm}({rs1})"),
            COperands::RdOffsetSp => format!("{name} {rd}, {imm}({sp})"),
            COperands::Rs2OffsetSp => format!("{name} {rs2}, {imm}({sp})"),
            COperands::Rs1Target => format!("{name} {rs1}, 0x{target:x}"),
            COperands::Target => format!("{name} 0x{target:x}"),
            COperands::Rs1 => format!("{name} {rs1}"),
        }
    }
}

/// Una palabra con los dos bits bajos distintos de `11` es una comprimida de 16 bits.
pub const fn is_compressed(low_half: u16) -> bool {
    low_half & 0b11 != 0b11
}

const fn bits16(half: u16, high: u8, low: u8) -> u16 {
    (half >> low) & (((1u32 << (high - low + 1)) - 1) as u16)
}

const fn fixed(high: u8, low: u8, value: u16) -> FixedBits {
    FixedBits { high, low, value }
}

const fn piece(high: u8, low: u8, to: u8) -> ImmPiece {
    ImmPiece { high, low, to }
}

const fn slot(field: CRegField, rule: RegRule) -> Option<CRegSlot> {
    Some(CRegSlot { field, rule })
}

const fn expand(mnemonic: Mnemonic, rd: Source, rs1: Source, rs2: Source) -> Expansion {
    Expansion {
        mnemonic,
        rd,
        rs1,
        rs2,
    }
}

const fn signed(pieces: &'static [ImmPiece]) -> Option<CImmediate> {
    Some(CImmediate {
        pieces,
        signed: true,
        nonzero: false,
    })
}

const fn signed_nonzero(pieces: &'static [ImmPiece]) -> Option<CImmediate> {
    Some(CImmediate {
        pieces,
        signed: true,
        nonzero: true,
    })
}

const fn unsigned(pieces: &'static [ImmPiece]) -> Option<CImmediate> {
    Some(CImmediate {
        pieces,
        signed: false,
        nonzero: false,
    })
}

const fn unsigned_nonzero(pieces: &'static [ImmPiece]) -> Option<CImmediate> {
    Some(CImmediate {
        pieces,
        signed: false,
        nonzero: true,
    })
}

use CRegField::{Bits4To2, Bits6To2, Bits9To7, Bits11To7};
use RegRule::{Any, NotZero, NotZeroNorSp};
use Source::{Fixed, Rd, Rs1, Rs2};

const NONE: Source = Fixed(Reg::ZERO);
const SP: Source = Fixed(Reg::SP);
const RA: Source = Fixed(Reg::RA);

// Repartos de inmediatos de la especificación (bits de la palabra → bits del inmediato).
/// `nzuimm[5:4|9:6|2|3]` en 12..5.
const ADDI4SPN_IMM: [ImmPiece; 4] = [
    piece(12, 11, 4),
    piece(10, 7, 6),
    piece(6, 6, 2),
    piece(5, 5, 3),
];
/// `uimm[5:3]` en 12..10 y `uimm[2|6]` en 6..5.
const WORD_IMM: [ImmPiece; 3] = [piece(12, 10, 3), piece(6, 6, 2), piece(5, 5, 6)];
/// `imm[5]` en 12 e `imm[4:0]` en 6..2.
const SIX_BIT_IMM: [ImmPiece; 2] = [piece(12, 12, 5), piece(6, 2, 0)];
/// `shamt[4:0]` en 6..2 (en RV32, `shamt[5]`, el bit 12, tiene que ser cero).
const SHAMT_IMM: [ImmPiece; 1] = [piece(6, 2, 0)];
/// `shamt[5]` en 12 y `shamt[4:0]` en 6..2 (RV64).
const SHAMT64_IMM: [ImmPiece; 2] = [piece(12, 12, 5), piece(6, 2, 0)];
/// `uimm[5:3]` en 12..10 y `uimm[7:6]` en 6..5.
const DOUBLE_IMM: [ImmPiece; 2] = [piece(12, 10, 3), piece(6, 5, 6)];
/// `uimm[5]` en 12 y `uimm[4:3|8:6]` en 6..2.
const LDSP_IMM: [ImmPiece; 3] = [piece(12, 12, 5), piece(6, 5, 3), piece(4, 2, 6)];
/// `uimm[5:3|8:6]` en 12..7.
const SDSP_IMM: [ImmPiece; 2] = [piece(12, 10, 3), piece(9, 7, 6)];
/// `nzimm[17]` en 12 y `nzimm[16:12]` en 6..2.
const LUI_IMM: [ImmPiece; 2] = [piece(12, 12, 17), piece(6, 2, 12)];
/// `nzimm[9]` en 12 y `nzimm[4|6|8:7|5]` en 6..2.
const ADDI16SP_IMM: [ImmPiece; 5] = [
    piece(12, 12, 9),
    piece(6, 6, 4),
    piece(5, 5, 6),
    piece(4, 3, 7),
    piece(2, 2, 5),
];
/// `offset[11|4|9:8|10|6|7|3:1|5]` en 12..2.
const JUMP_IMM: [ImmPiece; 8] = [
    piece(12, 12, 11),
    piece(11, 11, 4),
    piece(10, 9, 8),
    piece(8, 8, 10),
    piece(7, 7, 6),
    piece(6, 6, 7),
    piece(5, 3, 1),
    piece(2, 2, 5),
];
/// `offset[8|4:3]` en 12..10 y `offset[7:6|2:1|5]` en 6..2.
const BRANCH_IMM: [ImmPiece; 5] = [
    piece(12, 12, 8),
    piece(11, 10, 3),
    piece(6, 5, 6),
    piece(4, 3, 1),
    piece(2, 2, 5),
];
/// `uimm[5]` en 12 y `uimm[4:2|7:6]` en 6..2.
const LWSP_IMM: [ImmPiece; 3] = [piece(12, 12, 5), piece(6, 4, 2), piece(3, 2, 6)];
/// `uimm[5:2|7:6]` en 12..7.
const SWSP_IMM: [ImmPiece; 2] = [piece(12, 9, 2), piece(8, 7, 6)];

/// Cuadrante (bits 1..0) y `funct3` (bits 15..13).
const fn q(quadrant: u16, funct3: u16) -> [FixedBits; 2] {
    [fixed(1, 0, quadrant), fixed(15, 13, funct3)]
}

const Q0_ADDI4SPN: [FixedBits; 2] = q(0b00, 0b000);
const Q0_LW: [FixedBits; 2] = q(0b00, 0b010);
const Q0_SW: [FixedBits; 2] = q(0b00, 0b110);
const Q1_NOP: [FixedBits; 3] = [fixed(1, 0, 0b01), fixed(15, 13, 0b000), fixed(12, 2, 0)];
const Q1_ADDI: [FixedBits; 2] = q(0b01, 0b000);
const Q1_JAL: [FixedBits; 2] = q(0b01, 0b001);
const Q1_LI: [FixedBits; 2] = q(0b01, 0b010);
const Q1_ADDI16SP: [FixedBits; 3] = [fixed(1, 0, 0b01), fixed(15, 13, 0b011), fixed(11, 7, 2)];
const Q1_LUI: [FixedBits; 2] = q(0b01, 0b011);
const fn q1_alu(funct2: u16) -> [FixedBits; 3] {
    [
        fixed(1, 0, 0b01),
        fixed(15, 13, 0b100),
        fixed(11, 10, funct2),
    ]
}
const Q1_SRLI: [FixedBits; 4] = [
    fixed(1, 0, 0b01),
    fixed(15, 13, 0b100),
    fixed(12, 12, 0),
    fixed(11, 10, 0b00),
];
const Q1_SRAI: [FixedBits; 4] = [
    fixed(1, 0, 0b01),
    fixed(15, 13, 0b100),
    fixed(12, 12, 0),
    fixed(11, 10, 0b01),
];
const Q1_ANDI: [FixedBits; 3] = q1_alu(0b10);
const fn q1_arith(funct2: u16) -> [FixedBits; 5] {
    [
        fixed(1, 0, 0b01),
        fixed(15, 13, 0b100),
        fixed(12, 12, 0),
        fixed(11, 10, 0b11),
        fixed(6, 5, funct2),
    ]
}
const Q1_SUB: [FixedBits; 5] = q1_arith(0b00);
const Q1_XOR: [FixedBits; 5] = q1_arith(0b01);
const Q1_OR: [FixedBits; 5] = q1_arith(0b10);
const Q1_AND: [FixedBits; 5] = q1_arith(0b11);
const Q1_J: [FixedBits; 2] = q(0b01, 0b101);
const Q1_BEQZ: [FixedBits; 2] = q(0b01, 0b110);
const Q1_BNEZ: [FixedBits; 2] = q(0b01, 0b111);
const Q2_SLLI: [FixedBits; 3] = [fixed(1, 0, 0b10), fixed(15, 13, 0b000), fixed(12, 12, 0)];
const Q2_LWSP: [FixedBits; 2] = q(0b10, 0b010);
const Q2_JR: [FixedBits; 4] = [
    fixed(1, 0, 0b10),
    fixed(15, 13, 0b100),
    fixed(12, 12, 0),
    fixed(6, 2, 0),
];
const Q2_MV: [FixedBits; 3] = [fixed(1, 0, 0b10), fixed(15, 13, 0b100), fixed(12, 12, 0)];
const Q2_EBREAK: [FixedBits; 4] = [
    fixed(1, 0, 0b10),
    fixed(15, 13, 0b100),
    fixed(12, 12, 1),
    fixed(11, 2, 0),
];
const Q2_JALR: [FixedBits; 4] = [
    fixed(1, 0, 0b10),
    fixed(15, 13, 0b100),
    fixed(12, 12, 1),
    fixed(6, 2, 0),
];
const Q2_ADD: [FixedBits; 3] = [fixed(1, 0, 0b10), fixed(15, 13, 0b100), fixed(12, 12, 1)];
const Q2_SWSP: [FixedBits; 2] = q(0b10, 0b110);
const Q0_LD: [FixedBits; 2] = q(0b00, 0b011);
const Q0_SD: [FixedBits; 2] = q(0b00, 0b111);
const Q1_ADDIW: [FixedBits; 2] = q(0b01, 0b001);
const fn q1_arith_word(funct2: u16) -> [FixedBits; 5] {
    [
        fixed(1, 0, 0b01),
        fixed(15, 13, 0b100),
        fixed(12, 12, 1),
        fixed(11, 10, 0b11),
        fixed(6, 5, funct2),
    ]
}
const Q1_SUBW: [FixedBits; 5] = q1_arith_word(0b00);
const Q1_ADDW: [FixedBits; 5] = q1_arith_word(0b01);
const Q2_LDSP: [FixedBits; 2] = q(0b10, 0b011);
const Q2_SDSP: [FixedBits; 2] = q(0b10, 0b111);

// Desplazamientos en RV64: los mismos bits fijos menos el 12, que pasa al inmediato.
const Q1_SRLI_64: [FixedBits; 3] = [fixed(1, 0, 0b01), fixed(15, 13, 0b100), fixed(11, 10, 0b00)];
const Q1_SRAI_64: [FixedBits; 3] = [fixed(1, 0, 0b01), fixed(15, 13, 0b100), fixed(11, 10, 0b01)];
const Q2_SLLI_64: [FixedBits; 2] = q(0b10, 0b000);

const fn shift64(fixed: &'static [FixedBits]) -> Option<CForm> {
    Some(CForm {
        fixed,
        immediate: unsigned_nonzero(&SHAMT64_IMM),
    })
}

#[allow(clippy::too_many_arguments)]
const fn spec(
    mnemonic: CMnemonic,
    name: &'static str,
    format: CFormat,
    operands: COperands,
    fixed: &'static [FixedBits],
    registers: [Option<CRegSlot>; 3],
    immediate: Option<CImmediate>,
    expansion: Expansion,
    summary: &'static str,
) -> CompressedSpec {
    let [rd, rs1, rs2] = registers;
    let bases = CBases::Both;
    let rv64 = None;
    CompressedSpec {
        mnemonic,
        name,
        format,
        operands,
        fixed,
        rd,
        rs1,
        rs2,
        immediate,
        expansion,
        summary,
        bases,
        rv64,
    }
}

const fn only(bases: CBases, spec: CompressedSpec) -> CompressedSpec {
    CompressedSpec { bases, ..spec }
}

const fn with_rv64(rv64: Option<CForm>, spec: CompressedSpec) -> CompressedSpec {
    CompressedSpec { rv64, ..spec }
}

const NO_REGS: [Option<CRegSlot>; 3] = [None, None, None];

pub const COMPRESSED_INSTRUCTIONS: [CompressedSpec; 34] = [
    spec(
        CMnemonic::CAddi4spn,
        "c.addi4spn",
        CFormat::Ciw,
        COperands::RdSpImm,
        &Q0_ADDI4SPN,
        [slot(Bits4To2, Any), None, None],
        unsigned_nonzero(&ADDI4SPN_IMM),
        expand(Mnemonic::Addi, Rd, SP, NONE),
        "Suma a sp un inmediato sin signo múltiplo de 4; sirve para apuntar a la pila.",
    ),
    spec(
        CMnemonic::CLw,
        "c.lw",
        CFormat::Cl,
        COperands::RdOffsetRs1,
        &Q0_LW,
        [slot(Bits4To2, Any), slot(Bits9To7, Any), None],
        unsigned(&WORD_IMM),
        expand(Mnemonic::Lw, Rd, Rs1, NONE),
        "Carga una palabra con un desplazamiento sin signo múltiplo de 4.",
    ),
    spec(
        CMnemonic::CSw,
        "c.sw",
        CFormat::Cs,
        COperands::Rs2OffsetRs1,
        &Q0_SW,
        [None, slot(Bits9To7, Any), slot(Bits4To2, Any)],
        unsigned(&WORD_IMM),
        expand(Mnemonic::Sw, NONE, Rs1, Rs2),
        "Guarda una palabra con un desplazamiento sin signo múltiplo de 4.",
    ),
    spec(
        CMnemonic::CNop,
        "c.nop",
        CFormat::Ci,
        COperands::None,
        &Q1_NOP,
        NO_REGS,
        None,
        expand(Mnemonic::Addi, NONE, NONE, NONE),
        "No hace nada.",
    ),
    spec(
        CMnemonic::CAddi,
        "c.addi",
        CFormat::Ci,
        COperands::RdImm,
        &Q1_ADDI,
        [slot(Bits11To7, NotZero), slot(Bits11To7, NotZero), None],
        signed_nonzero(&SIX_BIT_IMM),
        expand(Mnemonic::Addi, Rd, Rs1, NONE),
        "Suma a rd un inmediato de 6 bits con signo distinto de cero.",
    ),
    only(
        CBases::Rv32Only,
        spec(
            CMnemonic::CJal,
            "c.jal",
            CFormat::Cj,
            COperands::Target,
            &Q1_JAL,
            NO_REGS,
            signed(&JUMP_IMM),
            expand(Mnemonic::Jal, RA, NONE, NONE),
            "Llama a una función a ±2 KiB guardando la vuelta en ra (solo RV32).",
        ),
    ),
    spec(
        CMnemonic::CLi,
        "c.li",
        CFormat::Ci,
        COperands::RdImm,
        &Q1_LI,
        [slot(Bits11To7, NotZero), None, None],
        signed(&SIX_BIT_IMM),
        expand(Mnemonic::Addi, Rd, NONE, NONE),
        "Carga en rd un inmediato de 6 bits con signo.",
    ),
    spec(
        CMnemonic::CAddi16sp,
        "c.addi16sp",
        CFormat::Ci,
        COperands::SpImm,
        &Q1_ADDI16SP,
        NO_REGS,
        signed_nonzero(&ADDI16SP_IMM),
        expand(Mnemonic::Addi, SP, SP, NONE),
        "Mueve sp un múltiplo de 16 distinto de cero: reserva o libera el marco de pila.",
    ),
    spec(
        CMnemonic::CLui,
        "c.lui",
        CFormat::Ci,
        COperands::RdImm,
        &Q1_LUI,
        [slot(Bits11To7, NotZeroNorSp), None, None],
        signed_nonzero(&LUI_IMM),
        expand(Mnemonic::Lui, Rd, NONE, NONE),
        "Carga en los bits altos de rd un inmediato de 6 bits con signo.",
    ),
    with_rv64(
        shift64(&Q1_SRLI_64),
        spec(
            CMnemonic::CSrli,
            "c.srli",
            CFormat::Cb,
            COperands::RdImm,
            &Q1_SRLI,
            [slot(Bits9To7, Any), slot(Bits9To7, Any), None],
            unsigned_nonzero(&SHAMT_IMM),
            expand(Mnemonic::Srli, Rd, Rs1, NONE),
            "Desplaza rd a la derecha rellenando con ceros.",
        ),
    ),
    with_rv64(
        shift64(&Q1_SRAI_64),
        spec(
            CMnemonic::CSrai,
            "c.srai",
            CFormat::Cb,
            COperands::RdImm,
            &Q1_SRAI,
            [slot(Bits9To7, Any), slot(Bits9To7, Any), None],
            unsigned_nonzero(&SHAMT_IMM),
            expand(Mnemonic::Srai, Rd, Rs1, NONE),
            "Desplaza rd a la derecha conservando el signo.",
        ),
    ),
    spec(
        CMnemonic::CAndi,
        "c.andi",
        CFormat::Cb,
        COperands::RdImm,
        &Q1_ANDI,
        [slot(Bits9To7, Any), slot(Bits9To7, Any), None],
        signed(&SIX_BIT_IMM),
        expand(Mnemonic::Andi, Rd, Rs1, NONE),
        "Y lógica de rd con un inmediato de 6 bits con signo.",
    ),
    spec(
        CMnemonic::CSub,
        "c.sub",
        CFormat::Ca,
        COperands::RdRs2,
        &Q1_SUB,
        [
            slot(Bits9To7, Any),
            slot(Bits9To7, Any),
            slot(Bits4To2, Any),
        ],
        None,
        expand(Mnemonic::Sub, Rd, Rs1, Rs2),
        "Resta rs2 a rd.",
    ),
    spec(
        CMnemonic::CXor,
        "c.xor",
        CFormat::Ca,
        COperands::RdRs2,
        &Q1_XOR,
        [
            slot(Bits9To7, Any),
            slot(Bits9To7, Any),
            slot(Bits4To2, Any),
        ],
        None,
        expand(Mnemonic::Xor, Rd, Rs1, Rs2),
        "O exclusiva de rd con rs2.",
    ),
    spec(
        CMnemonic::COr,
        "c.or",
        CFormat::Ca,
        COperands::RdRs2,
        &Q1_OR,
        [
            slot(Bits9To7, Any),
            slot(Bits9To7, Any),
            slot(Bits4To2, Any),
        ],
        None,
        expand(Mnemonic::Or, Rd, Rs1, Rs2),
        "O lógica de rd con rs2.",
    ),
    spec(
        CMnemonic::CAnd,
        "c.and",
        CFormat::Ca,
        COperands::RdRs2,
        &Q1_AND,
        [
            slot(Bits9To7, Any),
            slot(Bits9To7, Any),
            slot(Bits4To2, Any),
        ],
        None,
        expand(Mnemonic::And, Rd, Rs1, Rs2),
        "Y lógica de rd con rs2.",
    ),
    spec(
        CMnemonic::CJ,
        "c.j",
        CFormat::Cj,
        COperands::Target,
        &Q1_J,
        NO_REGS,
        signed(&JUMP_IMM),
        expand(Mnemonic::Jal, NONE, NONE, NONE),
        "Salta a ±2 KiB sin guardar la vuelta.",
    ),
    spec(
        CMnemonic::CBeqz,
        "c.beqz",
        CFormat::Cb,
        COperands::Rs1Target,
        &Q1_BEQZ,
        [None, slot(Bits9To7, Any), None],
        signed(&BRANCH_IMM),
        expand(Mnemonic::Beq, NONE, Rs1, NONE),
        "Salta a ±256 bytes si rs1 vale cero.",
    ),
    spec(
        CMnemonic::CBnez,
        "c.bnez",
        CFormat::Cb,
        COperands::Rs1Target,
        &Q1_BNEZ,
        [None, slot(Bits9To7, Any), None],
        signed(&BRANCH_IMM),
        expand(Mnemonic::Bne, NONE, Rs1, NONE),
        "Salta a ±256 bytes si rs1 no vale cero.",
    ),
    with_rv64(
        shift64(&Q2_SLLI_64),
        spec(
            CMnemonic::CSlli,
            "c.slli",
            CFormat::Ci,
            COperands::RdImm,
            &Q2_SLLI,
            [slot(Bits11To7, NotZero), slot(Bits11To7, NotZero), None],
            unsigned_nonzero(&SHAMT_IMM),
            expand(Mnemonic::Slli, Rd, Rs1, NONE),
            "Desplaza rd a la izquierda.",
        ),
    ),
    spec(
        CMnemonic::CLwsp,
        "c.lwsp",
        CFormat::Ci,
        COperands::RdOffsetSp,
        &Q2_LWSP,
        [slot(Bits11To7, NotZero), None, None],
        unsigned(&LWSP_IMM),
        expand(Mnemonic::Lw, Rd, SP, NONE),
        "Carga una palabra de la pila.",
    ),
    spec(
        CMnemonic::CJr,
        "c.jr",
        CFormat::Cr,
        COperands::Rs1,
        &Q2_JR,
        [None, slot(Bits11To7, NotZero), None],
        None,
        expand(Mnemonic::Jalr, NONE, Rs1, NONE),
        "Salta a la dirección de rs1; con ra, vuelve de una función.",
    ),
    spec(
        CMnemonic::CMv,
        "c.mv",
        CFormat::Cr,
        COperands::RdRs2,
        &Q2_MV,
        [slot(Bits11To7, NotZero), None, slot(Bits6To2, NotZero)],
        None,
        expand(Mnemonic::Add, Rd, NONE, Rs2),
        "Copia rs2 en rd.",
    ),
    spec(
        CMnemonic::CEbreak,
        "c.ebreak",
        CFormat::Cr,
        COperands::None,
        &Q2_EBREAK,
        NO_REGS,
        None,
        expand(Mnemonic::Ebreak, NONE, NONE, NONE),
        "Detiene el programa en un punto de parada.",
    ),
    spec(
        CMnemonic::CJalr,
        "c.jalr",
        CFormat::Cr,
        COperands::Rs1,
        &Q2_JALR,
        [None, slot(Bits11To7, NotZero), None],
        None,
        expand(Mnemonic::Jalr, RA, Rs1, NONE),
        "Llama a la función de la dirección de rs1 guardando la vuelta en ra.",
    ),
    spec(
        CMnemonic::CAdd,
        "c.add",
        CFormat::Cr,
        COperands::RdRs2,
        &Q2_ADD,
        [
            slot(Bits11To7, NotZero),
            slot(Bits11To7, NotZero),
            slot(Bits6To2, NotZero),
        ],
        None,
        expand(Mnemonic::Add, Rd, Rs1, Rs2),
        "Suma rs2 a rd.",
    ),
    spec(
        CMnemonic::CSwsp,
        "c.swsp",
        CFormat::Css,
        COperands::Rs2OffsetSp,
        &Q2_SWSP,
        [None, None, slot(Bits6To2, Any)],
        unsigned(&SWSP_IMM),
        expand(Mnemonic::Sw, NONE, SP, Rs2),
        "Guarda una palabra en la pila.",
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CLd,
            "c.ld",
            CFormat::Cl,
            COperands::RdOffsetRs1,
            &Q0_LD,
            [slot(Bits4To2, Any), slot(Bits9To7, Any), None],
            unsigned(&DOUBLE_IMM),
            expand(Mnemonic::Ld, Rd, Rs1, NONE),
            "Carga una doble palabra con un desplazamiento sin signo múltiplo de 8.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CSd,
            "c.sd",
            CFormat::Cs,
            COperands::Rs2OffsetRs1,
            &Q0_SD,
            [None, slot(Bits9To7, Any), slot(Bits4To2, Any)],
            unsigned(&DOUBLE_IMM),
            expand(Mnemonic::Sd, NONE, Rs1, Rs2),
            "Guarda una doble palabra con un desplazamiento sin signo múltiplo de 8.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CAddiw,
            "c.addiw",
            CFormat::Ci,
            COperands::RdImm,
            &Q1_ADDIW,
            [slot(Bits11To7, NotZero), slot(Bits11To7, NotZero), None],
            signed(&SIX_BIT_IMM),
            expand(Mnemonic::Addiw, Rd, Rs1, NONE),
            "Suma a rd un inmediato de 6 bits con signo en 32 bits y extiende el signo; con 0 \
             es sext.w.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CSubw,
            "c.subw",
            CFormat::Ca,
            COperands::RdRs2,
            &Q1_SUBW,
            [
                slot(Bits9To7, Any),
                slot(Bits9To7, Any),
                slot(Bits4To2, Any),
            ],
            None,
            expand(Mnemonic::Subw, Rd, Rs1, Rs2),
            "Resta rs2 a rd en 32 bits y extiende el signo.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CAddw,
            "c.addw",
            CFormat::Ca,
            COperands::RdRs2,
            &Q1_ADDW,
            [
                slot(Bits9To7, Any),
                slot(Bits9To7, Any),
                slot(Bits4To2, Any),
            ],
            None,
            expand(Mnemonic::Addw, Rd, Rs1, Rs2),
            "Suma rs2 a rd en 32 bits y extiende el signo.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CLdsp,
            "c.ldsp",
            CFormat::Ci,
            COperands::RdOffsetSp,
            &Q2_LDSP,
            [slot(Bits11To7, NotZero), None, None],
            unsigned(&LDSP_IMM),
            expand(Mnemonic::Ld, Rd, SP, NONE),
            "Carga una doble palabra de la pila.",
        ),
    ),
    only(
        CBases::Rv64Only,
        spec(
            CMnemonic::CSdsp,
            "c.sdsp",
            CFormat::Css,
            COperands::Rs2OffsetSp,
            &Q2_SDSP,
            [None, None, slot(Bits6To2, Any)],
            unsigned(&SDSP_IMM),
            expand(Mnemonic::Sd, NONE, SP, Rs2),
            "Guarda una doble palabra en la pila.",
        ),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instruction::DecodeError;

    fn reg(index: u8) -> Reg {
        Reg::new(index).unwrap_or_default()
    }

    #[test]
    fn table_order_matches_the_enum() {
        for (index, spec) in COMPRESSED_INSTRUCTIONS.iter().enumerate() {
            assert_eq!(spec.mnemonic as usize, index, "{}", spec.name);
        }
    }

    #[test]
    fn immediates_cover_their_bits_without_gaps_or_overlaps() {
        for spec in &COMPRESSED_INSTRUCTIONS {
            let Some(immediate) = spec.immediate else {
                continue;
            };
            let mut covered = 0u32;
            for piece in immediate.pieces {
                for bit in piece.low..=piece.high {
                    // Ningún bit de la palabra es a la vez fijo, registro e inmediato.
                    let fixed = spec
                        .fixed
                        .iter()
                        .any(|bits| (bits.low..=bits.high).contains(&bit));
                    assert!(!fixed, "{}: bit {bit} fijo e inmediato", spec.name);
                }
                let width = u32::from(piece.high - piece.low) + 1;
                let mask = ((1u32 << width) - 1) << piece.to;
                assert_eq!(covered & mask, 0, "{}: trozos solapados", spec.name);
                covered |= mask;
            }
            let lowest = immediate.scale().trailing_zeros();
            let expected = ((1u64 << immediate.width()) - (1u64 << lowest)) as u32;
            assert_eq!(covered, expected, "{}: huecos en el inmediato", spec.name);
        }
    }

    /// Cada media palabra de 16 bits o es ilegal o es exactamente una comprimida, y codificarla
    /// de vuelta da los mismos bits. Devuelve cuántas son legales en `base`.
    fn sweep_halfwords(base: Base) -> u32 {
        let mut legal = 0;
        for half in 0..=u16::MAX {
            if !is_compressed(half) {
                continue;
            }
            let matching = COMPRESSED_INSTRUCTIONS
                .iter()
                .filter(|spec| spec.matches(half, base))
                .count();
            assert!(matching <= 1, "{base:?} 0x{half:04x} encaja en {matching}");
            match CompressedInstruction::decode_for(half, base) {
                Ok(instruction) => {
                    legal += 1;
                    assert_eq!(instruction.encode_for(base), Ok(half), "0x{half:04x}");
                    let expanded = instruction.expand();
                    assert!(
                        expanded.encode_for(base).is_ok(),
                        "{base:?} 0x{half:04x}: {expanded:?} no se codifica"
                    );
                }
                Err(error) => assert_eq!(error, DecodeError::IllegalCompressed(half)),
            }
        }
        legal
    }

    #[test]
    fn every_rv32_halfword_decodes_to_one_instruction_and_back() {
        // Cuenta hecha a mano con la especificación, quitando HINT y reservadas. Cuadrante 0:
        // addi4spn 2040 + lw 2048 + sw 2048. Cuadrante 1: nop 1 + addi 31·63 + jal 2048 +
        // li 31·64 + addi16sp 63 + lui 30·63 + srli/srai 2·8·31 + andi 8·64 + sub/xor/or/and
        // 4·64 + j/beqz/bnez 3·2048. Cuadrante 2: slli 31·31 + lwsp 31·64 + jr 31 + mv 31·31 +
        // ebreak 1 + jalr 31 + add 31·31 + swsp 2048.
        assert_eq!(sweep_halfwords(Base::Rv32), 6136 + 15_347 + 6978);
    }

    #[test]
    fn every_rv64_halfword_decodes_to_one_instruction_and_back() {
        // Igual que en RV32, cambiando lo que cambia en RV64C. Cuadrante 0: addi4spn 2040 +
        // lw, ld, sw y sd 4·2048. Cuadrante 1: c.jal sale y entra addiw 31·64 (con 0 es sext.w,
        // legal); srli/srai 2·8·63 (shamt de 1 a 63); subw/addw 2·64; lo demás igual: nop 1 +
        // addi 1953 + li 1984 + addi16sp 63 + lui 1890 + andi 512 + sub/xor/or/and 256 +
        // j/beqz/bnez 6144. Cuadrante 2: slli 31·63; ldsp 31·64 y sdsp 2048 se suman a lwsp
        // 1984, jr 31, mv 961, ebreak 1, jalr 31, add 961 y swsp 2048.
        let quadrant0 = 2040 + 4 * 2048;
        let quadrant1 = 1 + 1953 + 31 * 64 + 1984 + 63 + 1890 + 2 * 8 * 63 + 512 + 256 + 128 + 6144;
        let quadrant2 = 31 * 63 + 1984 + 31 * 64 + 31 + 961 + 1 + 31 + 961 + 2048 + 2048;
        assert_eq!(
            sweep_halfwords(Base::Rv64),
            quadrant0 + quadrant1 + quadrant2
        );
    }

    /// Palabras de referencia comprobadas a mano contra la especificación.
    #[test]
    fn decodes_known_halfwords() {
        let cases: [(u16, &str, &str); 14] = [
            (0x0001, "c.nop", "addi zero, zero, 0"),
            (0x1141, "c.addi sp, -16", "addi sp, sp, -16"),
            (0x7179, "c.addi16sp sp, -48", "addi sp, sp, -48"),
            (0x4501, "c.li a0, 0", "addi a0, zero, 0"),
            (0x852e, "c.mv a0, a1", "add a0, zero, a1"),
            (0x8082, "c.jr ra", "jalr zero, 0(ra)"),
            (0x9002, "c.ebreak", "ebreak"),
            (0x40b2, "c.lwsp ra, 12(sp)", "lw ra, 12(sp)"),
            (0xc606, "c.swsp ra, 12(sp)", "sw ra, 12(sp)"),
            (0x41c8, "c.lw a0, 4(a1)", "lw a0, 4(a1)"),
            (0x0068, "c.addi4spn a0, sp, 12", "addi a0, sp, 12"),
            (0x8d0d, "c.sub a0, a1", "sub a0, a0, a1"),
            (0x147d, "c.addi s0, -1", "addi s0, s0, -1"),
            (0x7479, "c.lui s0, 0xffffe", "lui s0, 0xffffe"),
        ];
        for (half, text, expanded) in cases {
            let decoded = CompressedInstruction::decode(half);
            assert_eq!(
                decoded.map(|i| i.disassemble(0, RegisterStyle::Abi)),
                Ok(text.to_owned()),
                "0x{half:04x}"
            );
            assert_eq!(
                decoded.map(|i| i.expand().disassemble(0, RegisterStyle::Abi)),
                Ok(expanded.to_owned()),
                "0x{half:04x}"
            );
        }
    }

    #[test]
    fn jumps_and_branches_reach_their_limits() {
        let jump = CompressedInstruction::new(CMnemonic::CJ, reg(0), reg(0), reg(0), -2048);
        let decoded = jump.encode().and_then(|half| {
            CompressedInstruction::decode(half)
                .map_err(|_| EncodeError::TiedRegisters { mnemonic: "decode" })
        });
        assert_eq!(decoded, Ok(jump));
        assert_eq!(
            jump.disassemble(0x1000, RegisterStyle::Abi),
            "c.j 0x800".to_owned()
        );
        let far = CompressedInstruction::new(CMnemonic::CJ, reg(0), reg(0), reg(0), 2048);
        assert!(matches!(
            far.encode(),
            Err(EncodeError::ImmediateOutOfRange {
                min: -2048,
                max: 2046,
                ..
            })
        ));
        let branch = CompressedInstruction::new(CMnemonic::CBnez, reg(0), reg(9), reg(0), 254);
        assert!(branch.encode().is_ok());
        let branch = CompressedInstruction::new(CMnemonic::CBnez, reg(0), reg(9), reg(0), -258);
        assert!(branch.encode().is_err());
    }

    #[test]
    fn encode_explains_what_does_not_fit() {
        let add =
            |m, rd, rs1, rs2, imm| CompressedInstruction::new(m, reg(rd), reg(rs1), reg(rs2), imm);
        assert!(matches!(
            add(CMnemonic::CLw, 5, 8, 0, 0).encode(),
            Err(EncodeError::RegisterNotCompressible { register: "t0", .. })
        ));
        assert!(matches!(
            add(CMnemonic::CAddi, 10, 10, 0, 0).encode(),
            Err(EncodeError::ZeroImmediate { .. })
        ));
        assert!(matches!(
            add(CMnemonic::CLi, 0, 0, 0, 3).encode(),
            Err(EncodeError::RegisterNotAllowed {
                register: "zero",
                ..
            })
        ));
        assert!(matches!(
            add(CMnemonic::CLui, 2, 0, 0, 0x1000).encode(),
            Err(EncodeError::RegisterNotAllowed { register: "sp", .. })
        ));
        assert!(matches!(
            add(CMnemonic::CLw, 8, 9, 0, 6).encode(),
            Err(EncodeError::NotMultiple { multiple: 4, .. })
        ));
        assert!(matches!(
            add(CMnemonic::CAddi16sp, 0, 0, 0, 24).encode(),
            Err(EncodeError::NotMultiple { multiple: 16, .. })
        ));
        assert!(matches!(
            add(CMnemonic::CAdd, 10, 11, 12, 0).encode(),
            Err(EncodeError::TiedRegisters { .. })
        ));
        assert!(matches!(
            add(CMnemonic::CSlli, 10, 10, 0, 32).encode(),
            Err(EncodeError::ImmediateOutOfRange { max: 31, .. })
        ));
    }

    #[test]
    fn hints_and_reserved_forms_are_illegal() {
        // c.addi x0, 1; c.li x0, 1; c.mv x0, a0; c.slli a0, 0; c.addi4spn con 0 (palabra 0).
        for half in [0x0005u16, 0x4005, 0x802a, 0x0502, 0x0000, 0x6101] {
            assert_eq!(
                CompressedInstruction::decode(half),
                Err(DecodeError::IllegalCompressed(half)),
                "0x{half:04x}"
            );
        }
        // c.slli con shamt[5] = 1 solo existe en RV64.
        assert!(CompressedInstruction::decode(0x1506).is_err());
    }

    #[test]
    fn syntax_and_expansion_for_the_cheat_sheet() {
        let text = |m: CMnemonic| (m.spec().syntax(), m.spec().expansion_syntax());
        assert_eq!(
            text(CMnemonic::CAddi),
            (
                "c.addi rd, nzimm".to_owned(),
                "addi rd, rd, nzimm".to_owned()
            )
        );
        assert_eq!(
            text(CMnemonic::CLw),
            (
                "c.lw rd', uimm(rs1')".to_owned(),
                "lw rd', uimm(rs1')".to_owned()
            )
        );
        assert_eq!(
            text(CMnemonic::CSwsp),
            (
                "c.swsp rs2, uimm(sp)".to_owned(),
                "sw rs2, uimm(sp)".to_owned()
            )
        );
        assert_eq!(
            text(CMnemonic::CSub),
            (
                "c.sub rd', rs2'".to_owned(),
                "sub rd', rd', rs2'".to_owned()
            )
        );
        assert_eq!(
            text(CMnemonic::CJ),
            ("c.j label".to_owned(), "jal zero, label".to_owned())
        );
        assert_eq!(
            text(CMnemonic::CJr),
            ("c.jr rs1".to_owned(), "jalr zero, 0(rs1)".to_owned())
        );
        assert_eq!(
            find_compressed("C.ADDI4SPN").map(|s| s.mnemonic),
            Some(CMnemonic::CAddi4spn)
        );
        assert!(find_compressed("addi").is_none());
    }

    /// Palabras de RV64C comprobadas a mano contra la especificación.
    #[test]
    fn decodes_known_rv64_halfwords() {
        let cases: [(u16, &str, &str); 10] = [
            (0x6588, "c.ld a0, 8(a1)", "ld a0, 8(a1)"),
            (0xe888, "c.sd a0, 16(s1)", "sd a0, 16(s1)"),
            (0x2505, "c.addiw a0, 1", "addiw a0, a0, 1"),
            (0x2501, "c.addiw a0, 0", "addiw a0, a0, 0"),
            (0x9d0d, "c.subw a0, a1", "subw a0, a0, a1"),
            (0x9d2d, "c.addw a0, a1", "addw a0, a0, a1"),
            (0x60e2, "c.ldsp ra, 24(sp)", "ld ra, 24(sp)"),
            (0xec06, "c.sdsp ra, 24(sp)", "sd ra, 24(sp)"),
            (0x1502, "c.slli a0, 32", "slli a0, a0, 32"),
            (0x907d, "c.srli s0, 63", "srli s0, s0, 63"),
        ];
        for (half, text, expanded) in cases {
            let decoded = CompressedInstruction::decode_for(half, Base::Rv64);
            assert_eq!(
                decoded.map(|i| i.disassemble(0, RegisterStyle::Abi)),
                Ok(text.to_owned()),
                "0x{half:04x}"
            );
            assert_eq!(
                decoded.map(|i| i.expand().disassemble(0, RegisterStyle::Abi)),
                Ok(expanded.to_owned()),
                "0x{half:04x}"
            );
        }
    }

    #[test]
    fn the_same_halfword_means_different_things_per_base() {
        // Q1 funct3 001: c.jal en RV32, c.addiw en RV64.
        let rv32 = CompressedInstruction::decode_for(0x2505, Base::Rv32).map(|i| i.mnemonic);
        let rv64 = CompressedInstruction::decode_for(0x2505, Base::Rv64).map(|i| i.mnemonic);
        assert_eq!((rv32, rv64), (Ok(CMnemonic::CJal), Ok(CMnemonic::CAddiw)));
        // c.ld, c.sd, c.ldsp, c.sdsp, c.subw y c.addw no existen en RV32; con shamt[5] = 1 los
        // desplazamientos tampoco.
        for half in [
            0x6588u16, 0xe888, 0x60e2, 0xec06, 0x9d0d, 0x9d2d, 0x1502, 0x907d,
        ] {
            assert_eq!(
                CompressedInstruction::decode(half),
                Err(DecodeError::IllegalCompressed(half)),
                "0x{half:04x}"
            );
        }
        // Reservadas en RV64: c.addiw y c.ldsp con x0, y las CA con bit 12 y funct2 10 u 11.
        for half in [0x2005u16, 0x6002, 0x9d4d, 0x9d6d] {
            assert_eq!(
                CompressedInstruction::decode_for(half, Base::Rv64),
                Err(DecodeError::IllegalCompressed(half)),
                "0x{half:04x}"
            );
        }
    }

    #[test]
    fn encode_says_which_base_is_missing() {
        let make =
            |m, rd, rs1, rs2, imm| CompressedInstruction::new(m, reg(rd), reg(rs1), reg(rs2), imm);
        assert_eq!(
            make(CMnemonic::CLd, 10, 11, 0, 8).encode(),
            Err(EncodeError::NeedsRv64 { mnemonic: "c.ld" })
        );
        assert_eq!(
            make(CMnemonic::CJal, 0, 0, 0, 16).encode_for(Base::Rv64),
            Err(EncodeError::OnlyRv32 { mnemonic: "c.jal" })
        );
        let shift = make(CMnemonic::CSlli, 10, 10, 0, 32);
        assert!(matches!(
            shift.encode(),
            Err(EncodeError::ImmediateOutOfRange { max: 31, .. })
        ));
        assert_eq!(shift.encode_for(Base::Rv64), Ok(0x1502));
        assert!(matches!(
            make(CMnemonic::CSrai, 8, 8, 0, 64).encode_for(Base::Rv64),
            Err(EncodeError::ImmediateOutOfRange { max: 63, .. })
        ));
        assert!(matches!(
            make(CMnemonic::CLd, 10, 11, 0, 4).encode_for(Base::Rv64),
            Err(EncodeError::NotMultiple { multiple: 8, .. })
        ));
        assert!(matches!(
            make(CMnemonic::CLdsp, 0, 0, 0, 8).encode_for(Base::Rv64),
            Err(EncodeError::RegisterNotAllowed {
                register: "zero",
                ..
            })
        ));
        assert!(matches!(
            make(CMnemonic::CSdsp, 0, 0, 1, 512).encode_for(Base::Rv64),
            Err(EncodeError::ImmediateOutOfRange { max: 504, .. })
        ));
    }

    #[test]
    fn availability_per_base() {
        let names = |base: Base| -> Vec<&str> {
            COMPRESSED_INSTRUCTIONS
                .iter()
                .filter(|spec| !spec.available_in(base))
                .map(|spec| spec.name)
                .collect()
        };
        assert_eq!(
            names(Base::Rv32),
            [
                "c.ld", "c.sd", "c.addiw", "c.subw", "c.addw", "c.ldsp", "c.sdsp"
            ]
        );
        assert_eq!(names(Base::Rv64), ["c.jal"]);
        assert_eq!(CMnemonic::CLd.spec().home_base(), Base::Rv64);
        assert_eq!(CMnemonic::CJal.spec().home_base(), Base::Rv32);
    }
}
