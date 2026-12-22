//! Platform-independent parts of Culprit: event decoding, growth attribution,
//! storage and queries. Everything that touches macOS lives in the CLI crate.

pub mod demo;
pub mod fold;
pub mod fsevents;
pub mod index;
pub mod query;
pub mod store;
pub mod time;
pub mod tracker;
pub mod tree;
pub mod units;

/// Where the recorder keeps history. Owned by root, readable by admins.
pub const DATA_DIR: &str = "/Library/Application Support/Culprit";
pub const DB_FILE: &str = "history.db";

pub fn default_db() -> std::path::PathBuf {
    std::path::Path::new(DATA_DIR).join(DB_FILE)
}
