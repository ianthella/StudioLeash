pub mod admission;
pub mod app;
pub mod approval;
pub mod bridge;
pub mod clipboard;
pub mod config;
pub mod job;
pub mod log_view;
pub mod markup;
pub mod permissions;
pub mod server;
pub mod single_instance;
pub mod studio;
pub mod studio_supervisor;
pub mod tunnel;

pub const NAME: &str = "StudioLeash";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
