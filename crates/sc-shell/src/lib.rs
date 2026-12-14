//! Windows shell integration. All COM code lives in this crate.

#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
mod com;
#[cfg(windows)]
pub mod contextmenu;
#[cfg(windows)]
pub mod dnd;
#[cfg(windows)]
pub mod fileop;
#[cfg(windows)]
pub mod link;
#[cfg(windows)]
pub mod network;
#[cfg(windows)]
pub mod pick;
#[cfg(windows)]
pub use com::ComApartment;
#[cfg(windows)]
pub use dnd::OleApartment;
