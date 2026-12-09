//! The computers of the network, as Explorer's Network folder shows them (network
//! discovery: WS-Discovery and NetBIOS), for the panel's network place `\\`.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    FOLDERID_NetworkFolder, IEnumIDList, IShellFolder, KF_FLAG_DEFAULT, SHCONTF_FOLDERS,
    SHCONTF_NONFOLDERS, SHGDN_FORPARSING, SHGetDesktopFolder, SHGetKnownFolderIDList, StrRetToStrW,
};

/// The name of a computer from a Network folder item's parsing name (`\\NAME`); None for
/// anything else the folder shows (media servers, routers, printers).
fn computer_name(parsing: &str) -> Option<String> {
    let name = parsing.strip_prefix(r"\\")?;
    (!name.is_empty() && !name.contains(['\\', '/'])).then(|| name.to_string())
}

/// Frees a PIDL the shell allocated.
struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: the PIDL came from the shell's allocator and is freed once.
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
    }
}

/// The computers Explorer's Network folder shows, by name, without repeats. Discovery can
/// take seconds, and finds nothing where network discovery is off: run it off the UI
/// thread, on a thread with COM initialized.
pub fn computers() -> windows::core::Result<Vec<String>> {
    // SAFETY: plain shell calls; every PIDL is freed by its guard, every string by
    // CoTaskMemFree right after it is copied.
    unsafe {
        let network = Pidl(SHGetKnownFolderIDList(
            &FOLDERID_NetworkFolder,
            KF_FLAG_DEFAULT.0 as u32,
            None,
        )?);
        let folder: IShellFolder = SHGetDesktopFolder()?.BindToObject(network.0, None)?;
        let mut items: Option<IEnumIDList> = None;
        folder
            .EnumObjects(
                HWND::default(),
                (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0) as u32,
                &mut items,
            )
            .ok()?;
        let mut names: Vec<String> = Vec::new();
        // S_FALSE with no enumerator: an empty folder.
        let Some(items) = items else {
            return Ok(names);
        };
        loop {
            let mut child = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if items.Next(&mut child, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let child = Pidl(child[0]);
            let mut ret = STRRET::default();
            if folder
                .GetDisplayNameOf(child.0, SHGDN_FORPARSING, &mut ret)
                .is_err()
            {
                continue;
            }
            let mut text = windows::core::PWSTR::null();
            if StrRetToStrW(&mut ret, Some(child.0), &mut text).is_err() {
                continue;
            }
            let parsing = text.to_string().unwrap_or_default();
            CoTaskMemFree(Some(text.0 as *const _));
            if let Some(name) = computer_name(&parsing)
                && !names.iter().any(|n| n.eq_ignore_ascii_case(&name))
            {
                names.push(name);
            }
        }
        names.sort_by_key(|n| n.to_uppercase());
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computers_are_bare_names() {
        let _com = crate::ComApartment::init_sta().unwrap();
        // What the network holds depends on the machine (discovery may be off): only the
        // shape is checked.
        let names = computers().unwrap();
        for n in &names {
            assert!(!n.is_empty() && !n.contains('\\'), "{n:?}");
        }
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_uppercase());
        sorted.dedup_by_key(|n| n.to_uppercase());
        assert_eq!(sorted.len(), names.len(), "no repeats: {names:?}");
    }

    #[test]
    fn computer_names_come_from_parsing_names() {
        assert_eq!(computer_name(r"\\SRV-01"), Some("SRV-01".to_string()));
        assert_eq!(computer_name(r"\\srv\share"), None, "not a computer");
        assert_eq!(computer_name("uuid:1234-media-server"), None, "a device");
        assert_eq!(computer_name(r"\\"), None);
    }
}
