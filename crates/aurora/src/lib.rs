//! Aurora/Eclipse engine file formats and resource management.

pub mod dao;
pub mod det;
pub mod erf;
pub mod error;
pub mod filetype;
pub mod gda;
pub mod gff3;
pub mod gff4;
pub mod gff4_write;
pub mod hash;
pub mod locstring;
pub mod resman;
pub mod tlk;

pub use error::{Error, Result};
