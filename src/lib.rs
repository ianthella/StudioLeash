pub mod admission;
pub mod app;
pub mod bridge;
pub mod clipboard;
pub mod config;
pub mod job;
pub mod server;
pub mod single_instance;
pub mod studio;
pub mod studio_supervisor;
pub mod tunnel;

pub const NAME: &str = "StudioLeash";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
