//! The shares of a computer (`\\server`), listed like a folder's entries, for the panel's
//! network places (see `WPath::net_level`). The computers of the network come from the
//! shell (`sc_shell::network`), which finds them as Explorer's Network folder does.

use crate::entry::Entry;
use crate::path::{NetLevel, WPath};

const ATTR_DIRECTORY: u32 = 0x10;

/// HRESULT for "not a computer".
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;

/// The disk shares of `computer` (`\\server`), admin shares such as `c$` included, as
/// folder entries. Printers, IPC and device shares are left out. The call goes over the
/// network: run it off the UI thread. A computer that wants other credentials answers
/// with access denied or a logon failure (as an HRESULT).
#[cfg(windows)]
pub fn shares(computer: &WPath) -> Result<Vec<Entry>, i32> {
    use windows::Win32::NetworkManagement::NetManagement::{
        MAX_PREFERRED_LENGTH, NetApiBufferFree,
    };
    use windows::Win32::Storage::FileSystem::{
        NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_MASK,
    };
    use windows::core::PCWSTR;
    if computer.net_level() != Some(NetLevel::Computer) {
        return Err(E_INVALIDARG);
    }
    let server = computer.to_shell_display_nul();
    let mut buf: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total) = (0u32, 0u32);
    // SAFETY: server is NUL-terminated; the out pointers are valid for the call. The
    // buffer the call allocates is freed below with NetApiBufferFree, whatever happened.
    let rc = unsafe {
        NetShareEnum(
            PCWSTR(server.as_ptr()),
            1,
            &mut buf,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
            None,
        )
    };
    let entries = if rc == 0 && !buf.is_null() {
        // SAFETY: on success the buffer holds `read` SHARE_INFO_1 records whose strings
        // live in the same buffer, which is still allocated here.
        let infos =
            unsafe { std::slice::from_raw_parts(buf as *const SHARE_INFO_1, read as usize) };
        let entries = infos
            .iter()
            .filter(|i| i.shi1_type.0 & STYPE_MASK.0 == STYPE_DISKTREE.0)
            // SAFETY: shi1_netname is a NUL-terminated string in the buffer.
            .map(|i| unsafe { i.shi1_netname.as_wide() })
            .filter(|name| !name.is_empty())
            .map(|name| Entry::new(name, 0, 0, ATTR_DIRECTORY))
            .collect();
        Ok(entries)
    } else {
        Err((0x8007_0000 | (rc & 0xFFFF)) as i32)
    };
    if !buf.is_null() {
        // SAFETY: the buffer came from NetShareEnum and is freed once.
        unsafe {
            NetApiBufferFree(Some(buf as *const _));
        }
    }
    entries
}

#[cfg(not(windows))]
pub fn shares(_computer: &WPath) -> Result<Vec<Entry>, i32> {
    Err(E_INVALIDARG)
}

/// The computer of a UNC path (`\\server\share\...` → `server`), else None.
pub fn computer_of(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\")?;
    let name = rest.split(['\\', '/']).next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// The computers of the network drives connected or remembered for the user (`net use`),
/// by name, without repeats. Asks only the local network provider: fast, no traffic.
#[cfg(windows)]
pub fn connected_computers() -> Vec<String> {
    use windows::Win32::Foundation::{HANDLE, NO_ERROR};
    use windows::Win32::NetworkManagement::WNet::{
        NETRESOURCEW, RESOURCE_CONNECTED, RESOURCE_REMEMBERED, RESOURCETYPE_DISK,
        WNET_OPEN_ENUM_USAGE, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW,
    };
    let mut names: Vec<String> = Vec::new();
    for scope in [RESOURCE_CONNECTED, RESOURCE_REMEMBERED] {
        let mut handle = HANDLE::default();
        // SAFETY: valid out pointer; the handle is closed below.
        let opened = unsafe {
            WNetOpenEnumW(
                scope,
                RESOURCETYPE_DISK,
                WNET_OPEN_ENUM_USAGE(0),
                None,
                &mut handle,
            )
        };
        if opened != NO_ERROR {
            continue;
        }
        // u64 elements keep the buffer aligned for the NETRESOURCEW records in it.
        let mut buf = vec![0u64; 2048];
        loop {
            let mut count = u32::MAX; // as many as fit
            let mut size = (buf.len() * 8) as u32;
            // SAFETY: valid handle; buf is writable for `size` bytes.
            let rc = unsafe {
                WNetEnumResourceW(handle, &mut count, buf.as_mut_ptr().cast(), &mut size)
            };
            if rc != NO_ERROR {
                break; // ERROR_NO_MORE_ITEMS, or a failure: what was read stays
            }
            // SAFETY: on success the buffer starts with `count` NETRESOURCEW records whose
            // strings point into the same buffer.
            let items = unsafe {
                std::slice::from_raw_parts(buf.as_ptr() as *const NETRESOURCEW, count as usize)
            };
            for item in items {
                if item.lpRemoteName.is_null() {
                    continue;
                }
                // SAFETY: a NUL-terminated string in the buffer.
                let remote = unsafe { item.lpRemoteName.to_string() }.unwrap_or_default();
                if let Some(name) = computer_of(&remote)
                    && !names.iter().any(|n| n.eq_ignore_ascii_case(&name))
                {
                    names.push(name);
                }
            }
        }
        // SAFETY: the handle came from WNetOpenEnumW and is closed once.
        unsafe {
            let _ = WNetCloseEnum(handle);
        }
    }
    names
}

#[cfg(not(windows))]
pub fn connected_computers() -> Vec<String> {
    Vec::new()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::path::WPath;

    #[test]
    fn the_disk_shares_of_this_computer_are_listed_as_folders() {
        let names = |c: &str| -> Vec<String> {
            shares(&WPath::parse(c).unwrap())
                .unwrap()
                .iter()
                .inspect(|e| assert!(e.is_dir()))
                .map(|e| String::from_utf16_lossy(&e.name).to_uppercase())
                .collect()
        };
        let here = names(r"\\127.0.0.1");
        assert!(
            here.iter().any(|n| n == "C$"),
            "admin shares count: {here:?}"
        );
        assert!(!here.iter().any(|n| n == "IPC$"), "not a disk: {here:?}");
    }

    #[test]
    fn computers_of_connected_drives_are_bare_names() {
        for n in connected_computers() {
            assert!(!n.is_empty() && !n.contains('\\'), "{n:?}");
        }
    }

    #[test]
    fn the_computer_of_a_share_path() {
        assert_eq!(computer_of(r"\\srv\c$"), Some("srv".to_string()));
        assert_eq!(
            computer_of(r"\\10.1.2.3\share\dir"),
            Some("10.1.2.3".to_string())
        );
        assert_eq!(computer_of(r"C:\x"), None);
        assert_eq!(computer_of(r"\\"), None);
    }

    #[test]
    fn only_a_computer_has_shares() {
        assert!(shares(&WPath::parse(r"C:\").unwrap()).is_err());
        assert!(shares(&WPath::network()).is_err());
    }
}
