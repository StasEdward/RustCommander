//! Pictures in the viewer, decoded by Windows (WIC): no decoder of our own in the exe, and
//! whatever codecs the system has (HEIC, WebP, RAW) work here too.
//!
//! A picture is decoded once, on the thread that reads the file, into 32-bit pixels
//! (premultiplied BGRA). The window shows it whole, made smaller to fit but never larger, or
//! at its actual size (F, a double click), moved with the mouse, the wheel and the arrows.
//! Only files named as pictures are given to the decoders; one they refuse opens as any
//! other file, with the reason in the status line.

use super::*;
use sc_shell::ComApartment;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{GUID, Interface};

/// Pixels kept of a picture (256 MB of them): a larger one is made smaller as it is decoded.
const MAX_PIXELS: u64 = 64 << 20;
/// Pixels of the largest picture decoded at all: a small file can claim to be a huge one.
const MAX_SOURCE_PIXELS: u64 = 1 << 30;
/// Bytes of the largest picture file decoded.
const MAX_FILE: usize = 1 << 30;
/// Side of a square of the checkerboard behind transparent pictures, and its two grays.
const SQUARE: usize = 8;
const CHECKER: [u8; 2] = [0xFF, 0xD8];
/// Picture pixels one arrow key or wheel line moves by, at 96 DPI.
const STEP: i32 = 40;

const EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "tif", "tiff", "ico", "webp", "heic",
    "heif", "avif", "jxl", "jxr", "wdp", "dds", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2",
    "raf", "pef", "srw",
];

/// Whether the file at `path` is named as a picture.
fn named_as_picture(path: &WPath) -> bool {
    let name = path.to_string();
    name.rsplit(['\\', '/'])
        .next()
        .and_then(|leaf| leaf.rsplit_once('.'))
        .is_some_and(|(_, ext)| EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// Pixels, premultiplied BGRA, rows from the top without gaps.
#[derive(Clone, PartialEq, Debug)]
struct Pixels {
    w: usize,
    h: usize,
    bits: Vec<u8>,
}

/// A decoded picture.
pub(super) struct Picture {
    pixels: Pixels,
    /// No pixel lets the background through.
    opaque: bool,
    /// Its size in the file, upright; `pixels` holds fewer of a very large one.
    size: (u32, u32),
    format: &'static str,
    /// Pictures in the file (an animation's frames, a TIFF's pages); the first is shown, of
    /// an icon the largest.
    frames: u32,
}

/// The picture in the file `path` as read. None: it is not named as one, or is empty.
pub(super) fn decode(path: &WPath, loaded: &Loaded) -> Option<Result<Picture, String>> {
    let (data, file_size, _) = loaded;
    let bytes = data.bytes();
    if !named_as_picture(path) || bytes.is_empty() {
        return None;
    }
    if (bytes.len() as u64) < *file_size || bytes.len() > MAX_FILE {
        return Some(Err("the file is too large".to_string()));
    }
    Some(decode_bytes(bytes))
}

fn decode_bytes(bytes: &[u8]) -> Result<Picture, String> {
    const NO_DECODER: [u32; 2] = [0x8898_2F50, 0x8898_2F07]; // component not found, unknown format
    let say = |e: windows::core::Error| {
        if NO_DECODER.contains(&(e.code().0 as u32)) {
            "Windows has no decoder for it".to_string()
        } else {
            let text = e.message().trim_end().to_string();
            if text.is_empty() {
                format!("error {:08X}", e.code().0)
            } else {
                text
            }
        }
    };
    let _com = ComApartment::init_sta().map_err(say)?;
    decode_in_apartment(bytes).map_err(say)?
}

/// `decode_bytes` once COM is there. All COM objects made here are gone when it returns, so
/// none outlives the apartment or `bytes`.
fn decode_in_apartment(bytes: &[u8]) -> windows::core::Result<Result<Picture, String>> {
    // SAFETY: (whole function) plain COM calls on live objects with valid out pointers. The
    // stream reads `bytes`, which outlives it; the buffer given to CopyPixels has the size
    // that its stride and height ask for.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let container = decoder.GetContainerFormat()?;
        let frames = decoder.GetFrameCount()?;
        let frame = if container == GUID_ContainerFormatIco {
            largest_frame(&decoder, frames)?
        } else {
            decoder.GetFrame(0)?
        };
        let (w, h) = size_of_source(&frame.cast()?)?;
        let count = u64::from(w) * u64::from(h);
        if count == 0 || count > MAX_SOURCE_PIXELS {
            return Ok(Err(format!("{w} x {h} pixels are too many")));
        }

        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut source: IWICBitmapSource = converter.cast()?;
        let (kept_w, kept_h) = kept_size(w, h, MAX_PIXELS);
        if (kept_w, kept_h) != (w, h) {
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, kept_w, kept_h, WICBitmapInterpolationModeFant)?;
            source = scaler.cast()?;
        }
        let turn = turn_of(orientation(&frame, &container));
        if turn != WICBitmapTransformRotate0 {
            // Turning reads the pixels out of order: from memory, not decoded over again.
            let whole = factory.CreateBitmapFromSource(&source, WICBitmapCacheOnLoad)?;
            let turner = factory.CreateBitmapFlipRotator()?;
            turner.Initialize(&whole, turn)?;
            source = turner.cast()?;
        }

        let (pw, ph) = size_of_source(&source)?;
        // A quarter turn, with a flip or without.
        let sideways = turn.0 & WICBitmapTransformRotate90.0 != 0;
        let (pw, ph) = (pw as usize, ph as usize);
        let mut bits = vec![0u8; pw * ph * 4];
        source.CopyPixels(std::ptr::null(), pw as u32 * 4, &mut bits)?;
        Ok(Ok(Picture {
            opaque: bits.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            pixels: Pixels { w: pw, h: ph, bits },
            size: if sideways { (h, w) } else { (w, h) },
            format: format_name(&container),
            frames,
        }))
    }
}

/// # Safety
/// `source` is a live WIC object (as every safe reference to one is).
unsafe fn size_of_source(source: &IWICBitmapSource) -> windows::core::Result<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid out pointers.
    unsafe { source.GetSize(&mut w, &mut h) }?;
    Ok((w, h))
}

/// The icon with the most pixels: the first in the file is often a small one.
///
/// # Safety
/// As `size_of_source`.
unsafe fn largest_frame(
    decoder: &IWICBitmapDecoder,
    count: u32,
) -> windows::core::Result<IWICBitmapFrameDecode> {
    // SAFETY: indexes below the frame count; one that cannot be read is passed over.
    unsafe {
        let mut best = decoder.GetFrame(0)?;
        let area = |f: &IWICBitmapFrameDecode| {
            f.cast()
                .and_then(|s| size_of_source(&s))
                .map_or(0, |(w, h)| u64::from(w) * u64::from(h))
        };
        let mut most = area(&best);
        for i in 1..count.min(256) {
            if let Ok(f) = decoder.GetFrame(i)
                && area(&f) > most
            {
                most = area(&f);
                best = f;
            }
        }
        Ok(best)
    }
}

/// The EXIF orientation (1 to 8) of a JPEG or TIFF, which cameras set instead of turning the
/// picture; 1 (upright) when there is none. Other decoders turn the picture themselves.
fn orientation(frame: &IWICBitmapFrameDecode, container: &GUID) -> u16 {
    let query = if *container == GUID_ContainerFormatJpeg {
        w!("/app1/ifd/{ushort=274}")
    } else if *container == GUID_ContainerFormatTiff {
        w!("/ifd/{ushort=274}")
    } else {
        return 1;
    };
    let mut value = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
    // SAFETY: a live frame, a static NUL-terminated query and a valid out pointer; the
    // PROPVARIANT frees what it holds.
    let read = unsafe {
        frame
            .GetMetadataQueryReader()
            .and_then(|r| r.GetMetadataByName(query, &mut value))
    };
    read.ok()
        .and_then(|()| u16::try_from(&value).ok())
        .unwrap_or(1)
}

/// How to turn a picture of EXIF orientation `o` upright.
fn turn_of(o: u16) -> WICBitmapTransformOptions {
    // WIC flips first, then turns.
    let flipped = |turn: WICBitmapTransformOptions| {
        WICBitmapTransformOptions(WICBitmapTransformFlipHorizontal.0 | turn.0)
    };
    match o {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => flipped(WICBitmapTransformRotate270),
        6 => WICBitmapTransformRotate90,
        7 => flipped(WICBitmapTransformRotate90),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

fn format_name(container: &GUID) -> &'static str {
    let names = [
        (GUID_ContainerFormatPng, "PNG"),
        (GUID_ContainerFormatJpeg, "JPEG"),
        (GUID_ContainerFormatGif, "GIF"),
        (GUID_ContainerFormatBmp, "BMP"),
        (GUID_ContainerFormatTiff, "TIFF"),
        (GUID_ContainerFormatIco, "Icon"),
        (GUID_ContainerFormatWebp, "WebP"),
        (GUID_ContainerFormatHeif, "HEIF"),
        (GUID_ContainerFormatWmp, "JPEG XR"),
        (GUID_ContainerFormatDds, "DDS"),
        (GUID_ContainerFormatRaw, "RAW"),
        (GUID_ContainerFormatAdng, "DNG"),
    ];
    names
        .iter()
        .find(|(id, _)| id == container)
        .map_or("Picture", |(_, name)| name)
}

/// The size kept of a `w` x `h` picture: itself, or that shape with at most `most` pixels.
fn kept_size(w: u32, h: u32, most: u64) -> (u32, u32) {
    let count = u64::from(w) * u64::from(h);
    if count <= most {
        return (w, h);
    }
    let f = (most as f64 / count as f64).sqrt();
    let side = |s: u32| ((f64::from(s) * f) as u32).max(1);
    // One that is all length keeps a side of 1, and less of the other.
    let (kw, kh) = (side(w), side(h));
    let within = |s: u32, other: u32| u64::from(s).min(most / u64::from(other)) as u32;
    let kw = within(kw, kh).max(1);
    (kw, within(kh, kw))
}

/// The size at which a `w` x `h` picture fits into `aw` x `ah`: never larger than it is.
fn fit_size(w: usize, h: usize, aw: i32, ah: i32) -> (usize, usize) {
    let (aw, ah) = (aw.max(1) as f64, ah.max(1) as f64);
    let f = (aw / w as f64).min(ah / h as f64).min(1.0);
    let side = |s: usize| ((s as f64 * f).round() as usize).max(1);
    (side(w), side(h))
}

/// For each of `to` pixels, the first of the `from` pixels it covers and their weights.
fn cover(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let step = from as f64 / to as f64;
    (0..to)
        .map(|i| {
            let (a, b) = (i as f64 * step, ((i + 1) as f64 * step).min(from as f64));
            let first = (a as usize).min(from - 1);
            let last = (b.ceil() as usize).clamp(first + 1, from);
            let weights = (first..last)
                .map(|s| (((s + 1) as f64).min(b) - (s as f64).max(a)).max(0.0) / (b - a))
                .map(|w| w as f32)
                .collect();
            (first, weights)
        })
        .collect()
}

/// `p` made smaller, to `w` x `h`: each pixel the mean of those it covers. On all cores: a
/// large photo is some 200 MB of pixels, and the window waits for it.
fn shrink(p: &Pixels, w: usize, h: usize) -> Pixels {
    let (across, down) = (cover(p.w, w), cover(p.h, h));
    let mut bits = vec![0u8; w * h * 4];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let strip = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (out, rows) in bits.chunks_mut(strip * w * 4).zip(down.chunks(strip)) {
            let across = &across;
            scope.spawn(move || {
                for (out, (top, weights)) in out.chunks_exact_mut(w * 4).zip(rows) {
                    let mut sums = vec![[0f32; 4]; w];
                    for (row, wy) in p.bits[top * p.w * 4..].chunks_exact(p.w * 4).zip(weights) {
                        let row = row.as_chunks::<4>().0;
                        for (sum, (left, weights)) in sums.iter_mut().zip(across) {
                            for (px, wx) in row[*left..].iter().zip(weights) {
                                for c in 0..4 {
                                    sum[c] += f32::from(px[c]) * wx * wy;
                                }
                            }
                        }
                    }
                    for (px, sum) in out.as_chunks_mut::<4>().0.iter_mut().zip(&sums) {
                        for c in 0..4 {
                            px[c] = (sum[c] + 0.5) as u8;
                        }
                    }
                }
            });
        }
    });
    Pixels { w, h, bits }
}

/// The `w` x `h` pixels of `p` from (`x`, `y`) on; all within it.
fn crop(p: &Pixels, x: usize, y: usize, w: usize, h: usize) -> Pixels {
    let mut bits = Vec::with_capacity(w * h * 4);
    for row in p.bits.chunks_exact(p.w * 4).skip(y).take(h) {
        bits.extend_from_slice(&row[x * 4..(x + w) * 4]);
    }
    Pixels { w, h, bits }
}

/// Puts the checkerboard behind `p`, whose top left pixel is at (`x`, `y`) of the picture.
fn put_on_checker(p: &mut Pixels, x: usize, y: usize) {
    for (r, row) in p.bits.chunks_exact_mut(p.w * 4).enumerate() {
        for (c, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let gray = u32::from(CHECKER[((x + c) / SQUARE + (y + r) / SQUARE) % 2]);
            let through = gray * (255 - u32::from(px[3])) / 255;
            for v in &mut px[..3] {
                *v = (u32::from(*v) + through).min(255) as u8;
            }
            px[3] = 255;
        }
    }
}

/// How the window shows its picture.
#[derive(Default)]
pub(super) struct View {
    /// At its actual size, not fitted into the window.
    actual: Cell<bool>,
    /// The picture's pixel in the window's top left corner, at the actual size.
    at: Cell<(i32, i32)>,
    /// The picture is being dragged: the mouse and `at` when that began.
    held: Cell<Option<(POINT, (i32, i32))>>,
    /// The picture fitted into the window, ready to paint.
    fitted: RefCell<Option<Pixels>>,
    /// The window is being resized: what is fitted is stretched until the sizes stop coming.
    pub settling: Cell<bool>,
}

impl View {
    /// Scrolls to `at`, as far as the picture `p` goes beyond an area of `aw` x `ah`.
    fn go(&self, p: &Picture, (aw, ah): (i32, i32), at: (i32, i32)) {
        let most = |side: usize, area: i32| (side as i32 - area).max(0);
        self.at.set((
            at.0.clamp(0, most(p.pixels.w, aw)),
            at.1.clamp(0, most(p.pixels.h, ah)),
        ));
    }

    /// Whether there is more of `p` than an area of `aw` x `ah` shows.
    fn movable(&self, p: &Picture, (aw, ah): (i32, i32)) -> bool {
        self.actual.get() && (p.pixels.w as i32 > aw || p.pixels.h as i32 > ah)
    }

    /// Fitted, or at the actual size with the pixel now at `pt` (of the area) staying there.
    fn toggle(&self, p: &Picture, area: (i32, i32), pt: (i32, i32)) {
        let (w, h) = (p.pixels.w, p.pixels.h);
        let (fw, fh) = fit_size(w, h, area.0, area.1);
        if self.actual.replace(!self.actual.get()) {
            return;
        }
        let place = |pt: i32, area: i32, fitted: usize, side: usize| {
            let on = (pt - (area - fitted as i32) / 2).clamp(0, fitted as i32);
            (f64::from(on) * side as f64 / fitted as f64) as i32 - pt
        };
        let at = (place(pt.0, area.0, fw, w), place(pt.1, area.1, fh, h));
        self.go(p, area, at);
    }
}

/// The part of the window above the status line.
fn area(v: &Viewer, hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    // SAFETY: valid HWND and out pointer.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (rc.right.max(1), (rc.bottom - v.char_h.get() - 4).max(1))
}

/// Paints the picture into the area above the status line of `mem`.
pub(super) fn paint(v: &Viewer, p: &Picture, hwnd: HWND, mem: HDC) {
    let (aw, ah) = area(v, hwnd);
    let view = &v.view;
    if view.actual.get() {
        view.go(p, (aw, ah), view.at.get());
        let (x, y) = view.at.get();
        let (x, y) = (x as usize, y as usize);
        let (w, h) = (p.pixels.w.min(aw as usize), p.pixels.h.min(ah as usize));
        let mut part = crop(&p.pixels, x, y, w, h);
        if !p.opaque {
            put_on_checker(&mut part, x, y);
        }
        put(mem, &part, (aw, ah), (w, h));
        return;
    }
    let size = fit_size(p.pixels.w, p.pixels.h, aw, ah);
    let mut fitted = view.fitted.borrow_mut();
    let ready = fitted
        .as_ref()
        .is_some_and(|f| (f.w, f.h) == size || view.settling.get());
    if !ready {
        let mut new = if size == (p.pixels.w, p.pixels.h) {
            p.pixels.clone()
        } else {
            shrink(&p.pixels, size.0, size.1)
        };
        if !p.opaque {
            put_on_checker(&mut new, 0, 0);
        }
        *fitted = Some(new);
    }
    if let Some(f) = &*fitted {
        put(mem, f, (aw, ah), size);
    }
}

/// Paints `p` at the size `w` x `h` in the middle of an area.
fn put(mem: HDC, p: &Pixels, (aw, ah): (i32, i32), (w, h): (usize, usize)) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: p.w as i32,
            biHeight: -(p.h as i32), // rows from the top
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let (w, h) = (w as i32, h as i32);
    // SAFETY: a valid DC; `bits` holds the rows that `info` describes.
    unsafe {
        SetStretchBltMode(mem, COLORONCOLOR);
        StretchDIBits(
            mem,
            (aw - w) / 2,
            (ah - h) / 2,
            w,
            h,
            0,
            0,
            p.w as i32,
            p.h as i32,
            Some(p.bits.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

/// What the status line says of the picture and of the keys.
pub(super) fn status(v: &Viewer, p: &Picture, hwnd: HWND) -> String {
    let (aw, ah) = area(v, hwnd);
    let (w, h) = (
        group_thousands(p.size.0.into()),
        group_thousands(p.size.1.into()),
    );
    let shown_w = if v.view.actual.get() {
        p.pixels.w
    } else {
        fit_size(p.pixels.w, p.pixels.h, aw, ah).0
    };
    let percent = (shown_w as f64 * 100.0 / f64::from(p.size.0))
        .round()
        .max(1.0);
    let mut s = format!("{} {w} x {h}   {percent}%   ", p.format);
    if p.frames > 1 {
        s.push_str(&format!("1 of {} pictures   ", p.frames));
    }
    s.push_str(if v.view.actual.get() {
        "F: fit"
    } else {
        "F: actual size"
    });
    s.push_str("   H: picture/hex");
    s
}

/// The scroll bar: the picture's height at its actual size; disabled for a fitted one.
pub(super) fn update_scrollbar(v: &Viewer, p: &Picture, hwnd: HWND) {
    let (aw, ah) = area(v, hwnd);
    let total = if v.view.actual.get() {
        v.view.go(p, (aw, ah), v.view.at.get());
        p.pixels.h as i32
    } else {
        ah
    };
    let si = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMin: 0,
        nMax: total - 1,
        nPage: ah as u32,
        nPos: if v.view.actual.get() {
            v.view.at.get().1
        } else {
            0
        },
        nTrackPos: 0,
    };
    // SAFETY: valid HWND and SCROLLINFO.
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
}

fn go_to(v: &Viewer, p: &Picture, hwnd: HWND, at: (i32, i32)) {
    v.view.go(p, area(v, hwnd), at);
    update_scrollbar(v, p, hwnd);
    redraw(hwnd);
}

fn move_by(v: &Viewer, p: &Picture, hwnd: HWND, dx: i32, dy: i32) {
    let (x, y) = v.view.at.get();
    go_to(v, p, hwnd, (x.saturating_add(dx), y.saturating_add(dy)));
}

fn toggle(v: &Viewer, p: &Picture, hwnd: HWND, pt: (i32, i32)) {
    v.view.toggle(p, area(v, hwnd), pt);
    update_scrollbar(v, p, hwnd);
    redraw(hwnd);
}

/// A key while a picture is shown; None: one that means what it does in the other views.
pub(super) fn on_key(v: &Viewer, p: &Picture, hwnd: HWND, vk: VIRTUAL_KEY) -> Option<bool> {
    let (aw, ah) = area(v, hwnd);
    let step = step(hwnd);
    let x = v.view.at.get().0;
    match vk {
        VK_ESCAPE | VK_F3 | VK_TAB => return None,
        _ if vk.0 == u16::from(b'H') => return None,
        _ if vk.0 == u16::from(b'F') => toggle(v, p, hwnd, (aw / 2, ah / 2)),
        VK_LEFT => move_by(v, p, hwnd, -step, 0),
        VK_RIGHT => move_by(v, p, hwnd, step, 0),
        VK_UP => move_by(v, p, hwnd, 0, -step),
        VK_DOWN => move_by(v, p, hwnd, 0, step),
        VK_PRIOR => move_by(v, p, hwnd, 0, -ah),
        VK_NEXT | VK_SPACE => move_by(v, p, hwnd, 0, ah),
        VK_HOME => go_to(v, p, hwnd, (0, 0)),
        VK_END => go_to(v, p, hwnd, (x, i32::MAX)),
        _ => return Some(false),
    }
    Some(true)
}

fn step(hwnd: HWND) -> i32 {
    // SAFETY: valid HWND.
    scale(STEP, unsafe { GetDpiForWindow(hwnd) })
}

/// A message to a window that shows a picture; None: handled as in the other views.
pub(super) fn on_message(
    v: &Viewer,
    p: &Picture,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    // A selection begun in the hex view ends as it does there.
    if v.selecting.get() {
        return None;
    }
    let view = &v.view;
    match msg {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            const SHIFT: usize = 0x4; // MK_SHIFT
            let delta = i32::from((wparam.0 >> 16) as u16 as i16);
            let by = delta * step(hwnd) / 40; // 120 a notch: three steps
            if msg == WM_MOUSEHWHEEL {
                move_by(v, p, hwnd, by, 0);
            } else if wparam.0 & SHIFT != 0 {
                move_by(v, p, hwnd, -by, 0);
            } else {
                move_by(v, p, hwnd, 0, -by);
            }
        }
        WM_VSCROLL => {
            let ((x, y), (_, page)) = (view.at.get(), area(v, hwnd));
            let to = match SCROLLBAR_COMMAND((wparam.0 & 0xFFFF) as i32) {
                SB_LINEDOWN => y + step(hwnd),
                SB_LINEUP => y - step(hwnd),
                SB_PAGEDOWN => y + page,
                SB_PAGEUP => y - page,
                SB_TOP => 0,
                SB_BOTTOM => i32::MAX,
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    let mut si = SCROLLINFO {
                        cbSize: size_of::<SCROLLINFO>() as u32,
                        fMask: SIF_TRACKPOS,
                        ..Default::default()
                    };
                    // SAFETY: valid HWND and SCROLLINFO.
                    unsafe {
                        let _ = GetScrollInfo(hwnd, SB_VERT, &mut si);
                    }
                    si.nTrackPos
                }
                _ => return Some(LRESULT(0)),
            };
            go_to(v, p, hwnd, (x, to));
        }
        WM_LBUTTONDOWN => {
            if view.movable(p, area(v, hwnd)) {
                view.held.set(Some((point(lparam), view.at.get())));
                // SAFETY: valid HWND.
                unsafe {
                    SetCapture(hwnd);
                }
            }
        }
        WM_MOUSEMOVE => {
            if let Some((from, (x, y))) = view.held.get() {
                let now = point(lparam);
                go_to(v, p, hwnd, (x - (now.x - from.x), y - (now.y - from.y)));
            }
        }
        WM_LBUTTONUP => {
            if view.held.take().is_some() {
                // SAFETY: no preconditions.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
        }
        WM_CAPTURECHANGED => view.held.set(None),
        WM_LBUTTONDBLCLK => {
            let pt = point(lparam);
            toggle(v, p, hwnd, (pt.x, pt.y));
        }
        // Its items copy text.
        WM_CONTEXTMENU => {}
        WM_SETCURSOR if lparam.0 & 0xFFFF == HTCLIENT as isize => {
            let id = if view.movable(p, area(v, hwnd)) {
                IDC_SIZEALL
            } else {
                IDC_ARROW
            };
            // SAFETY: a system cursor.
            unsafe {
                if let Ok(c) = LoadCursorW(None, id) {
                    SetCursor(Some(c));
                }
            }
            return Some(LRESULT(1));
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

/// The bytes of a small picture, for the viewer's tests.
#[cfg(test)]
pub(super) fn sample() -> Vec<u8> {
    tests::tiff(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];
    const WHITE: [u8; 4] = [255; 4];

    fn pixels(w: usize, rows: &[[u8; 4]]) -> Pixels {
        Pixels {
            w,
            h: rows.len() / w,
            bits: rows.concat(),
        }
    }

    fn picture(w: usize, h: usize) -> Picture {
        Picture {
            pixels: pixels(w, &vec![RED; w * h]),
            opaque: true,
            size: (w as u32, h as u32),
            format: "PNG",
            frames: 1,
        }
    }

    /// A TIFF of 2 x 1 pixels, red and green, with this EXIF orientation.
    pub fn tiff(orientation: u16) -> Vec<u8> {
        tiff_of(orientation, &[RED, GREEN])
    }

    /// A TIFF of these pixels, two in a row.
    fn tiff_of(orientation: u16, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut rgb: Vec<u8> = pixels.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        let (rows, bytes) = (pixels.len() as u32 / 2, rgb.len() as u32);
        rgb.resize(rgb.len().next_multiple_of(4), 0);
        let tags_at = 8 + rgb.len() as u32;
        // Tag, type (3: 16 bits, 4: 32), count, value.
        let tags: [(u16, u16, u32, u32); 10] = [
            (256, 3, 1, 2),                         // width
            (257, 3, 1, rows),                      // height
            (258, 3, 3, tags_at + 2 + 10 * 12 + 4), // bits per sample: after the tags
            (259, 3, 1, 1),                         // not compressed
            (262, 3, 1, 2),                         // RGB
            (273, 4, 1, 8),                         // where the pixels are
            (274, 3, 1, u32::from(orientation)),
            (277, 3, 1, 3),     // samples per pixel
            (278, 3, 1, rows),  // rows per strip
            (279, 4, 1, bytes), // bytes of the strip
        ];
        let mut f = b"II*\0".to_vec();
        f.extend(tags_at.to_le_bytes());
        f.extend(rgb);
        f.extend((tags.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in tags {
            f.extend(tag.to_le_bytes());
            f.extend(kind.to_le_bytes());
            f.extend(count.to_le_bytes());
            f.extend(value.to_le_bytes());
        }
        f.extend([0; 4]);
        f.extend([8, 0, 8, 0, 8, 0]);
        f
    }

    #[test]
    fn pictures_are_known_by_their_names() {
        let named = |s: &str| named_as_picture(&WPath::parse(s).unwrap());
        for name in [
            r"C:\a\b.png",
            r"C:\X.JPG",
            r"\\srv\share\c.heic",
            r"C:\a.b\d.CR2",
        ] {
            assert!(named(name), "{name}");
        }
        for name in [r"C:\a\b.txt", r"C:\png", r"C:\a.png\b", r"C:\a\b.png.exe"] {
            assert!(!named(name), "{name}");
        }
    }

    #[test]
    fn windows_decodes_a_picture() {
        let p = decode_bytes(&tiff(1)).unwrap();
        assert_eq!(p.pixels, pixels(2, &[RED, GREEN]));
        assert_eq!(
            (p.size, p.format, p.frames, p.opaque),
            ((2, 1), "TIFF", 1, true)
        );
    }

    #[test]
    fn a_picture_is_turned_upright() {
        let (r, g, b, w) = (RED, GREEN, BLUE, WHITE);
        for (orientation, upright) in [
            (1, [r, g, b, w]),
            (2, [g, r, w, b]), // mirrored
            (3, [w, b, g, r]), // upside down
            (4, [b, w, r, g]), // mirrored top to bottom
            (5, [r, b, g, w]), // rows and columns swapped
            (6, [b, r, w, g]), // to be turned right
            (7, [w, g, b, r]), // swapped and upside down
            (8, [g, w, r, b]), // to be turned left
            (99, [r, g, b, w]),
        ] {
            let p = decode_bytes(&tiff_of(orientation, &[r, g, b, w])).unwrap();
            assert_eq!(p.pixels, pixels(2, &upright), "orientation {orientation}");
        }
        // Turned on its side, the sizes swap.
        let p = decode_bytes(&tiff(6)).unwrap();
        assert_eq!((p.size, p.pixels), ((1, 2), pixels(1, &[r, g])));
    }

    #[test]
    fn what_is_no_picture_says_so() {
        assert_eq!(
            decode_bytes(b"not a picture, whatever its name")
                .err()
                .unwrap(),
            "Windows has no decoder for it"
        );
        let mut cut = tiff(1);
        cut.truncate(12);
        assert!(decode_bytes(&cut).is_err());
    }

    #[test]
    fn only_whole_files_named_as_pictures_are_decoded() {
        let path = |s: &str| WPath::parse(s).unwrap();
        let file = |len: u64| (Data::Owned(tiff(1)), len, Part::Whole);
        let whole = tiff(1).len() as u64;
        assert!(decode(&path(r"C:\a.txt"), &file(whole)).is_none());
        assert!(decode(&path(r"C:\a.tif"), &(Data::Empty, 0, Part::Whole)).is_none());
        assert!(decode(&path(r"C:\a.tif"), &file(whole)).unwrap().is_ok());
        assert!(
            decode(&path(r"C:\a.tif"), &file(whole + 1))
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn a_very_large_picture_is_kept_smaller() {
        assert_eq!(kept_size(4000, 3000, 12_000_000), (4000, 3000));
        assert_eq!(kept_size(4000, 3000, 3_000_000), (2000, 1500));
        assert_eq!(kept_size(1_000_000, 1, 100), (100, 1));
        assert_eq!(kept_size(1, 1_000_000, 100), (1, 100));
    }

    #[test]
    fn a_picture_fits_but_does_not_grow() {
        assert_eq!(fit_size(4000, 2000, 1000, 1000), (1000, 500));
        assert_eq!(fit_size(2000, 4000, 1000, 1000), (500, 1000));
        assert_eq!(fit_size(16, 16, 1000, 1000), (16, 16));
        assert_eq!(
            fit_size(10_000, 1, 100, 100),
            (100, 1),
            "never without height"
        );
        assert_eq!(fit_size(10, 10, 0, -5), (1, 1), "a window without room");
    }

    #[test]
    fn a_smaller_picture_is_the_mean_of_the_pixels() {
        let p = pixels(4, &[RED, RED, BLUE, BLUE, RED, RED, BLUE, BLUE]);
        assert_eq!(shrink(&p, 2, 1), pixels(2, &[RED, BLUE]));
        assert_eq!(shrink(&p, 1, 1), pixels(1, &[[128, 0, 128, 255]]));
        // Three into two: the middle one is half in each.
        let p = pixels(3, &[RED, GREEN, BLUE]);
        assert_eq!(
            shrink(&p, 2, 1),
            pixels(2, &[[0, 85, 170, 255], [170, 85, 0, 255]])
        );
        // One color stays exactly that, whatever the sizes.
        let white = pixels(97, &vec![WHITE; 97 * 61]);
        assert_eq!(shrink(&white, 31, 17), pixels(31, &vec![WHITE; 31 * 17]));
    }

    #[test]
    #[ignore = "a measurement: run it in a release build"]
    fn fitting_speed() {
        // The largest picture kept, into a window of a 4K screen.
        let p = pixels(9459, &vec![RED; 9459 * 7094]);
        for _ in 0..5 {
            let clock = std::time::Instant::now();
            let small = shrink(&p, 2800, 2100);
            println!("{:?} for {} pixels", clock.elapsed(), p.w * p.h);
            assert_eq!(small.bits[..4], RED);
        }
    }

    #[test]
    fn a_part_is_cut_out() {
        let p = pixels(3, &[RED, GREEN, BLUE, BLUE, RED, GREEN]);
        assert_eq!(crop(&p, 1, 0, 2, 2), pixels(2, &[GREEN, BLUE, RED, GREEN]));
        assert_eq!(crop(&p, 0, 1, 1, 1), pixels(1, &[BLUE]));
    }

    #[test]
    fn transparent_pixels_show_the_checkerboard() {
        let mut p = pixels(2, &[[0; 4], RED]);
        put_on_checker(&mut p, 0, 0);
        assert_eq!(p, pixels(2, &[WHITE, RED]));
        // The next square, and half transparent white (premultiplied).
        let d = CHECKER[1];
        let mut p = pixels(2, &[[0; 4], [128; 4]]);
        put_on_checker(&mut p, SQUARE, 0);
        let half = 128 + (u32::from(d) * 127 / 255) as u8;
        assert_eq!(p, pixels(2, &[[d, d, d, 255], [half, half, half, 255]]));
        // Scrolled: the squares move with the picture.
        let mut p = pixels(1, &[[0; 4]]);
        put_on_checker(&mut p, SQUARE, SQUARE);
        assert_eq!(p, pixels(1, &[WHITE]));
    }

    #[test]
    fn scrolling_stays_on_the_picture() {
        let (v, p) = (View::default(), picture(300, 50));
        v.actual.set(true);
        v.go(&p, (100, 100), (-5, 7));
        assert_eq!(v.at.get(), (0, 0), "all of its height is in view");
        v.go(&p, (100, 100), (i32::MAX, i32::MAX));
        assert_eq!(v.at.get(), (200, 0));
        assert!(v.movable(&p, (100, 100)) && !v.movable(&p, (300, 50)));
        v.actual.set(false);
        assert!(!v.movable(&p, (100, 100)), "fitted");
    }

    #[test]
    fn the_actual_size_opens_at_the_mouse() {
        // 1000 x 1000 fitted into 100 x 200: 100 x 100, 50 below the top.
        let (v, p) = (View::default(), picture(1000, 1000));
        v.toggle(&p, (100, 200), (50, 100));
        assert!(v.actual.get());
        assert_eq!(v.at.get(), (450, 400), "the middle stays under the mouse");
        v.toggle(&p, (100, 200), (0, 0));
        assert!(!v.actual.get());
        v.toggle(&p, (100, 200), (0, 0));
        assert_eq!(v.at.get(), (0, 0), "beside the picture: its nearest corner");
    }
}
