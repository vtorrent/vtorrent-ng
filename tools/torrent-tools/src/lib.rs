//! Standalone tools for vTorrent-NG: deterministic BEP-3 torrent creation and
//! a self-contained HTTP tracker.
//!
//! This crate is deliberately outside the main workspace so the daemon image,
//! release lockfile, and long-running soak are unaffected.

pub mod creator;
pub mod tracker;
