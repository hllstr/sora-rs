#![recursion_limit = "256"]

#[macro_use]
pub mod macros;
pub mod client;
pub mod commands;
pub mod config;
pub mod handler;
pub mod logger;
pub mod state;
pub mod store;
pub mod utils;

pub use config::{AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode};
pub use state::AppState;
pub use store::{
    JsonlStore, MessageStore, StoreDiskUsage, StoredMessage, calculate_disk_usage, format_bytes,
};
