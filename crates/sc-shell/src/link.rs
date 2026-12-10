//! Reading shortcuts (`.lnk`).

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR, Result};

/// What a shortcut starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Link {
    /// The file or folder it points to.
    pub target: String,
    pub args: String,
    pub dir: String,
    /// The icon file and index it names, if any.
    pub icon: Option<(String, i32)>,
}

/// Longest text a shortcut holds (`INFOTIPSIZE`, and paths may be longer).
const TEXT: usize = 2048;

fn text(read: impl FnOnce(&mut [u16]) -> Result<()>) -> String {
    let mut buf = vec![0u16; TEXT];
    if read(&mut buf).is_err() {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buf[..len])
}

/// Reads the shortcut `path`. None when it cannot be read or points to no file: a Store
/// app, or a program Windows Installer puts in place on first use. The target is not
/// looked for if it has moved. The thread must be in a COM apartment; may block (network).
pub fn resolve(path: &str) -> Option<Link> {
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: plain object creation; the path is NUL-terminated; every buffer is passed
    // with its length.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let target = text(|b| link.GetPath(b, std::ptr::null_mut(), 0));
        // An advertised shortcut gives its icon's file here instead of the program.
        if target.is_empty() || target.to_ascii_lowercase().contains(r"\windows\installer\") {
            return None;
        }
        let mut index = 0;
        let icon = text(|b| link.GetIconLocation(b, &mut index));
        Some(Link {
            target,
            args: text(|b| link.GetArguments(b)),
            dir: text(|b| link.GetWorkingDirectory(b)),
            icon: (!icon.is_empty()).then_some((icon, index)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ComApartment;

    #[test]
    fn a_shortcut_is_read_back() {
        let _com = ComApartment::init_sta().unwrap();
        let dir = std::env::temp_dir().join(format!("sc-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lnk = dir.join("test.lnk").to_string_lossy().to_string();
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (target, args, icon, lnk_w) = (
            w(r"C:\Windows\System32\notepad.exe"),
            w("/a \"x y\""),
            w(r"C:\Windows\System32\shell32.dll"),
            w(&lnk),
        );
        // SAFETY: NUL-terminated strings that outlive the calls.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(PCWSTR(target.as_ptr())).unwrap();
            link.SetArguments(PCWSTR(args.as_ptr())).unwrap();
            link.SetIconLocation(PCWSTR(icon.as_ptr()), 4).unwrap();
            let file: IPersistFile = link.cast().unwrap();
            file.Save(PCWSTR(lnk_w.as_ptr()), true).unwrap();
        }
        let got = resolve(&lnk).unwrap();
        assert!(
            got.target
                .eq_ignore_ascii_case(r"C:\Windows\System32\notepad.exe")
        );
        assert_eq!(got.args, "/a \"x y\"");
        assert_eq!(got.icon.map(|i| i.1), Some(4));
        assert_eq!(resolve(&dir.join("none.lnk").to_string_lossy()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
