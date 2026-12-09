//! Rules of drag and drop into the panels: which effect a drag shows and which drops are
//! refused. The COM side lives in `sc_shell::dnd`, the wiring in `window/drag.rs`.

use sc_core::copy::names::is_inside;
use sc_core::path::WPath;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_RBUTTON, MK_SHIFT};

/// The Alt key in the key state OLE passes to a drop target (`grfKeyState`). Window
/// messages have no such flag, so the Windows headers keep it with OLE, outside the
/// `MK_*` constants of the bindings.
pub const MK_ALT: u32 = 0x20;

/// What the modifier keys of a drag ask for, by the rules every Windows drop target
/// follows: Ctrl copies, Shift moves, Ctrl+Shift or Alt asks for a link (shortcut).
/// No key leaves the choice to the target: here a copy, as in Total Commander.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyIntent {
    Copy,
    Move,
    Link,
}

pub fn key_intent(keys: u32) -> KeyIntent {
    let ctrl = keys & MK_CONTROL.0 != 0;
    let shift = keys & MK_SHIFT.0 != 0;
    if keys & MK_ALT != 0 || (ctrl && shift) {
        KeyIntent::Link
    } else if shift {
        KeyIntent::Move
    } else {
        KeyIntent::Copy
    }
}

/// The right button drives the drag: the drop asks Copy / Move first.
pub fn right_button(keys: u32) -> bool {
    keys & MK_RBUTTON.0 != 0
}

/// Effect to show for a drag with `keys` held: the copy or move the keys ask for if the
/// source allows it, else the other of the two, else none. A link is refused rather than
/// turned into a copy: we create no links, and a copy the user did not ask for is worse
/// than the "no drop" cursor that tells them so.
pub fn drop_effect(keys: u32, allowed: DROPEFFECT) -> DROPEFFECT {
    let (want, other) = match key_intent(keys) {
        KeyIntent::Link => return DROPEFFECT_NONE,
        KeyIntent::Move => (DROPEFFECT_MOVE, DROPEFFECT_COPY),
        KeyIntent::Copy => (DROPEFFECT_COPY, DROPEFFECT_MOVE),
    };
    if allowed.0 & want.0 != 0 {
        want
    } else if allowed.0 & other.0 != 0 {
        other
    } else {
        DROPEFFECT_NONE
    }
}

/// True while no drop may be taken: a modal dialog of ours is open (it disables the main
/// window, so `main_enabled` is false), or an earlier drop is still waiting for its dialog.
pub fn drop_blocked(main_enabled: bool, drop_pending: bool) -> bool {
    !main_enabled || drop_pending
}

/// The folder dropped items count as coming from (the source folder of the F5/F6 dialog):
/// the deepest folder that holds all of `sources`, whatever their order. For items of one
/// folder that is the folder. None when there are none or they share no folder (two drives).
pub fn drop_base(sources: &[WPath]) -> Option<WPath> {
    // Strictly inside: a dragged folder is not its own base.
    let holds = |folder: &WPath, s: &WPath| is_inside(s, folder) && !is_inside(folder, s);
    let (mut base, _) = sources.first()?.parent()?;
    while !sources.iter().all(|s| holds(&base, s)) {
        base = base.parent()?.0;
    }
    Some(base)
}

/// False for a drop that cannot do anything: into one of the dragged folders or below
/// it, or into the folder the items come from (`drop_base`: for items of several folders
/// the deepest one holding them all, which the F5/F6 dialog would refuse as the source
/// folder), or of items that share no folder at all.
pub fn drop_allowed(target: &WPath, sources: &[WPath]) -> bool {
    if sources.iter().any(|s| is_inside(target, s)) {
        return false;
    }
    drop_base(sources).is_some_and(|base| !(is_inside(target, &base) && is_inside(&base, target)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::DROPEFFECT_LINK;

    fn p(s: &str) -> WPath {
        WPath::parse(s).unwrap()
    }

    const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);

    #[test]
    fn keys_follow_the_windows_rules() {
        assert_eq!(key_intent(0), KeyIntent::Copy);
        assert_eq!(key_intent(MK_CONTROL.0), KeyIntent::Copy);
        assert_eq!(key_intent(MK_SHIFT.0), KeyIntent::Move);
        assert_eq!(key_intent(MK_CONTROL.0 | MK_SHIFT.0), KeyIntent::Link);
        assert_eq!(key_intent(MK_ALT), KeyIntent::Link);
        assert_eq!(key_intent(MK_ALT | MK_SHIFT.0), KeyIntent::Link);
        assert_eq!(key_intent(MK_ALT | MK_CONTROL.0), KeyIntent::Link);
        // The mouse buttons change nothing.
        assert_eq!(key_intent(MK_RBUTTON.0 | MK_SHIFT.0), KeyIntent::Move);
        assert!(right_button(MK_RBUTTON.0 | MK_SHIFT.0));
        assert!(!right_button(MK_SHIFT.0));
    }

    #[test]
    fn effect_falls_back_to_allowed() {
        assert_eq!(drop_effect(0, ALL), DROPEFFECT_COPY);
        assert_eq!(drop_effect(MK_CONTROL.0, ALL), DROPEFFECT_COPY);
        assert_eq!(drop_effect(MK_SHIFT.0, ALL), DROPEFFECT_MOVE);
        assert_eq!(drop_effect(0, DROPEFFECT_MOVE), DROPEFFECT_MOVE);
        assert_eq!(drop_effect(MK_SHIFT.0, DROPEFFECT_COPY), DROPEFFECT_COPY);
        assert_eq!(drop_effect(MK_SHIFT.0, DROPEFFECT_LINK), DROPEFFECT_NONE);
    }

    #[test]
    fn a_link_is_refused_not_copied() {
        assert_eq!(drop_effect(MK_CONTROL.0 | MK_SHIFT.0, ALL), DROPEFFECT_NONE);
        assert_eq!(drop_effect(MK_ALT, ALL), DROPEFFECT_NONE);
        assert_eq!(drop_effect(MK_ALT, DROPEFFECT_COPY), DROPEFFECT_NONE);
    }

    #[test]
    fn no_drop_under_a_modal_dialog_or_a_waiting_drop() {
        assert!(!drop_blocked(true, false));
        assert!(drop_blocked(false, false));
        assert!(drop_blocked(true, true));
        assert!(drop_blocked(false, true));
    }

    #[test]
    fn base_of_one_folder_is_that_folder() {
        assert_eq!(
            drop_base(&[p(r"C:\data\a.txt"), p(r"C:\data\photos")]),
            Some(p(r"C:\data"))
        );
        assert_eq!(drop_base(&[p(r"C:\a.txt")]), Some(p(r"C:\")));
        assert_eq!(
            drop_base(&[p(r"\\srv\share\x"), p(r"\\srv\share\y")]),
            Some(p(r"\\srv\share"))
        );
    }

    #[test]
    fn base_of_several_folders_does_not_depend_on_order() {
        let a = p(r"C:\root\a\x.txt");
        let b = p(r"C:\root\b\deep\y.txt");
        let c = p(r"C:\root\z.txt");
        let want = Some(p(r"C:\root"));
        assert_eq!(drop_base(&[a.clone(), b.clone()]), want);
        assert_eq!(drop_base(&[b.clone(), a.clone()]), want);
        assert_eq!(drop_base(&[b.clone(), c.clone(), a.clone()]), want);
        assert_eq!(drop_base(&[c, b, a]), want);
        // One item inside another dragged folder.
        let outer = p(r"C:\root\a");
        let inner = p(r"C:\root\a\x.txt");
        assert_eq!(drop_base(&[outer.clone(), inner.clone()]), want);
        assert_eq!(drop_base(&[inner, outer]), want);
        // Case differs, the folder is the same.
        assert_eq!(
            drop_base(&[p(r"C:\Data\a"), p(r"c:\DATA\b")])
                .map(|b| b.to_string_lossy().to_uppercase()),
            Some(r"C:\DATA".to_string())
        );
        // A name that only starts like a folder is not in it.
        assert_eq!(drop_base(&[p(r"C:\ab\x"), p(r"C:\abc\y")]), Some(p(r"C:\")));
    }

    #[test]
    fn base_of_nothing_shared() {
        assert_eq!(drop_base(&[]), None);
        assert_eq!(drop_base(&[p(r"C:\a\x"), p(r"D:\a\y")]), None);
        assert_eq!(drop_base(&[p(r"\\srv\one\x"), p(r"\\srv\two\y")]), None);
        assert_eq!(drop_base(&[p(r"C:\")]), None);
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
        // Items from two folders: neither is "the" source folder; the engine handles the
        // one already in the target like any item that is there.
        assert!(drop_allowed(&p(r"C:\x"), &[p(r"C:\x\a"), p(r"C:\y\b")]));
        assert!(drop_allowed(&p(r"C:\x"), &[p(r"C:\y\b"), p(r"C:\x\a")]));
    }

    #[test]
    fn several_folders_refuse_their_base_in_any_order() {
        // The F5/F6 dialog takes the base for the source folder and would refuse it.
        let a = p(r"C:\root\a\x");
        let b = p(r"C:\root\b\y");
        assert!(!drop_allowed(&p(r"C:\root"), &[a.clone(), b.clone()]));
        assert!(!drop_allowed(&p(r"C:\root"), &[b.clone(), a.clone()]));
        assert!(drop_allowed(&p(r"D:\"), &[a, b]));
    }

    #[test]
    fn refuses_items_of_two_drives() {
        assert!(!drop_allowed(&p(r"E:\x"), &[p(r"C:\a\x"), p(r"D:\a\y")]));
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
