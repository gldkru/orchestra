//! Orchestra runtime: durable state (SQLite event log + snapshots), the
//! transactional effect outbox, and subprocess adapters. All decisions stay
//! in `orchestra-core`; this crate only persists and delivers.

pub mod config;
pub mod driver;
pub mod executor;
pub mod repo;
pub mod store;

pub use config::FileConfig;
pub use store::Store;

/// Wall clock in unix seconds, the only clock the runtime reads.
pub fn now() -> orchestra_core::Ts {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
