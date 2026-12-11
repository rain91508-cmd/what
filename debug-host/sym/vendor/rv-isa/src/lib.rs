//! Tabla de instrucciones de RISC-V (RV32I y RV64I con M y la extensión C), codificación y decodificación.
//!
//! La tabla ([`INSTRUCTIONS`] y [`PSEUDO_INSTRUCTIONS`]) es la fuente única de lo que admite
//! rvscope: el ensamblador, el simulador y la chuleta de la interfaz salen de ella.

mod compressed;
mod compressed_layout;
mod format;
mod instruction;
mod isa;
mod layout;
mod pseudo;
mod register;
mod table;

pub use compressed::{
    CBases, CForm, CFormat, CImmediate, CMnemonic, COMPRESSED_INSTRUCTIONS, COperands, CRegField,
    CRegSlot, CompressedInstruction, CompressedSpec, Expansion, FixedBits, ImmPiece, RegRule,
    Source, find_compressed, is_compressed,
};
pub use compressed_layout::CompressedField;
pub use format::{BitField, Format};
pub use instruction::{DecodeError, EncodeError, Instruction, fence_set};
pub use isa::{Base, Isa, UnknownIsa};
pub use layout::EncodedField;
pub use pseudo::{PSEUDO_INSTRUCTIONS, PseudoSpec, find_pseudo};
pub use register::{REGISTERS, Reg, RegisterInfo, RegisterStyle, Saver};
pub use table::{
    Encoding, Extension, Group, INSTRUCTIONS, InstructionSpec, Mnemonic, Operands, find,
};
