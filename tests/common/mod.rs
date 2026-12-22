mod log_lines;

pub use log_lines::log_lines;

/// The compiled service. Follows the package name, so renaming the template keeps it working.
pub const SERVICE: &str = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")));
