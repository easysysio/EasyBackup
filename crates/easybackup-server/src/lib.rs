//! The EasyBackup server as a library, so that the binary and the end-to-end
//! tests build the same router over the same storage.

pub mod alerts;
pub mod api;
pub mod auth;
pub mod check;
pub mod credentials;
pub mod history;
pub mod mail;
mod refusal;
pub mod retention;
pub mod serve;
pub mod store;
pub mod tls;
