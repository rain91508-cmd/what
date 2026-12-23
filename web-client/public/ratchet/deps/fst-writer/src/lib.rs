// Copyright 2024 Cornell University
// released under BSD 3-Clause License
// author: Kevin Laeufer <laeufer@cornell.edu>

mod buffer;
mod io;
mod types;
mod writer;

pub type Result<T> = std::result::Result<T, FstWriteError>;

#[derive(Debug)]
pub enum FstWriteError {
    Io(std::io::Error),
    StringTooLong(usize, String),
    TimeDecrease(u64, u64),
    InvalidSignalId(FstSignalId),
    InvalidCharacter(char),
}
impl std::fmt::Display for FstWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => write!(f, "I/O operation failed"),
            Self::StringTooLong(a, b) => {
                write!(f, "The string is too large (max length: {a}): {b}")
            }
            Self::TimeDecrease(a, b) => write!(
                f,
                "Cannot change the time from {a} to {b}. Time must always increase!"
            ),
            Self::InvalidSignalId(id) => write!(f, "Invalid signal id: {id:?}"),
            Self::InvalidCharacter(c) => {
                write!(f, "Invalid bit-vector signal character: {c}")
            }
        }
    }
}
impl std::error::Error for FstWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<std::io::Error> for FstWriteError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub use types::*;
pub use writer::{FstBodyWriter, FstHeaderWriter, open_fst};
