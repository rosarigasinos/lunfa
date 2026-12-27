//! Lunfa's core. Rust only, no Qt: everything the app does goes through here.
//!
//! - [`Command`] in, [`Event`] out ([`api`]). Every action is a command, so the UI, the
//!   CLI, tests and the MCP server all reach the same behaviour.
//! - [`Core`] runs commands on its own thread against a [`Backend`] ([`engine`]).
//! - [`session`] is the JSON-lines format scripts and agents use.

pub mod api;
mod app_lock;
pub mod backend;
pub mod backup;
mod base64;
pub mod chat;
pub mod db;
pub mod diagnose;
pub mod engine;
pub mod error;
pub mod fake;
mod forward;
pub mod guard;
pub mod ids;
pub mod logging;
pub mod media_server;
pub mod passphrase;
pub mod safety;
pub mod schedule;
pub mod search;
pub mod secrets;
pub mod server;
pub mod session;
pub mod startup;
pub mod storage;
pub mod telegram;
pub mod voice;

// The crate root re-exports each module's public items whole, so a PR that adds a type
// to a module doesn't also edit this list (it was a merge-conflict hotspot). `storage`
// is the exception: its paths and locks are called as `storage::…`, so only its error
// type is at the root.
pub use api::*;
pub use backend::*;
pub use chat::*;
pub use engine::*;
pub use error::*;
pub use fake::*;
pub use guard::*;
pub use ids::*;
pub use schedule::*;
pub use search::*;
pub use server::*;
pub use storage::StorageError;
pub use telegram::{TELEGRAM_MEDIA_MAX_BYTES, TelegramImportSummary, TelegramSavedChat};
