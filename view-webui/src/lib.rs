pub mod cache;
pub mod config;
pub mod data;
mod debug_timing;
pub mod error;
pub mod format;
pub mod highlight;
pub mod linkify;
pub mod markdown;
pub mod page;
pub mod runtime;
pub mod tracker;
pub mod url;
pub mod web;

/// Version from the repository-root `VERSION` file, exported by `build.rs`.
pub const VERSION: &str = env!("GITVIEW_VERSION");
