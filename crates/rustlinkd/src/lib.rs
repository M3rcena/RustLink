//! RustLink background daemon runtime.

pub mod daemon;

pub use daemon::{DaemonError, DaemonHandle, DaemonRuntime};
