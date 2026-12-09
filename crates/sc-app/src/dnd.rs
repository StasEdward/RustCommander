//! Rules of drag and drop into the panels: which effect a drag shows and which drops are
//! refused. The COM side lives in `sc_shell::dnd`, the wiring in `window.rs`.

use sc_core::copy::names::is_inside;
use sc_core::path::WPath;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_RBUTTON, MK_SHIFT};

/// Shift held: the drop opens Move (F6) instead of Copy (F5), as in Total Commander.
pub fn wants_move(keys: u32) -> bool {
    keys & MK_SHIFT.0 != 0
}

/// The right button drives the drag: the drop asks Copy / Move first.
pub fn right_button(keys: u32) -> bool {
    keys & MK_RBUTTON.0 != 0
}

/// Effect to show for a drop that would copy or move: the wanted one if the source allows
/// it, else the other of the two, else none.
pub fn effect(is_move: bool, allowed: DROPEFFECT) -> DROPEFFECT {
    let (want, other) = if is_move {
        (DROPEFFECT_MOVE, DROPEFFECT_COPY)
    } else {
        (DROPEFFECT_COPY, DROPEFFECT_MOVE)
    };
    if allowed.0 & want.0 != 0 {
        want
    } else if allowed.0 & other.0 != 0 {
        other
    } else {
        DROPEFFECT_NONE
    }
}

/// False for a drop that cannot do anything: into one of the dragged folders or below
/// it, or into the folder all the items already are in.
pub fn drop_allowed(target: &WPath, sources: &[WPath]) -> bool {
    if sources.is_empty() || sources.iter().any(|s| is_inside(target, s)) {
        return false;
    }
    let same_folder = sources.iter().all(|s| {
        s.parent()
            .is_some_and(|(parent, _)| is_inside(&parent, target) && is_inside(target, &parent))
    });
    !same_folder
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::DROPEFFECT_LINK;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    #[test]
    fn shift_means_move() {
        assert!(wants_move(MK_SHIFT.0));
        assert!(!wants_move(0));
        assert!(right_button(MK_RBUTTON.0 | MK_SHIFT.0));
        assert!(!right_button(MK_SHIFT.0));
    }

    #[test]
    fn effect_falls_back_to_allowed() {
        let all = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);
        assert_eq!(effect(false, all), DROPEFFECT_COPY);
        assert_eq!(effect(true, all), DROPEFFECT_MOVE);
        assert_eq!(effect(false, DROPEFFECT_MOVE), DROPEFFECT_MOVE);
        assert_eq!(effect(true, DROPEFFECT_COPY), DROPEFFECT_COPY);
        assert_eq!(effect(true, DROPEFFECT_LINK), DROPEFFECT_NONE);
    }

    #[test]
    fn refuses_into_itself_or_inside() {
        let src = [p(r"C:\data\photos"), p(r"C:\data\a.txt")];
        assert!(!drop_allowed(&p(r"C:\data\photos"), &src));
        assert!(!drop_allowed(&p(r"C:\DATA\Photos\2024"), &src));
    }

    #[test]
    fn refuses_same_folder() {
        let src = [p(r"C:\data\photos"), p(r"C:\data\a.txt")];
        assert!(!drop_allowed(&p(r"c:\Data"), &src));
        assert!(!drop_allowed(&p(r"C:\"), &[p(r"C:\a.txt")]));
    }

    #[test]
    fn allows_other_folder() {
        let src = [p(r"C:\data\photos"), p(r"C:\data\a.txt")];
        assert!(drop_allowed(&p(r"D:\backup"), &src));
        assert!(drop_allowed(&p(r"C:\"), &src));
        assert!(drop_allowed(&p(r"C:\data\other"), &src));
        // Items from two folders: neither is "the" source folder.
        assert!(drop_allowed(&p(r"C:\x"), &[p(r"C:\x\a"), p(r"C:\y\b")]));
    }

    #[test]
    fn allows_sibling_with_same_prefix() {
        assert!(drop_allowed(&p(r"C:\abc"), &[p(r"C:\ab")]));
        assert!(drop_allowed(&p(r"C:\ab"), &[p(r"C:\abc\file")]));
    }

    #[test]
    fn refuses_nothing_to_drop() {
        assert!(!drop_allowed(&p(r"C:\x"), &[]));
    }
}
