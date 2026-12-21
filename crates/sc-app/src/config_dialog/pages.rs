//! The pages of the configuration window. A page is a child dialog of the frame; the frame
//! knows it only through its `Page` entry. A new page is a new entry here (and, for a new
//! section, one in `SECTIONS`).

use super::{Section, Values, editor_from};
use crate::copy_dialog::text_of;
use crate::dialog::{
    BUTTON, COMBO, EDIT, SS_NOTIFY, STATIC, TemplateItem, item_hwnd, set_item_text,
};
use sc_core::settings::ThemeMode;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, CheckDlgButton, IsDlgButtonChecked,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// The size of every page, in dialog units.
pub(super) const PAGE_SIZE: (i16, i16) = (270, 154);

/// What kind of dark theme a control takes.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    /// Buttons, check boxes, lists.
    Button,
    /// Edit fields and combo boxes.
    Field,
}

impl Kind {
    pub(super) fn dark_theme(self) -> PCWSTR {
        match self {
            Kind::Button => w!("DarkMode_Explorer"),
            Kind::Field => w!("DarkMode_CFD"),
        }
    }
}

/// One page: all the frame knows about it.
pub(super) struct Page {
    /// The section whose page this is.
    pub section: Section,
    /// The controls, in the page's own dialog units.
    pub items: fn() -> Vec<TemplateItem>,
    /// The texts of the labels and the entries of the lists: once.
    pub init: fn(HWND),
    /// The values into the controls: as often as asked.
    pub load: fn(HWND, &Values),
    /// What the controls say now into the values.
    pub store: fn(HWND, &mut Values),
    /// Check boxes with their clickable labels: (box id, label id).
    pub checks: &'static [(i32, i32)],
    /// The controls that take a dark theme.
    pub themed: &'static [(i32, Kind)],
}

pub(super) const PAGES: [Page; 5] = [
    Page {
        section: Section::Layout,
        items: layout_items,
        init: |p| set_item_text(p, ID_L_BAR, "Show button bar"),
        load: |p, v| set_check(p, ID_BAR, v.show_button_bar),
        store: |p, v| v.show_button_bar = checked(p, ID_BAR),
        checks: &[(ID_BAR, ID_L_BAR)],
        themed: &[(ID_BAR, Kind::Button)],
    },
    Page {
        section: Section::Display,
        items: display_items,
        init: display_init,
        load: display_load,
        store: display_store,
        checks: &[
            (ID_HIDDEN, ID_HIDDEN + LABEL),
            (ID_SYSTEM, ID_SYSTEM + LABEL),
            (ID_SPECIAL, ID_SPECIAL + LABEL),
            (ID_EXT_AFTER, ID_EXT_AFTER + LABEL),
        ],
        themed: &[
            (ID_HIDDEN, Kind::Button),
            (ID_SYSTEM, Kind::Button),
            (ID_SPECIAL, Kind::Button),
            (ID_EXT_AFTER, Kind::Button),
        ],
    },
    Page {
        section: Section::Color,
        items: color_items,
        init: color_init,
        load: color_load,
        store: color_store,
        checks: &[(ID_UNDOC, ID_L_UNDOC)],
        themed: &[(ID_THEME, Kind::Field), (ID_UNDOC, Kind::Button)],
    },
    Page {
        section: Section::EditView,
        items: edit_view_items,
        init: |p| {
            set_item_text(p, ID_L_EDITOR, "F4 editor:");
            set_item_text(p, ID_N_EDITOR, "The editor gets the file path in quotes.");
        },
        load: |p, v| set_item_text(p, ID_EDITOR, &v.editor),
        store: |p, v| v.editor = editor_from(&text_of(item_hwnd(p, ID_EDITOR))),
        checks: &[],
        themed: &[(ID_EDITOR, Kind::Field)],
    },
    Page {
        section: Section::Updates,
        items: updates_items,
        init: |p| set_item_text(p, ID_L_UPDATES, "Check for updates at startup"),
        load: |p, v| set_check(p, ID_UPDATES, v.check_updates),
        store: |p, v| v.check_updates = checked(p, ID_UPDATES),
        checks: &[(ID_UPDATES, ID_L_UPDATES)],
        themed: &[(ID_UPDATES, Kind::Button)],
    },
];

// Layout
const ID_BAR: i32 = 710;
const ID_L_BAR: i32 = 711;
// Display: a label's id is its box's + LABEL.
const ID_HIDDEN: i32 = 720;
const ID_SYSTEM: i32 = 721;
const ID_SPECIAL: i32 = 722;
const ID_EXT_AFTER: i32 = 723;
const LABEL: i32 = 5;
// Color
const ID_THEME: i32 = 730;
const ID_UNDOC: i32 = 731;
const ID_L_THEME: i32 = 735;
const ID_L_UNDOC: i32 = 736;
const ID_N_UNDOC: i32 = 737;
// Edit/View
const ID_EDITOR: i32 = 740;
const ID_L_EDITOR: i32 = 745;
const ID_N_EDITOR: i32 = 746;
// Updates
const ID_UPDATES: i32 = 750;
const ID_L_UPDATES: i32 = 755;

/// The theme modes in the order of the combo box.
const MODES: [(ThemeMode, &str); 3] = [
    (ThemeMode::System, "Same as Windows"),
    (ThemeMode::Light, "Light"),
    (ThemeMode::Dark, "Dark"),
];

/// The first row of a page and the distance to the next, in dialog units.
const TOP: i16 = 7;
const ROW: i16 = 14;

/// A check box and its label on the row at `y`. The label is a control of its own: the text
/// of a themed check box cannot be given our colour.
fn check_row(y: i16, id: i32, label: i32) -> [TemplateItem; 2] {
    [
        (
            BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
            [7, y, 10, 10],
            id,
            BUTTON,
        ),
        (SS_NOTIFY, [19, y + 1, 244, 10], label, STATIC),
    ]
}

/// The label of a field on the row at `y`; the field itself starts at x 50.
fn field_label(y: i16, id: i32) -> TemplateItem {
    (0, [7, y + 2, 40, 10], id, STATIC)
}

/// A note of up to two lines at `y`.
fn note(y: i16, id: i32) -> TemplateItem {
    (0, [7, y, 256, 18], id, STATIC)
}

fn layout_items() -> Vec<TemplateItem> {
    check_row(TOP, ID_BAR, ID_L_BAR).to_vec()
}

fn display_items() -> Vec<TemplateItem> {
    [ID_HIDDEN, ID_SYSTEM, ID_SPECIAL, ID_EXT_AFTER]
        .into_iter()
        .zip(0i16..)
        .flat_map(|(id, row)| check_row(TOP + ROW * row, id, id + LABEL))
        .collect()
}

fn display_init(p: HWND) {
    for (id, text) in [
        (ID_HIDDEN, "Show hidden files"),
        (ID_SYSTEM, "Show system files"),
        (
            ID_SPECIAL,
            "Show icons for special folders: normal file system",
        ),
        (
            ID_EXT_AFTER,
            "Show file extensions directly after the file name",
        ),
    ] {
        set_item_text(p, id + LABEL, text);
    }
}

fn display_load(p: HWND, v: &Values) {
    set_check(p, ID_HIDDEN, v.show_hidden);
    set_check(p, ID_SYSTEM, v.show_system);
    set_check(p, ID_SPECIAL, v.special_folder_icons);
    set_check(p, ID_EXT_AFTER, v.ext_after_name);
}

fn display_store(p: HWND, v: &mut Values) {
    v.show_hidden = checked(p, ID_HIDDEN);
    v.show_system = checked(p, ID_SYSTEM);
    v.special_folder_icons = checked(p, ID_SPECIAL);
    v.ext_after_name = checked(p, ID_EXT_AFTER);
}

fn color_items() -> Vec<TemplateItem> {
    let mut items = vec![
        field_label(TOP, ID_L_THEME),
        (
            CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0 | WS_VSCROLL.0,
            [50, TOP, 100, 60],
            ID_THEME,
            COMBO,
        ),
    ];
    items.extend(check_row(TOP + 19, ID_UNDOC, ID_L_UNDOC));
    items.push(note(TOP + 37, ID_N_UNDOC));
    items
}

fn color_init(p: HWND) {
    set_item_text(p, ID_L_THEME, "Theme:");
    set_item_text(
        p,
        ID_L_UNDOC,
        "Dark menus and scroll bars (undocumented API)",
    );
    set_item_text(
        p,
        ID_N_UNDOC,
        "The dark menus option takes effect after a restart.",
    );
    let combo = item_hwnd(p, ID_THEME);
    for (_, name) in MODES {
        let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        send(combo, CB_ADDSTRING, 0, w.as_ptr() as isize);
    }
}

fn color_load(p: HWND, v: &Values) {
    let at = MODES.iter().position(|m| m.0 == v.theme_mode).unwrap_or(0);
    send(item_hwnd(p, ID_THEME), CB_SETCURSEL, at, 0);
    set_check(p, ID_UNDOC, v.undocumented_dark_mode);
}

fn color_store(p: HWND, v: &mut Values) {
    let at = send(item_hwnd(p, ID_THEME), CB_GETCURSEL, 0, 0);
    // Nothing chosen (CB_ERR): the mode stays.
    if let Some(mode) = usize::try_from(at).ok().and_then(|at| MODES.get(at)) {
        v.theme_mode = mode.0;
    }
    v.undocumented_dark_mode = checked(p, ID_UNDOC);
}

fn edit_view_items() -> Vec<TemplateItem> {
    vec![
        field_label(TOP, ID_L_EDITOR),
        (
            ES_AUTOHSCROLL as u32 | WS_BORDER.0 | WS_TABSTOP.0,
            [50, TOP, 213, 12],
            ID_EDITOR,
            EDIT,
        ),
        note(TOP + 19, ID_N_EDITOR),
    ]
}

fn updates_items() -> Vec<TemplateItem> {
    check_row(TOP, ID_UPDATES, ID_L_UPDATES).to_vec()
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: plain values, or pointers to locals that outlive the call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))).0 }
}

fn set_check(page: HWND, id: i32, on: bool) {
    // SAFETY: valid dialog HWND; a control that is not there is not checked.
    unsafe {
        let _ = CheckDlgButton(page, id, if on { BST_CHECKED } else { BST_UNCHECKED });
    }
}

pub(super) fn checked(page: HWND, id: i32) -> bool {
    // SAFETY: valid dialog HWND.
    unsafe { IsDlgButtonChecked(page, id) == BST_CHECKED.0 }
}

/// Turns the check box `id` of the page over, as a click on its label does.
pub(super) fn toggle(page: HWND, id: i32) {
    set_check(page, id, !checked(page, id));
}
