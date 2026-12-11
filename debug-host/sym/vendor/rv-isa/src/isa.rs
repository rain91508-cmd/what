//! Variante de la ISA con la que se ensambla y se ejecuta (ADR 0007): base de 32 o 64 bits y la
//! extensión C activada o no.

use std::fmt;
use std::str::FromStr;

use serde::Serialize;
use thiserror::Error;

/// Base entera: anchura de los registros y de las direcciones (XLEN).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    #[default]
    Rv32,
    Rv64,
}

impl Base {
    /// Bits de los registros enteros.
    pub fn xlen(self) -> u32 {
        match self {
            Base::Rv32 => 32,
            Base::Rv64 => 64,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Base::Rv32 => "RV32",
            Base::Rv64 => "RV64",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct Isa {
    pub base: Base,
    /// Extensión C: instrucciones comprimidas de 16 bits y saltos a direcciones pares.
    pub compressed: bool,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("ISA desconocida «{0}»; las admitidas son {list}", list = selectable_ids())]
pub struct UnknownIsa(pub String);

fn selectable_ids() -> String {
    let ids: Vec<&str> = Isa::ALL.iter().map(|isa| isa.id()).collect();
    match ids.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} y {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl Isa {
    /// La de clase, y la que se usa si no se elige otra.
    pub const RV32IM: Isa = Isa {
        base: Base::Rv32,
        compressed: false,
    };
    pub const RV32IMC: Isa = Isa {
        base: Base::Rv32,
        compressed: true,
    };
    pub const RV64IM: Isa = Isa {
        base: Base::Rv64,
        compressed: false,
    };
    pub const RV64IMC: Isa = Isa {
        base: Base::Rv64,
        compressed: true,
    };

    /// Las que ensambla y ejecuta el núcleo, la de por defecto primero. La web puede ofrecer
    /// menos: elige ella cuáles enseña.
    pub const ALL: [Isa; 4] = [Isa::RV32IM, Isa::RV32IMC, Isa::RV64IM, Isa::RV64IMC];

    pub fn name(self) -> &'static str {
        match (self.base, self.compressed) {
            (Base::Rv32, false) => "RV32IM",
            (Base::Rv32, true) => "RV32IMC",
            (Base::Rv64, false) => "RV64IM",
            (Base::Rv64, true) => "RV64IMC",
        }
    }

    /// Identificador en minúsculas, el que entiende `from_str`: para la CLI, la web y los
    /// enlaces.
    pub fn id(self) -> &'static str {
        match (self.base, self.compressed) {
            (Base::Rv32, false) => "rv32im",
            (Base::Rv32, true) => "rv32imc",
            (Base::Rv64, false) => "rv64im",
            (Base::Rv64, true) => "rv64imc",
        }
    }

    /// Alineamiento de las instrucciones en bytes: con C, IALIGN pasa a 16 bits.
    pub fn instruction_alignment(self) -> u32 {
        if self.compressed { 2 } else { 4 }
    }
}

impl fmt::Display for Isa {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

impl FromStr for Isa {
    type Err = UnknownIsa;

    /// Acepta el nombre de una de [`Isa::ALL`] sin distinguir mayúsculas (`rv32im`, `RV32IMC`).
    fn from_str(text: &str) -> Result<Isa, UnknownIsa> {
        let wanted = text.to_ascii_lowercase();
        Isa::ALL
            .into_iter()
            .find(|isa| isa.id() == wanted)
            .ok_or_else(|| UnknownIsa(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_the_classroom_isa() {
        assert_eq!(Isa::default(), Isa::RV32IM);
        assert_eq!(Isa::ALL[0], Isa::default());
        assert_eq!(Isa::default().instruction_alignment(), 4);
        assert_eq!(Isa::RV32IMC.instruction_alignment(), 2);
        assert_eq!(Isa::RV64IMC.instruction_alignment(), 2);
        assert_eq!(Isa::RV64IM.base.xlen(), 64);
    }

    #[test]
    fn names_round_trip() {
        for isa in Isa::ALL {
            assert_eq!(isa.name().parse::<Isa>(), Ok(isa));
            assert_eq!(isa.to_string().to_lowercase().parse::<Isa>(), Ok(isa));
            assert_eq!(isa.id().parse::<Isa>(), Ok(isa));
        }
        for isa in [Isa::RV32IM, Isa::RV32IMC, Isa::RV64IM, Isa::RV64IMC] {
            assert_eq!(isa.id(), isa.name().to_lowercase());
            assert!(isa.name().starts_with(isa.base.name()));
        }
        assert_eq!(
            "rv64gc".parse::<Isa>(),
            Err(UnknownIsa("rv64gc".to_owned()))
        );
    }

    #[test]
    fn every_isa_can_be_chosen_by_name() {
        assert_eq!("RV64IMC".parse::<Isa>(), Ok(Isa::RV64IMC));
        assert_eq!(
            UnknownIsa("x".to_owned()).to_string(),
            "ISA desconocida «x»; las admitidas son rv32im, rv32imc, rv64im y rv64imc"
        );
    }
}
