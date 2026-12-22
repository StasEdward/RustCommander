//! UI-independent core of Rust Commander.
//!
//! Nothing in this crate creates windows, so everything here is unit-testable.

pub mod adb;
pub mod archive;
pub mod buttonbar;
pub mod command;
pub mod compare;
pub mod content;
pub mod copy;
pub mod dirsize;
pub mod entry;
pub mod filediff;
pub mod filename;
pub mod firmware;
pub mod format;
pub mod hotkeys;
pub mod ini;
pub mod listing;
pub mod mask;
pub mod multirename;
pub mod network;
pub mod panel;
pub mod path;
pub mod portable;
pub mod program;
pub mod remote;
pub mod search;
pub mod settings;
pub mod sftp;
pub mod sort;
pub mod storage;
pub mod update;
pub mod watcher;
