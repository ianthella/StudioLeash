pub mod auth;
pub mod bridge;
pub mod config;
pub mod server;
pub mod studio;

pub const NAME: &str = "StudioLeash";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
