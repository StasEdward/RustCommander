//! The update banner: a full-width row above the command line while there is something to
//! say about an update. What it says and where its buttons are is decided here without a
//! window; the main window paints it and routes clicks.

use super::State;
use crate::theme::Theme;
use crate::util::scale;
use sc_core::update::{Release, Version};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW,
    FillRect, HDC, SetTextColor,
};

/// Height of the banner row, in 96-DPI pixels.
pub const BANNER_HEIGHT: i32 = 28;
/// Space at the row's ends and between buttons, in 96-DPI pixels.
pub const PAD: i32 = 6;

/// A button of the banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    WhatsNew,
    Update,
    Dismiss,
    Cancel,
    RestartNow,
    OpenPage,
    /// Try the failed update again.
    Retry,
}

impl Part {
    pub fn label(self) -> &'static str {
        match self {
            Part::WhatsNew => "What's new",
            Part::Update => "Update",
            Part::Dismiss => "×",
            Part::Cancel => "Cancel",
            Part::RestartNow => "Restart now",
            Part::OpenPage => "Open release page",
            Part::Retry => "Retry",
        }
    }

    /// Width in 96-DPI pixels.
    fn width(self) -> i32 {
        match self {
            Part::WhatsNew => 96,
            Part::Update => 72,
            Part::Dismiss => 28,
            Part::Cancel => 72,
            Part::RestartNow => 96,
            Part::OpenPage => 128,
            Part::Retry => 64,
        }
    }
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// The banner's text and buttons for `state`; None: no banner.
pub fn content(state: &State, current: Version) -> Option<(String, &'static [Part])> {
    Some(match state {
        State::Idle => return None,
        State::Available(r) => (
            format!(
                "Rust Commander {} is available (you have {})",
                r.version.tag(),
                current.tag()
            ),
            &[Part::WhatsNew, Part::Update, Part::Dismiss],
        ),
        // Cancel is checked between chunks: until the worker has stopped, no new download
        // is offered (it would share its files).
        State::Downloading {
            release, cancel, ..
        } if cancel.is_cancelled() => (
            format!("Cancelling the download of {}…", release.version.tag()),
            &[],
        ),
        State::Downloading {
            release,
            done,
            total,
            ..
        } => {
            let amount = match total {
                Some(t) if *t > 0 => format!("{}%", (done * 100 / t).min(100)),
                _ => size_text(*done),
            };
            (
                format!("Downloading {}… {amount}", release.version.tag()),
                &[Part::Cancel],
            )
        }
        State::Ready { release, .. } => (
            format!(
                "Rust Commander {} is ready — installed when you exit",
                release.version.tag()
            ),
            &[Part::RestartNow],
        ),
        State::Failed { release, error } => (
            format!("Update to {} failed: {error}", release.version.tag()),
            &[Part::Retry, Part::OpenPage, Part::Dismiss],
        ),
    })
}

/// What × does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dismiss {
    /// No banner for this release (nor older ones) any more: recorded in the settings.
    Hide(Version),
    /// A failure is cleared: the release is offered again (× does not give it up for good).
    BackToOffer(Release),
    Nothing,
}

/// What × does in `state`.
pub fn dismiss_effect(state: &State) -> Dismiss {
    match state {
        State::Available(r) => Dismiss::Hide(r.version),
        State::Failed { release, .. } => Dismiss::BackToOffer(release.clone()),
        _ => Dismiss::Nothing,
    }
}

/// The buttons' rectangles in `row`, right-aligned, in the order given.
pub fn part_rects(row: RECT, parts: &[Part], dpi: u32) -> Vec<(Part, RECT)> {
    let pad = scale(PAD, dpi);
    let mut right = row.right - pad;
    let mut out: Vec<(Part, RECT)> = parts
        .iter()
        .rev()
        .map(|&p| {
            let w = scale(p.width(), dpi);
            let r = RECT {
                left: right - w,
                top: row.top + 3,
                right,
                bottom: row.bottom - 3,
            };
            right -= w + pad;
            (p, r)
        })
        .collect();
    out.reverse();
    out
}

/// The button at `pt`, if any.
pub fn hit(row: RECT, parts: &[Part], pt: POINT, dpi: u32) -> Option<Part> {
    part_rects(row, parts, dpi)
        .into_iter()
        .find(|(_, r)| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom)
        .map(|(p, _)| p)
}

fn draw(hdc: HDC, text: &str, rc: &mut RECT, format: u32) {
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    if buf.is_empty() {
        return;
    }
    // SAFETY: valid paint DC; buf and rc live for the call.
    unsafe {
        DrawTextW(
            hdc,
            &mut buf,
            rc,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(format),
        );
    }
}

/// Paints the banner into `row` (the DC's font is the window's).
pub fn paint(
    hdc: HDC,
    row: RECT,
    theme: &Theme,
    state: &State,
    current: Version,
    hot: Option<Part>,
) {
    let Some((text, parts)) = content(state, current) else {
        return;
    };
    let pal = &theme.palette;
    let b = &theme.brushes;
    let rects = part_rects(row, parts, theme.dpi);
    // SAFETY: valid paint DC; the brushes belong to the theme.
    unsafe {
        FillRect(hdc, &row, b.active_bg);
        SetTextColor(hdc, pal.active_text);
    }
    let pad = scale(PAD, theme.dpi);
    let text_right = rects.first().map_or(row.right, |(_, r)| r.left) - pad;
    let mut rc = RECT {
        left: row.left + pad * 2,
        right: text_right,
        ..row
    };
    let line = format!("⬆  {text}");
    draw(
        hdc,
        &line,
        &mut rc,
        (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS).0,
    );
    for (p, r) in rects {
        let mut cell = r;
        // SAFETY: valid paint DC; the brushes belong to the theme.
        unsafe {
            if hot == Some(p) {
                FillRect(hdc, &cell, b.status_bg);
                SetTextColor(hdc, pal.text);
            } else {
                SetTextColor(hdc, pal.active_text);
            }
        }
        draw(
            hdc,
            p.label(),
            &mut cell,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::State;
    use sc_core::update::{Release, Version};

    fn release(v: &str) -> Release {
        Release {
            version: Version::parse(v).unwrap(),
            notes: String::new(),
            html_url: String::new(),
            zip_name: String::new(),
            zip_url: String::new(),
            zip_size: 0,
            sha_url: String::new(),
        }
    }

    fn cur() -> Version {
        Version::parse("0.1.20").unwrap()
    }

    #[test]
    fn banner_texts() {
        assert_eq!(content(&State::Idle, cur()), None);
        let (text, parts) = content(&State::Available(release("0.1.23")), cur()).unwrap();
        assert_eq!(
            text,
            "Rust Commander v0.1.23 is available (you have v0.1.20)"
        );
        assert_eq!(parts, [Part::WhatsNew, Part::Update, Part::Dismiss]);
        let downloading = State::Downloading {
            release: release("0.1.23"),
            done: 45,
            total: Some(100),
            cancel: Default::default(),
        };
        let (text, parts) = content(&downloading, cur()).unwrap();
        assert_eq!(text, "Downloading v0.1.23… 45%");
        assert_eq!(parts, [Part::Cancel]);
        let unknown = State::Downloading {
            release: release("0.1.23"),
            done: 3 << 20,
            total: None,
            cancel: Default::default(),
        };
        assert_eq!(
            content(&unknown, cur()).unwrap().0,
            "Downloading v0.1.23… 3.0 MB"
        );
        let ready = State::Ready {
            release: release("0.1.23"),
            new_exe: "x.exe".into(),
        };
        let (text, parts) = content(&ready, cur()).unwrap();
        assert_eq!(
            text,
            "Rust Commander v0.1.23 is ready — installed when you exit"
        );
        assert_eq!(parts, [Part::RestartNow]);
        let failed = State::Failed {
            release: release("0.1.23"),
            error: "The folder cannot be written.".into(),
        };
        let (text, parts) = content(&failed, cur()).unwrap();
        assert_eq!(
            text,
            "Update to v0.1.23 failed: The folder cannot be written."
        );
        assert_eq!(parts, [Part::Retry, Part::OpenPage, Part::Dismiss]);
    }

    #[test]
    fn a_cancelled_download_says_so_until_its_worker_ends() {
        let cancel = crate::update::http::Cancel::default();
        cancel.cancel();
        let state = State::Downloading {
            release: release("0.1.23"),
            done: 45,
            total: Some(100),
            cancel,
        };
        let (text, parts) = content(&state, cur()).unwrap();
        assert_eq!(text, "Cancelling the download of v0.1.23…");
        assert!(
            parts.is_empty(),
            "no Update until the old download has stopped"
        );
    }

    #[test]
    fn buttons_sit_at_the_right_and_are_hit() {
        let row = RECT {
            left: 0,
            top: 100,
            right: 1000,
            bottom: 128,
        };
        let parts = [Part::WhatsNew, Part::Update, Part::Dismiss];
        let rects = part_rects(row, &parts, 96);
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[2].1.right, 1000 - PAD);
        assert!(rects[0].1.right <= rects[1].1.left && rects[1].1.right <= rects[2].1.left);
        assert!(
            rects
                .iter()
                .all(|(_, r)| r.top >= row.top && r.bottom <= row.bottom)
        );
        let mid = |r: RECT| POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        assert_eq!(hit(row, &parts, mid(rects[1].1), 96), Some(Part::Update));
        assert_eq!(hit(row, &parts, POINT { x: 5, y: 110 }, 96), None);
        // Twice the DPI, twice the width.
        let wide = part_rects(row, &parts, 192);
        let w = |r: RECT| r.right - r.left;
        assert_eq!(w(wide[1].1), 2 * w(rects[1].1));
        // The gaps grow with the DPI too.
        assert_eq!(wide[2].1.right, 1000 - 2 * PAD);
    }

    #[test]
    fn closing_a_failure_keeps_the_offer() {
        let failed = State::Failed {
            release: release("0.1.23"),
            error: "offline".into(),
        };
        assert_eq!(
            dismiss_effect(&failed),
            Dismiss::BackToOffer(release("0.1.23"))
        );
        assert_eq!(
            dismiss_effect(&State::Available(release("0.1.23"))),
            Dismiss::Hide(Version::parse("0.1.23").unwrap())
        );
        assert_eq!(dismiss_effect(&State::Idle), Dismiss::Nothing);
    }
}
