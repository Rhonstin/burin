//! Core of Burin, a Tauri port of balenaEtcher: drive enumeration, image
//! sources, multi-destination writing and verification.
//!
//! This crate is platform-aware but UI-agnostic. The privileged part
//! (actually writing to block devices) lives in the `burin-writer` binary,
//! which is a thin wrapper around [`writer::flash`].

pub mod aligned;
pub mod constraints;
pub mod drive;
pub mod error;
pub mod http;
pub mod protocol;
pub mod source;
pub mod writer;

mod device;

pub use error::{Error, Result};
