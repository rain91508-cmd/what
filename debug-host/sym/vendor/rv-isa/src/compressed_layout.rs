//! Ficha de cada comprimida para la chuleta: sus campos de 16 bits con los nombres de la
//! especificación, un ejemplo de uso y las restricciones que el ensamblador comprueba. Todo sale
//! de [`COMPRESSED_INSTRUCTIONS`](crate::COMPRESSED_INSTRUCTIONS), así que la chuleta enseña los
//! mismos bits que genera el codificador.

use serde::Serialize;

use crate::compressed::{CForm, CFormat, CMnemonic, COperands, CRegField, CompressedSpec, RegRule};
use crate::isa::Base;
use crate::table::Mnemonic;

/// Campo de bits de una comprimida, de `high` a `low` ambos incluidos. Como
/// [`EncodedField`](crate::EncodedField), pero el nombre se compone (`offset[8|4:3]`) porque el
/// inmediato va repartido de forma distinta en cada instrucción.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompressedField {
    pub name: String,
    pub high: u8,
    pub low: u8,
    /// Valor fijo que identifica la instrucción; `None` si lo pone el programa.
    pub value: Option<u32>,
}

impl CompressedField {
    pub fn width(&self) -> u8 {
        self.high - self.low + 1
    }
}

/// Trozo de un formato de 16 bits tal como lo dibuja la especificación.
#[derive(Clone, Copy)]
enum Slot {
    Op,
    Funct(&'static str, u8, u8),
    Reg(CRegField),
    Imm(u8, u8),
}

impl CFormat {
    fn slots(self) -> &'static [Slot] {
        use CRegField::{Bits4To2, Bits6To2, Bits9To7, Bits11To7};
        use Slot::{Funct, Imm, Op, Reg};
        const FUNCT3: Slot = Funct("funct3", 15, 13);
        match self {
            CFormat::Cr => &[Funct("funct4", 15, 12), Reg(Bits11To7), Reg(Bits6To2), Op],
            CFormat::Ci => &[FUNCT3, Imm(12, 12), Reg(Bits11To7), Imm(6, 2), Op],
            CFormat::Css => &[FUNCT3, Imm(12, 7), Reg(Bits6To2), Op],
            CFormat::Ciw => &[FUNCT3, Imm(12, 5), Reg(Bits4To2), Op],
            CFormat::Cl | CFormat::Cs => &[
                FUNCT3,
                Imm(12, 10),
                Reg(Bits9To7),
                Imm(6, 5),
                Reg(Bits4To2),
                Op,
            ],
            CFormat::Ca => &[
                Funct("funct6", 15, 10),
                Reg(Bits9To7),
                Funct("funct2", 6, 5),
                Reg(Bits4To2),
                Op,
            ],
            CFormat::Cb => &[FUNCT3, Imm(12, 10), Reg(Bits9To7), Imm(6, 2), Op],
            CFormat::Cj => &[FUNCT3, Imm(12, 2), Op],
        }
    }
}

/// De quién es cada bit dentro de un tramo de inmediato.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImmOwner {
    Piece,
    Fixed(usize),
}

impl CompressedSpec {
    /// Campos de los 16 bits, del 15 al 0 y sin huecos, con los nombres de la especificación:
    /// `funct3`, `rd'`, `nzimm[5]`, `offset[11|4|9:8|10|6|7|3:1|5]`… Un registro que va fijo
    /// (el `sp` de `c.addi16sp`) sale como campo fijo con su número. Es la ficha de su
    /// [`home_base`](CompressedSpec::home_base).
    pub fn fields(&self) -> Vec<CompressedField> {
        self.fields_in(self.home_base())
    }

    /// Campos en `base`: en RV64 el bit 12 de los desplazamientos es `shamt[5]`, no un cero.
    pub fn fields_in(&self, base: Base) -> Vec<CompressedField> {
        let form = self.form(base);
        let (mask, word) = fixed_bits(form);
        let fixed = |high: u8, low: u8| -> Option<u32> {
            let bits = range_mask(high, low);
            (mask & bits == bits).then(|| u32::from((word & bits) >> low))
        };
        let mut fields = Vec::with_capacity(8);
        for slot in self.format.slots() {
            match *slot {
                Slot::Op => fields.push(CompressedField {
                    name: "op".to_owned(),
                    high: 1,
                    low: 0,
                    value: fixed(1, 0),
                }),
                Slot::Funct(name, high, low) => fields.push(CompressedField {
                    name: name.to_owned(),
                    high,
                    low,
                    value: fixed(high, low),
                }),
                Slot::Reg(field) => {
                    let (high, low) = (field.high(), field.low());
                    let field = match self.register_name(field) {
                        Some(name) => CompressedField {
                            name,
                            high,
                            low,
                            value: None,
                        },
                        None => CompressedField {
                            name: if high == 6 { "rs2" } else { "rd" }.to_owned(),
                            high,
                            low,
                            value: fixed(high, low),
                        },
                    };
                    fields.push(field);
                }
                Slot::Imm(high, low) => self.immediate_fields(form, high, low, &mut fields),
            }
        }
        fields
    }

    // Nombre del campo de registro: `rd`, `rs1'`… o `rd/rs1` si la instrucción lee y escribe el
    // mismo registro. `None` si ningún operando va en ese campo.
    fn register_name(&self, field: CRegField) -> Option<String> {
        let names: Vec<String> = [(self.rd, "rd"), (self.rs1, "rs1"), (self.rs2, "rs2")]
            .into_iter()
            .filter(|(slot, _)| slot.is_some_and(|slot| slot.field == field))
            .map(|(slot, name)| self.slot_name(slot, name))
            .collect();
        (!names.is_empty()).then(|| names.join("/"))
    }

    // Parte el tramo `high..=low` del formato en campos: los trozos seguidos del inmediato van
    // juntos con la notación de la especificación (`uimm[5:3]`, `offset[8|4:3]`) y lo que esté
    // fijo dentro del tramo va aparte.
    fn immediate_fields(&self, form: CForm, high: u8, low: u8, fields: &mut Vec<CompressedField>) {
        let owner = |bit: u8| -> Option<ImmOwner> {
            let piece = form.immediate.is_some_and(|immediate| {
                immediate
                    .pieces
                    .iter()
                    .any(|piece| (piece.low..=piece.high).contains(&bit))
            });
            if piece {
                return Some(ImmOwner::Piece);
            }
            form.fixed
                .iter()
                .position(|bits| (bits.low..=bits.high).contains(&bit))
                .map(ImmOwner::Fixed)
        };
        let mut bit = high;
        loop {
            let run_owner = owner(bit);
            let mut run_low = bit;
            while run_low > low && owner(run_low - 1) == run_owner {
                run_low -= 1;
            }
            let field = match run_owner {
                Some(ImmOwner::Piece) => CompressedField {
                    name: self.piece_name(form, bit, run_low),
                    high: bit,
                    low: run_low,
                    value: None,
                },
                Some(ImmOwner::Fixed(index)) => {
                    let value = form.fixed.get(index).map(|bits| {
                        u32::from(bits.value >> (run_low - bits.low))
                            & ((1 << (bit - run_low + 1)) - 1)
                    });
                    CompressedField {
                        name: self.fixed_immediate_name(bit, run_low),
                        high: bit,
                        low: run_low,
                        value,
                    }
                }
                // No pasa con la tabla actual (un test lo vigila); se enseña como campo libre
                // para no esconder bits.
                None => CompressedField {
                    name: "?".to_owned(),
                    high: bit,
                    low: run_low,
                    value: None,
                },
            };
            fields.push(field);
            if run_low == low {
                break;
            }
            bit = run_low - 1;
        }
    }

    // Nombre de los trozos del inmediato que caen en `high..=low`, del bit alto de la palabra al
    // bajo, como en la especificación.
    fn piece_name(&self, form: CForm, high: u8, low: u8) -> String {
        let mut pieces: Vec<_> = form
            .immediate
            .map(|immediate| immediate.pieces.to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|piece| piece.low >= low && piece.high <= high)
            .collect();
        pieces.sort_by_key(|piece| std::cmp::Reverse(piece.high));
        let bits: Vec<String> = pieces
            .iter()
            .map(|piece| {
                let top = piece.to + piece.high - piece.low;
                if top == piece.to {
                    piece.to.to_string()
                } else {
                    format!("{top}:{}", piece.to)
                }
            })
            .collect();
        format!("{}[{}]", self.immediate_prefix(), bits.join("|"))
    }

    // Bits fijos en la zona del inmediato: el `funct2` de las aritméticas de formato CB, el
    // bit 5 del desplazamiento (en RV32 vale cero) o el inmediato a cero de `c.nop`.
    fn fixed_immediate_name(&self, high: u8, low: u8) -> String {
        let prefix = self.immediate_prefix();
        match (self.format, high, low) {
            (CFormat::Cb, 11, 10) => "funct2".to_owned(),
            (_, 12, 12) => format!("{prefix}[5]"),
            (_, 6, 2) => format!("{prefix}[4:0]"),
            _ => prefix.to_owned(),
        }
    }

    // Los saltos llaman `offset` a su inmediato, como en las de 32 bits.
    fn immediate_prefix(&self) -> &'static str {
        if matches!(self.operands, COperands::Target | COperands::Rs1Target) {
            "offset"
        } else {
            self.immediate_kind()
        }
    }

    /// Lo que el ensamblador exige a los operandos, en frases cortas: registros de x8 a x15,
    /// registros prohibidos y el rango del inmediato, en su
    /// [`home_base`](CompressedSpec::home_base).
    pub fn constraints(&self) -> Vec<String> {
        self.constraints_in(self.home_base())
    }

    /// Restricciones en `base`: en RV64 los desplazamientos llegan hasta 63.
    pub fn constraints_in(&self, base: Base) -> Vec<String> {
        let mut constraints = Vec::new();
        let mut seen = Vec::new();
        for (slot, name) in [(self.rd, "rd"), (self.rs1, "rs1"), (self.rs2, "rs2")] {
            let Some(slot) = slot else {
                continue;
            };
            // En las de dos operandos rd y rs1 son el mismo campo: se dice una vez.
            if seen.contains(&slot.field) {
                continue;
            }
            seen.push(slot.field);
            let name = self
                .register_name(slot.field)
                .unwrap_or_else(|| name.to_owned());
            if slot.field.is_prime() {
                constraints.push(format!("{name}: solo x8–x15 (s0, s1, a0–a5)"));
            }
            match slot.rule {
                RegRule::Any => {}
                RegRule::NotZero => constraints.push(format!("{name} ≠ x0")),
                RegRule::NotZeroNorSp => constraints.push(format!("{name} ≠ x0, sp")),
            }
        }
        if let Some(immediate) = self.form(base).immediate {
            let (mut min, mut max) = immediate.range();
            let mut scale = immediate.scale();
            // `c.lui` se escribe con los 6 bits altos, no con el valor ya desplazado.
            if self.expansion.mnemonic == Mnemonic::Lui {
                min /= scale;
                max /= scale;
                scale = 1;
            }
            if immediate.nonzero && !immediate.signed {
                min = scale;
            }
            let mut text = format!("{}: de {min} a {max}", self.immediate_prefix());
            if scale > 1 {
                text.push_str(&format!(", múltiplo de {scale}"));
            }
            if immediate.nonzero && immediate.signed {
                text.push_str(", ≠ 0");
            }
            constraints.push(text);
        }
        constraints
    }

    /// Uso concreto que el ensamblador acepta con C activada en su
    /// [`home_base`](CompressedSpec::home_base) (los saltos van a `label`).
    pub fn example(&self) -> &'static str {
        example(self.mnemonic)
    }
}

// Bits fijos juntos en una máscara y su valor, para leer cualquier tramo sin importar cómo se
// partieran en la tabla.
fn fixed_bits(form: CForm) -> (u16, u16) {
    form.fixed.iter().fold((0, 0), |(mask, word), bits| {
        let range = range_mask(bits.high, bits.low);
        (mask | range, word | ((bits.value << bits.low) & range))
    })
}

fn range_mask(high: u8, low: u8) -> u16 {
    (((1u32 << (high - low + 1)) - 1) << low) as u16
}

// Como en las de 32 bits, un `match` exhaustivo: una comprimida nueva sin ejemplo no compila.
fn example(mnemonic: CMnemonic) -> &'static str {
    use CMnemonic as C;
    match mnemonic {
        C::CAddi4spn => "c.addi4spn a0, sp, 16",
        C::CLw => "c.lw a0, 4(a1)",
        C::CSw => "c.sw a0, 8(s1)",
        C::CNop => "c.nop",
        C::CAddi => "c.addi a0, -1",
        C::CJal => "c.jal label",
        C::CLi => "c.li a0, 10",
        C::CAddi16sp => "c.addi16sp sp, -32",
        C::CLui => "c.lui t0, 0x10",
        C::CSrli => "c.srli a0, 1",
        C::CSrai => "c.srai a1, 2",
        C::CAndi => "c.andi a0, 15",
        C::CSub => "c.sub a0, a1",
        C::CXor => "c.xor a0, a1",
        C::COr => "c.or s0, a0",
        C::CAnd => "c.and a0, a1",
        C::CJ => "c.j label",
        C::CBeqz => "c.beqz a0, label",
        C::CBnez => "c.bnez s1, label",
        C::CSlli => "c.slli a0, 2",
        C::CLwsp => "c.lwsp ra, 12(sp)",
        C::CJr => "c.jr ra",
        C::CMv => "c.mv a0, s0",
        C::CEbreak => "c.ebreak",
        C::CJalr => "c.jalr t0",
        C::CAdd => "c.add a0, a1",
        C::CSwsp => "c.swsp ra, 12(sp)",
        C::CLd => "c.ld a0, 8(a1)",
        C::CSd => "c.sd a0, 16(s1)",
        C::CAddiw => "c.addiw a0, 1",
        C::CSubw => "c.subw a0, a1",
        C::CAddw => "c.addw a0, a1",
        C::CLdsp => "c.ldsp ra, 24(sp)",
        C::CSdsp => "c.sdsp ra, 24(sp)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::COMPRESSED_INSTRUCTIONS;

    // Cada comprimida en cada base en la que existe.
    fn forms() -> impl Iterator<Item = (&'static CompressedSpec, Base)> {
        COMPRESSED_INSTRUCTIONS.iter().flat_map(|spec| {
            [Base::Rv32, Base::Rv64]
                .into_iter()
                .filter(|base| spec.available_in(*base))
                .map(move |base| (spec, base))
        })
    }

    #[test]
    fn fields_cover_16_bits_without_gaps() {
        for (spec, base) in forms() {
            let mut expected_high = 15u8;
            for field in spec.fields_in(base) {
                assert_eq!(field.high, expected_high, "{} {}", spec.name, field.name);
                assert!(field.low <= field.high);
                assert_ne!(field.name, "?", "{}: bits sin dueño", spec.name);
                if let Some(value) = field.value {
                    assert!(value < 1 << field.width(), "{} {}", spec.name, field.name);
                }
                expected_high = field.low.wrapping_sub(1);
            }
            assert_eq!(expected_high, u8::MAX, "{}", spec.name);
        }
    }

    // Todo bit fijo de la tabla sale como fijo en la ficha y con su valor, y nada más es fijo:
    // los campos libres son exactamente los registros y el inmediato.
    #[test]
    fn fixed_fields_are_exactly_the_fixed_bits() {
        for (spec, base) in forms() {
            let (mask, word) = fixed_bits(spec.form(base));
            let mut field_mask = 0u16;
            let mut field_word = 0u16;
            for field in spec.fields_in(base) {
                if let Some(value) = field.value {
                    field_mask |= range_mask(field.high, field.low);
                    field_word |= (value as u16) << field.low;
                }
            }
            assert_eq!(field_mask, mask, "{} {base:?}", spec.name);
            assert_eq!(field_word, word, "{} {base:?}", spec.name);
        }
    }

    #[test]
    fn names_follow_the_specification() {
        let names = |mnemonic: CMnemonic| -> Vec<String> {
            mnemonic
                .spec()
                .fields()
                .into_iter()
                .map(|field| field.name)
                .collect()
        };
        assert_eq!(
            names(CMnemonic::CJal),
            ["funct3", "offset[11|4|9:8|10|6|7|3:1|5]", "op"]
        );
        assert_eq!(
            names(CMnemonic::CBeqz),
            ["funct3", "offset[8|4:3]", "rs1'", "offset[7:6|2:1|5]", "op"]
        );
        assert_eq!(
            names(CMnemonic::CSrli),
            [
                "funct3",
                "nzuimm[5]",
                "funct2",
                "rd'/rs1'",
                "nzuimm[4:0]",
                "op"
            ]
        );
        assert_eq!(names(CMnemonic::CAdd), ["funct4", "rd/rs1", "rs2", "op"]);
        assert_eq!(
            names(CMnemonic::CSub),
            ["funct6", "rd'/rs1'", "funct2", "rs2'", "op"]
        );
        assert_eq!(
            names(CMnemonic::CLw),
            ["funct3", "uimm[5:3]", "rs1'", "uimm[2|6]", "rd'", "op"]
        );
        assert_eq!(
            names(CMnemonic::CAddi16sp),
            ["funct3", "nzimm[9]", "rd", "nzimm[4|6|8:7|5]", "op"]
        );
        let addi16sp = CMnemonic::CAddi16sp.spec().fields();
        assert_eq!(addi16sp[2].value, Some(2));
        let nop = CMnemonic::CNop.spec().fields();
        assert!(nop.iter().all(|field| field.value.is_some()));
    }

    #[test]
    fn rv64_names_follow_the_specification() {
        let names = |mnemonic: CMnemonic| -> Vec<String> {
            mnemonic
                .spec()
                .fields()
                .into_iter()
                .map(|field| field.name)
                .collect()
        };
        assert_eq!(
            names(CMnemonic::CLd),
            ["funct3", "uimm[5:3]", "rs1'", "uimm[7:6]", "rd'", "op"]
        );
        assert_eq!(
            names(CMnemonic::CLdsp),
            ["funct3", "uimm[5]", "rd", "uimm[4:3|8:6]", "op"]
        );
        assert_eq!(
            names(CMnemonic::CSdsp),
            ["funct3", "uimm[5:3|8:6]", "rs2", "op"]
        );
        assert_eq!(
            names(CMnemonic::CAddiw),
            ["funct3", "imm[5]", "rd/rs1", "imm[4:0]", "op"]
        );
        let subw = CMnemonic::CSubw.spec().fields();
        assert_eq!(subw[0].value, Some(0b100111));
        assert_eq!(subw[2].value, Some(0b00));
        // El bit 12 de c.slli: un cero obligatorio en RV32, shamt[5] en RV64.
        let slli = CMnemonic::CSlli.spec();
        let bit12 = |base| {
            slli.fields_in(base)
                .get(1)
                .map(|f| (f.name.clone(), f.value))
        };
        assert_eq!(bit12(Base::Rv32), Some(("nzuimm[5]".to_owned(), Some(0))));
        assert_eq!(bit12(Base::Rv64), Some(("nzuimm[5]".to_owned(), None)));
    }

    #[test]
    fn constraints_say_what_the_assembler_checks() {
        assert_eq!(
            CMnemonic::CAddi.spec().constraints(),
            ["rd/rs1 ≠ x0", "nzimm: de -32 a 31, ≠ 0"]
        );
        assert_eq!(
            CMnemonic::CLw.spec().constraints(),
            [
                "rd': solo x8–x15 (s0, s1, a0–a5)",
                "rs1': solo x8–x15 (s0, s1, a0–a5)",
                "uimm: de 0 a 124, múltiplo de 4"
            ]
        );
        assert_eq!(
            CMnemonic::CLui.spec().constraints(),
            ["rd ≠ x0, sp", "nzimm: de -32 a 31, ≠ 0"]
        );
        assert_eq!(
            CMnemonic::CSrli.spec().constraints(),
            ["rd'/rs1': solo x8–x15 (s0, s1, a0–a5)", "nzuimm: de 1 a 31"]
        );
        assert_eq!(
            CMnemonic::CAddi4spn.spec().constraints(),
            [
                "rd': solo x8–x15 (s0, s1, a0–a5)",
                "nzuimm: de 4 a 1020, múltiplo de 4"
            ]
        );
        assert_eq!(
            CMnemonic::CJal.spec().constraints(),
            ["offset: de -2048 a 2046, múltiplo de 2"]
        );
        assert!(CMnemonic::CEbreak.spec().constraints().is_empty());
        assert_eq!(
            CMnemonic::CSrli.spec().constraints_in(Base::Rv64),
            ["rd'/rs1': solo x8–x15 (s0, s1, a0–a5)", "nzuimm: de 1 a 63"]
        );
        assert_eq!(
            CMnemonic::CSlli.spec().constraints_in(Base::Rv64),
            ["rd/rs1 ≠ x0", "nzuimm: de 1 a 63"]
        );
        assert_eq!(
            CMnemonic::CLd.spec().constraints(),
            [
                "rd': solo x8–x15 (s0, s1, a0–a5)",
                "rs1': solo x8–x15 (s0, s1, a0–a5)",
                "uimm: de 0 a 248, múltiplo de 8"
            ]
        );
        assert_eq!(
            CMnemonic::CLdsp.spec().constraints(),
            ["rd ≠ x0", "uimm: de 0 a 504, múltiplo de 8"]
        );
        assert_eq!(
            CMnemonic::CAddiw.spec().constraints(),
            ["rd/rs1 ≠ x0", "imm: de -32 a 31"]
        );
    }

    #[test]
    fn every_example_starts_with_its_name() {
        for spec in &COMPRESSED_INSTRUCTIONS {
            let first = spec.example().split_whitespace().next();
            assert_eq!(first, Some(spec.name), "{}", spec.example());
        }
    }
}
