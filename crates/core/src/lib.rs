//! nine-router-core — domain murni aplikasi 9Router versi Rust.
//! Tujuan: tipe domain, kompatibilitas format legacy, translasi format API AI, RTK token-saver, kripto auth.
//! Tidak ada I/O jaringan/database di crate ini supaya bisa diuji tanpa server (unit test di tiap modul).

pub mod auth;
pub mod catalog;
pub mod error;
pub mod providers;
pub mod rtk;
pub mod settings;
pub mod translate;

pub use error::{CoreError, CoreResult};
