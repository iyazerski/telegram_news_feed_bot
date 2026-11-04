//! Pieces shared by the Rust services: settings loading, logging and shutdown, the database pool, the stored app
//! settings, and the Telegram Bot API.

pub mod config;
pub mod database;
pub mod runtime;
pub mod settings;
pub mod telegram;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
