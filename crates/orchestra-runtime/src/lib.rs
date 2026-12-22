//! Orchestra runtime: durable state (SQLite: state and event log), the
//! transactional effect outbox, and subprocess adapters. All decisions stay
//! in `orchestra-core`; this crate only persists and delivers.

pub mod config;
pub mod driver;
pub mod exe;
pub mod executor;
pub mod repo;
pub mod store;

pub use config::FileConfig;
pub use store::{NewerFormat, Store};

/// This build: the package version, and its commit when known (`build.rs`).
/// The version alone is the same for every build between two releases.
pub const VERSION: &str = env!("ORCHESTRA_VERSION");

/// Wall clock in unix seconds, the only clock the runtime reads.
pub fn now() -> orchestra_core::Ts {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
