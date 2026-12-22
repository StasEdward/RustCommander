// No console window in any build. Debug output goes to OutputDebugString later if needed.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod archive_temp;
#[cfg(windows)]
mod askpass;
#[cfg(windows)]
mod bar_dialog;
#[cfg(windows)]
mod bar_icons;
#[cfg(windows)]
mod caption;
#[cfg(windows)]
mod cmdbar;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod config_dialog;
#[cfg(windows)]
mod connections;
#[cfg(windows)]
mod copy_dialog;
#[cfg(windows)]
mod copy_window;
#[cfg(windows)]
mod crash;
#[cfg(windows)]
mod darkmode;
#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod dnd;
#[cfg(windows)]
mod drivebar;
#[cfg(windows)]
mod edit_session;
#[cfg(windows)]
mod editor;
#[cfg(windows)]
mod filecompare;
#[cfg(windows)]
mod hexedit;
mod hotkeys_dialog;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod inline_edit;
#[cfg(windows)]
mod listscroll;
#[cfg(windows)]
mod listview;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod multirename_dialog;
#[cfg(windows)]
mod pack_dialog;
#[cfg(windows)]
mod programs;
#[cfg(windows)]
mod save;
#[cfg(windows)]
mod search;
#[cfg(windows)]
mod server_dialog;
#[cfg(windows)]
mod tabs;
#[cfg(windows)]
mod terminal;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod update;
#[cfg(windows)]
mod util;
#[cfg(windows)]
mod viewer;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    // Started by ssh to ask for a password, not by the user.
    if let Some(code) = askpass::run() {
        std::process::exit(code);
    }
    util::opt_out_of_power_throttling();
    if let Err(e) = window::run() {
        util::fatal_error(&format!("Rust Commander failed to start:\n{e}"));
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Rust Commander runs on Windows only.");
}
