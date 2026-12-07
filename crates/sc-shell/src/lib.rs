//! Windows shell integration. All COM code lives in this crate.

#[cfg(windows)]
mod com;
#[cfg(windows)]
pub mod contextmenu;
#[cfg(windows)]
pub mod fileop;
#[cfg(windows)]
pub use com::ComApartment;
