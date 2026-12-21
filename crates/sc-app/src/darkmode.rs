//! Dark mode plumbing: OS build detection, system preference, title bar,
//! and the optional undocumented uxtheme exports.
//!
//! Rule: every undocumented call is optional and resolved at runtime, and only on the
//! range of OS builds where it was checked (`undoc_supported`). Any failure means "stay
//! light for that element", never a crash.

use std::cell::Cell;
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::WindowsAndMessaging::{
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::{BOOL, PCSTR, s, w};

/// Windows 10 1809: first build with the (then undocumented) title bar attribute 19.
const BUILD_1809: u32 = 17763;
/// Windows 10 1903: SetPreferredAppMode (ordinal 135) has its current signature.
const BUILD_1903: u32 = 18362;
/// Insider build where DWMWA_USE_IMMERSIVE_DARK_MODE moved to 20 (shipped in 20H1).
const BUILD_ATTR20: u32 = 18985;
/// Windows 11: the "DarkMode_Explorer" style has a list of its own (`dark_list_rows`).
const BUILD_WIN11: u32 = 22000;
/// First build on which the undocumented uxtheme ordinals have not been checked. They are
/// known to have the signatures declared below from 1903 up to Windows 11 25H2 (26200);
/// 24H2 and 25H2 and their Insider flights share one code base, numbered 26xxx. Ordinals
/// carry no name, so a later release could put another function behind one, and calling
/// it with our arguments could crash. Raise this after checking a new release.
const BUILD_UNVERIFIED: u32 = 27000;

/// True if the undocumented uxtheme ordinals may be called on `build`. On 1809 ordinal 135
/// is AllowDarkModeForApp with a different signature; past [`BUILD_UNVERIFIED`] nobody has
/// checked. Elsewhere the app stays light where uxtheme draws (menus, scrollbars).
fn undoc_supported(build: u32) -> bool {
    (BUILD_1903..BUILD_UNVERIFIED).contains(&build)
}

/// True if the "DarkMode_Explorer" style of Windows build `build` paints the rows of a
/// list dark (`DarkMode::dark_list_rows`).
fn list_rows_dark(build: u32) -> bool {
    build >= BUILD_WIN11
}

/// Environment variable with a Windows build to act as, for example `14393` (Windows
/// Server 2016): what an older Windows gets of the dark theme can then be seen on a
/// newer one. Only a lower build than the real one is taken, so that nothing is called
/// that this Windows may not have.
const ENV_AS_BUILD: &str = "RUSTCOMMANDER_AS_BUILD";

/// The build to go by on Windows build `real`, given what `ENV_AS_BUILD` holds.
fn acted_build(real: u32, wanted: Option<&str>) -> u32 {
    match wanted.and_then(|w| w.trim().parse::<u32>().ok()) {
        Some(b) if b < real => b,
        _ => real,
    }
}

const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
const DWMWA_USE_IMMERSIVE_DARK_MODE_OLD: i32 = 19;

/// uxtheme `PreferredAppMode` values (undocumented enum).
const APP_MODE_FORCE_DARK: i32 = 2;
const APP_MODE_FORCE_LIGHT: i32 = 3;

type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type AllowDarkModeForWindowFn = unsafe extern "system" fn(HWND, bool) -> bool;
type VoidFn = unsafe extern "system" fn();

/// Undocumented uxtheme exports, by ordinal. Each one may be missing.
struct UxThemeApi {
    set_preferred_app_mode: Option<SetPreferredAppModeFn>, // ordinal 135
    allow_dark_mode_for_window: Option<AllowDarkModeForWindowFn>, // ordinal 133
    flush_menu_themes: Option<VoidFn>,                     // ordinal 136
    refresh_immersive_color_policy_state: Option<VoidFn>,  // ordinal 104
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndocStatus {
    Active,
    DisabledInSettings,
    /// OS too old or newer than the last verified build, or uxtheme did not export the
    /// ordinals.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleBarStatus {
    NotTried,
    Attribute(i32),
    Unsupported,
}

pub struct DarkMode {
    /// The build the app goes by: the real one, or a lower one it was told to act as
    /// (`ENV_AS_BUILD`).
    build: u32,
    real_build: u32,
    uxtheme: Option<UxThemeApi>,
    undoc_status: UndocStatus,
    /// Cell: updated from apply_to_window, which must work through a shared reference
    /// because it re-enters the window procedure.
    title_bar: Cell<TitleBarStatus>,
}

impl DarkMode {
    pub fn new(allow_undocumented: bool) -> Self {
        let real_build = os_build().unwrap_or(0);
        let wanted = std::env::var(ENV_AS_BUILD).ok();
        let build = acted_build(real_build, wanted.as_deref());
        let (uxtheme, undoc_status) = if !allow_undocumented {
            (None, UndocStatus::DisabledInSettings)
        } else if !undoc_supported(build) {
            (None, UndocStatus::Unavailable)
        } else {
            match load_uxtheme() {
                Some(api) => (Some(api), UndocStatus::Active),
                None => (None, UndocStatus::Unavailable),
            }
        };
        Self {
            build,
            real_build,
            uxtheme,
            undoc_status,
            title_bar: Cell::new(TitleBarStatus::NotTried),
        }
    }

    pub fn build(&self) -> u32 {
        self.build
    }

    /// The build of this Windows, whatever the app was told to act as.
    pub fn real_build(&self) -> u32 {
        self.real_build
    }

    /// Whether Windows can make the title bar of a window dark (`apply_to_window`). Where
    /// it cannot, the main window paints its own for the dark theme (`caption`).
    pub fn dark_title_bar(&self) -> bool {
        self.build >= BUILD_1809
    }

    pub fn undoc_status(&self) -> UndocStatus {
        self.undoc_status
    }

    /// True when the undocumented uxtheme exports are loaded and allowed.
    pub fn undoc_active(&self) -> bool {
        self.uxtheme.is_some()
    }

    /// Whether Windows paints the rows of a dark list in dark colors itself: its selected
    /// row, and lines between its columns. The "DarkMode_Explorer" style does on Windows
    /// 11 (seen on 25H2). On Windows 10 (seen on a build with the undocumented dark mode)
    /// that style only makes the scroll bars dark: the selected row stays in the light
    /// system colors, and there are no lines. Where this is false, the owner of a dark
    /// list paints both (`listview::draw_selected_row`, `listview::draw_column_lines`).
    pub fn dark_list_rows(&self) -> bool {
        self.undoc_active() && list_rows_dark(self.build)
    }

    /// Per-window dark flag for child controls (scrollbars, header). No-op without uxtheme.
    /// Returns true if the flag could be set.
    pub fn allow_dark_for_window(&self, hwnd: HWND, dark: bool) -> bool {
        match self
            .uxtheme
            .as_ref()
            .and_then(|a| a.allow_dark_mode_for_window)
        {
            // SAFETY: valid HWND owned by this thread; see set_app_dark for the pointer origin.
            Some(f) => unsafe { f(hwnd, dark) },
            None => false,
        }
    }

    pub fn title_bar_status(&self) -> TitleBarStatus {
        self.title_bar.get()
    }

    /// Process-wide mode for menus and other uxtheme-drawn parts. No-op without uxtheme.
    pub fn set_app_dark(&self, dark: bool) {
        let Some(api) = &self.uxtheme else { return };
        // SAFETY: pointers were resolved from uxtheme.dll (kept loaded for the process lifetime)
        // on a build where these ordinals have the declared signatures.
        unsafe {
            if let Some(f) = api.set_preferred_app_mode {
                f(if dark {
                    APP_MODE_FORCE_DARK
                } else {
                    APP_MODE_FORCE_LIGHT
                });
            }
            if let Some(f) = api.refresh_immersive_color_policy_state {
                f();
            }
            if let Some(f) = api.flush_menu_themes {
                f();
            }
        }
    }

    /// Applies dark/light to one top-level window: title bar (documented) and
    /// per-window uxtheme flag (undocumented, optional).
    pub fn apply_to_window(&self, hwnd: HWND, dark: bool) {
        if let Some(f) = self
            .uxtheme
            .as_ref()
            .and_then(|a| a.allow_dark_mode_for_window)
        {
            // SAFETY: valid HWND owned by this thread; see set_app_dark for the pointer origin.
            unsafe { f(hwnd, dark) };
        }
        self.title_bar.set(self.set_title_bar(hwnd, dark));
        // Win10 does not repaint the non-client area by itself after the attribute changes.
        // SAFETY: valid HWND; flags only request a frame recalculation.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    fn set_title_bar(&self, hwnd: HWND, dark: bool) -> TitleBarStatus {
        let value = BOOL::from(dark);
        let mut attrs: &[i32] = &[];
        if self.build >= BUILD_ATTR20 {
            attrs = &[
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_USE_IMMERSIVE_DARK_MODE_OLD,
            ];
        } else if self.build >= BUILD_1809 {
            attrs = &[DWMWA_USE_IMMERSIVE_DARK_MODE_OLD];
        }
        for &attr in attrs {
            // SAFETY: valid HWND; pvattribute points to a BOOL of the size passed.
            let ok = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(attr),
                    &value as *const BOOL as *const _,
                    size_of::<BOOL>() as u32,
                )
            }
            .is_ok();
            if ok {
                return TitleBarStatus::Attribute(attr);
            }
        }
        TitleBarStatus::Unsupported
    }
}

/// Reads `AppsUseLightTheme`. Missing or unreadable means light.
pub fn system_prefers_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: output buffer is a u32 and size matches; strings are static NUL-terminated.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    rc == ERROR_SUCCESS && value == 0
}

/// Real OS build number via RtlGetVersion (GetVersionEx lies without a matching manifest entry).
fn os_build() -> Option<u32> {
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    // SAFETY: ntdll is always loaded; the export has this documented signature.
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, s!("RtlGetVersion"))?;
        let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        (rtl_get_version(&mut info) == 0).then_some(info.dwBuildNumber)
    }
}

fn load_uxtheme() -> Option<UxThemeApi> {
    // SAFETY: loads a system DLL from System32 only. The module is never freed, so the
    // resolved pointers stay valid for the process lifetime.
    let module =
        unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
    let by_ordinal = |ordinal: u16| {
        // SAFETY: MAKEINTRESOURCEA-style ordinal lookup; a missing ordinal returns None.
        unsafe { GetProcAddress(module, PCSTR(ordinal as usize as *const u8)) }
    };
    // SAFETY: all transmutes below: function pointer types match the exports' signatures on
    // the builds `undoc_supported` accepts, the only ones this is called on.
    let api = unsafe {
        UxThemeApi {
            set_preferred_app_mode: by_ordinal(135)
                .map(|p| std::mem::transmute::<_, SetPreferredAppModeFn>(p)),
            allow_dark_mode_for_window: by_ordinal(133)
                .map(|p| std::mem::transmute::<_, AllowDarkModeForWindowFn>(p)),
            flush_menu_themes: by_ordinal(136).map(|p| std::mem::transmute::<_, VoidFn>(p)),
            refresh_immersive_color_policy_state: by_ordinal(104)
                .map(|p| std::mem::transmute::<_, VoidFn>(p)),
        }
    };
    // Without SetPreferredAppMode the rest is pointless.
    api.set_preferred_app_mode.is_some().then_some(api)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_acts_as_an_older_windows_only() {
        assert_eq!(acted_build(26200, None), 26200);
        assert_eq!(acted_build(26200, Some("14393")), 14393);
        assert_eq!(acted_build(26200, Some(" 17763 ")), 17763);
        // Never as a newer one: its functions may not be there.
        assert_eq!(acted_build(14393, Some("26200")), 14393);
        assert_eq!(acted_build(26200, Some("")), 26200);
        assert_eq!(acted_build(26200, Some("old")), 26200);
    }

    #[test]
    fn only_windows_11_paints_the_rows_of_a_dark_list_itself() {
        assert!(!list_rows_dark(BUILD_1903));
        assert!(!list_rows_dark(19045), "Windows 10 22H2");
        assert!(list_rows_dark(22000), "Windows 11 21H2");
        assert!(list_rows_dark(26200), "Windows 11 25H2");
    }

    #[test]
    fn undocumented_exports_are_used_only_on_verified_builds() {
        assert!(!undoc_supported(0), "unknown build");
        assert!(
            !undoc_supported(BUILD_1809),
            "ordinal 135 has another signature"
        );
        assert!(undoc_supported(BUILD_1903));
        assert!(undoc_supported(19045), "Windows 10 22H2");
        assert!(undoc_supported(22631), "Windows 11 23H2");
        assert!(undoc_supported(26100), "Windows 11 24H2");
        assert!(undoc_supported(26200), "Windows 11 25H2");
        assert!(!undoc_supported(BUILD_UNVERIFIED));
        assert!(!undoc_supported(30000));
    }
}
