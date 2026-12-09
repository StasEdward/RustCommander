//! OLE drag and drop: shell data objects for outgoing drags, `CF_HDROP` reading and an
//! `IDropTarget` that forwards to a Rust trait.
//!
//! Everything runs on the UI thread, which must be initialized with [`OleApartment`]
//! (drag and drop needs `OleInitialize`, not only `CoInitializeEx`).

use std::cell::RefCell;
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_ABORT, E_NOTIMPL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, POINTL, S_OK,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoDisconnectObject, CoTaskMemFree, DVASPECT_CONTENT,
    FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA,
    STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, DragQueryFileW, HDROP, IDataObjectAsyncCapability,
    IDropTargetHelper, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName,
};
use windows::core::{ComObject, IUnknown, Interface, PCWSTR, Ref, Result, implement};

/// Initializes OLE (an STA plus drag and drop and the clipboard) for the current thread and
/// uninitializes it on drop. Must be created and dropped on the same thread.
pub struct OleApartment {
    // Not Send/Sync: OLE is bound to a thread.
    _not_send: std::marker::PhantomData<*const ()>,
}

impl OleApartment {
    pub fn init() -> Result<Self> {
        // SAFETY: no reserved pointer. S_FALSE (already initialized) is a success code and
        // still needs the matching OleUninitialize that drop provides.
        unsafe { OleInitialize(None) }?;
        Ok(Self {
            _not_send: std::marker::PhantomData,
        })
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        // SAFETY: paired with the successful OleInitialize in init on this thread.
        unsafe { OleUninitialize() };
    }
}

/// Owns absolute PIDLs and frees them on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            // SAFETY: each pointer came from SHParseDisplayName and is freed once.
            unsafe { CoTaskMemFree(Some(p as *const _)) };
        }
    }
}

/// The shell's data object for `paths` (full display paths, NUL-free, any folders): the
/// formats Explorer itself offers (`CF_HDROP`, shell ID lists, file names), so every
/// drop target that takes files understands it.
pub fn data_object_for_paths(paths: &[Vec<u16>]) -> Result<IDataObject> {
    if paths.is_empty() {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for p in paths {
        let wide: Vec<u16> = p.iter().copied().chain(Some(0)).collect();
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: wide is NUL-terminated; pidl receives an allocation freed by Pidls.
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }?;
        pidls.0.push(pidl);
    }
    let list: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|&p| p as *const _).collect();
    // SAFETY: the PIDLs are valid for the call; the array copies them.
    let items = unsafe { SHCreateShellItemArrayFromIDLists(&list) }?;
    // SAFETY: plain COM call; BHID_DataObject is a static GUID.
    unsafe { items.BindToHandler(None, &BHID_DataObject) }
}

/// A data object that offers no format at all: a drag only our own panels accept (they
/// recognize their own drag in progress), refused by every other target. (The shell's
/// own data object with no items still answers for `CF_HDROP`.)
pub fn empty_data_object() -> IDataObject {
    InertData.into()
}

#[implement(IDataObject)]
struct InertData;

impl IDataObject_Impl for InertData_Impl {
    fn GetData(&self, _: *const FORMATETC) -> Result<STGMEDIUM> {
        Err(DV_E_FORMATETC.into())
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(DV_E_FORMATETC.into())
    }
    fn QueryGetData(&self, _: *const FORMATETC) -> windows::core::HRESULT {
        DV_E_FORMATETC
    }
    fn GetCanonicalFormatEtc(
        &self,
        _: *const FORMATETC,
        _: *mut FORMATETC,
    ) -> windows::core::HRESULT {
        E_NOTIMPL
    }
    fn SetData(
        &self,
        _: *const FORMATETC,
        _: *const STGMEDIUM,
        _: windows::core::BOOL,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, _: u32) -> Result<IEnumFORMATETC> {
        Err(E_NOTIMPL.into())
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// Runs a modal drag of `data` with the shell's default drop source and drag image.
/// Returns the effect the target performed (`DROPEFFECT_NONE` when cancelled or failed).
pub fn do_drag(hwnd: HWND, data: &IDataObject, effects: DROPEFFECT) -> DROPEFFECT {
    // SAFETY: data is a live data object; hwnd is our window; no drop source means the
    // shell's default one (Esc cancels, releasing the button drops).
    unsafe { SHDoDragDrop(Some(hwnd), data, None, effects) }.unwrap_or(DROPEFFECT_NONE)
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// True when `data` offers real files (`CF_HDROP`).
pub fn has_files(data: &IDataObject) -> bool {
    let fmt = hdrop_format();
    // SAFETY: fmt is a valid FORMATETC for the call.
    unsafe { data.QueryGetData(&fmt) }.is_ok()
}

/// The file paths of a `CF_HDROP` in `data`; None when it has none (virtual files, text).
pub fn hdrop_paths(data: &IDataObject) -> Option<Vec<Vec<u16>>> {
    let fmt = hdrop_format();
    // SAFETY: fmt is valid; the medium is released below.
    let mut medium = unsafe { data.GetData(&fmt) }.ok()?;
    let mut out = Vec::new();
    if medium.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: a TYMED_HGLOBAL medium holds an HGLOBAL; a CF_HDROP HGLOBAL is an HDROP,
        // which DragQueryFileW reads (locking it itself).
        unsafe {
            let hdrop = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                buf.truncate(got);
                if !buf.is_empty() {
                    out.push(buf);
                }
            }
        }
    }
    // SAFETY: the medium came from GetData and is released once.
    unsafe { ReleaseStgMedium(&mut medium) };
    (!out.is_empty()).then_some(out)
}

/// The files a drag offers, as known when it enters a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragFiles {
    /// No `CF_HDROP` (virtual files, text, our own archive drag).
    None,
    /// Files, not read yet: the source renders them on demand (it supports asynchronous
    /// drops, typically an archiver that extracts on request), so they are read at the drop.
    Unread,
    Paths(Vec<Vec<u16>>),
}

/// A drop the source keeps its data alive for (`IDataObjectAsyncCapability`): until this is
/// finished or dropped, a source that hands over temporary files does not delete them.
/// Dropping it unfinished reports a failure to the source.
pub struct AsyncDrop {
    op: Option<IDataObjectAsyncCapability>,
}

impl AsyncDrop {
    /// Starts an asynchronous operation on `data` if its source supports one.
    fn begin(data: &IDataObject) -> Option<Self> {
        let op: IDataObjectAsyncCapability = data.cast().ok()?;
        // SAFETY: plain COM calls on a live interface.
        unsafe {
            if !op.GetAsyncMode().ok()?.as_bool() {
                return None;
            }
            op.StartOperation(None).ok()?;
        }
        Some(Self { op: Some(op) })
    }

    /// True when the source supports asynchronous drops.
    fn supported(data: &IDataObject) -> bool {
        let Ok(op) = data.cast::<IDataObjectAsyncCapability>() else {
            return false;
        };
        // SAFETY: plain COM call on a live interface.
        unsafe { op.GetAsyncMode() }.is_ok_and(|b| b.as_bool())
    }

    /// Tells the source the operation has ended: done (as a copy: the source never deletes
    /// anything because of us) or failed/cancelled.
    pub fn finish(mut self, done: bool) {
        self.end(done);
    }

    fn end(&mut self, done: bool) {
        if let Some(op) = self.op.take() {
            let (hr, effect) = if done {
                (S_OK, DROPEFFECT_COPY)
            } else {
                (E_ABORT, DROPEFFECT_NONE)
            };
            // SAFETY: plain COM call; StartOperation succeeded on this object.
            let _ = unsafe { op.EndOperation(hr, None, effect.0) };
        }
    }
}

impl Drop for AsyncDrop {
    fn drop(&mut self) {
        self.end(false);
    }
}

/// What a window does with drags over it. Points are screen coordinates, `keys` the
/// `MK_*` state, `allowed` the effects the source permits. Each call returns the effect to
/// show (`DROPEFFECT_NONE` refuses).
pub trait DropHandler {
    fn enter(&self, files: DragFiles, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT;
    fn over(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT;
    fn leave(&self);
    /// `paths`: the dropped files, None when the data has no `CF_HDROP` (for example our
    /// own archive drag). `hold` keeps an asynchronous source's files alive until the work
    /// is done. Must not run a modal loop: post the work and return.
    fn dropped(
        &self,
        paths: Option<Vec<Vec<u16>>>,
        hold: Option<AsyncDrop>,
        keys: u32,
        pt: POINT,
        allowed: DROPEFFECT,
    ) -> DROPEFFECT;
}

/// A value usable only on the thread that created it. `#[implement]` requires Send + Sync
/// even for an apartment-bound object; this provides them soundly: access from any other
/// thread gets None, and a value whose last reference is released elsewhere is leaked
/// rather than dropped there.
struct ThreadBound<T> {
    owner: std::thread::ThreadId,
    value: std::mem::ManuallyDrop<T>,
}

// SAFETY: the value is only reached through `get`, which checks the owning thread, and is
// dropped only on that thread (see Drop).
unsafe impl<T> Send for ThreadBound<T> {}
// SAFETY: as above: shared access from another thread never reaches the value.
unsafe impl<T> Sync for ThreadBound<T> {}

impl<T> ThreadBound<T> {
    fn new(value: T) -> Self {
        Self {
            owner: std::thread::current().id(),
            value: std::mem::ManuallyDrop::new(value),
        }
    }

    fn get(&self) -> Option<&T> {
        (std::thread::current().id() == self.owner).then_some(&*self.value)
    }
}

impl<T> Drop for ThreadBound<T> {
    fn drop(&mut self) {
        if std::thread::current().id() == self.owner {
            // SAFETY: dropped once, here, on the owning thread.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.value) };
        }
    }
}

struct TargetState {
    hwnd: HWND,
    /// Cleared when the registration is revoked: calls a source still sends after that
    /// (it may hold a proxy to us) reach nothing.
    handler: RefCell<Option<Box<dyn DropHandler>>>,
    /// Draws the source's drag image over our window (None if it could not be created).
    helper: Option<IDropTargetHelper>,
    /// Data object of the drag in progress, for the helper's Drop.
    data: RefCell<Option<IDataObject>>,
}

/// Not agile: OLE calls a registered drop target on the thread that registered it.
#[implement(IDropTarget, Agile = false)]
struct DropTarget(ThreadBound<TargetState>);

impl DropTarget_Impl {
    fn state(&self) -> Result<&TargetState> {
        self.0
            .get()
            .ok_or_else(|| windows::Win32::Foundation::RPC_E_WRONG_THREAD.into())
    }
}

impl TargetState {
    /// Runs `f` with the handler; None once revoked (or re-entered while one runs).
    fn with<R>(&self, f: impl FnOnce(&dyn DropHandler) -> R) -> Option<R> {
        let handler = self.handler.try_borrow().ok()?;
        handler.as_deref().map(f)
    }
}

fn point(pt: &POINTL) -> POINT {
    POINT { x: pt.x, y: pt.y }
}

/// Writes `effect` to the out pointer OLE passed, if any.
fn set_effect(out: *mut DROPEFFECT, effect: DROPEFFECT) {
    if !out.is_null() {
        // SAFETY: OLE passes a valid in/out DROPEFFECT pointer.
        unsafe { *out = effect };
    }
}

fn read_effect(p: *mut DROPEFFECT) -> DROPEFFECT {
    if p.is_null() {
        DROPEFFECT_NONE
    } else {
        // SAFETY: OLE passes a valid in/out DROPEFFECT pointer.
        unsafe { *p }
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.state()?;
        let data = pdataobj.as_ref().cloned();
        let files = match &data {
            Some(d) if has_files(d) => {
                if AsyncDrop::supported(d) {
                    DragFiles::Unread
                } else {
                    hdrop_paths(d).map_or(DragFiles::None, DragFiles::Paths)
                }
            }
            _ => DragFiles::None,
        };
        let allowed = read_effect(pdweffect);
        let effect = this
            .with(|h| h.enter(files, grfkeystate.0, point(pt), allowed))
            .unwrap_or(DROPEFFECT_NONE);
        set_effect(pdweffect, effect);
        if let (Some(helper), Some(d)) = (&this.helper, &data) {
            let p = point(pt);
            // SAFETY: valid window, live data object, point on the stack.
            let _ = unsafe { helper.DragEnter(this.hwnd, d, &p, effect) };
        }
        *this.data.borrow_mut() = data;
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.state()?;
        let allowed = read_effect(pdweffect);
        let effect = this
            .with(|h| h.over(grfkeystate.0, point(pt), allowed))
            .unwrap_or(DROPEFFECT_NONE);
        set_effect(pdweffect, effect);
        if let Some(helper) = &this.helper {
            let p = point(pt);
            // SAFETY: point on the stack.
            let _ = unsafe { helper.DragOver(&p, effect) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        let this = self.state()?;
        this.with(|h| h.leave());
        if let Some(helper) = &this.helper {
            // SAFETY: plain COM call.
            let _ = unsafe { helper.DragLeave() };
        }
        *this.data.borrow_mut() = None;
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        let this = self.state()?;
        let data = pdataobj.as_ref().cloned();
        let paths = data.as_ref().and_then(hdrop_paths);
        // The helper's image goes first: the handler may post work that repaints.
        if let (Some(helper), Some(d)) = (&this.helper, &data) {
            let p = point(pt);
            let effect = read_effect(pdweffect);
            // SAFETY: live data object, point on the stack.
            let _ = unsafe { helper.Drop(d, &p, effect) };
        }
        let allowed = read_effect(pdweffect);
        let effect = this
            .with(|h| {
                // Started only for a drop someone handles: dropping it unfinished ends it.
                let hold = data.as_ref().and_then(AsyncDrop::begin);
                h.dropped(paths, hold, grfkeystate.0, point(pt), allowed)
            })
            .unwrap_or(DROPEFFECT_NONE);
        set_effect(pdweffect, effect);
        *this.data.borrow_mut() = None;
        Ok(())
    }
}

/// A window registered as a drop target. [`DropRegistration::revoke`] it before the
/// window (or anything its handler points to) goes away.
pub struct DropRegistration {
    hwnd: HWND,
    target: ComObject<DropTarget>,
}

impl DropRegistration {
    /// Unregisters the window, drops the handler and cuts off any source still holding a
    /// proxy to the target, so no call reaches the handler afterwards.
    pub fn revoke(self) {
        // SAFETY: hwnd was registered with this target (an error otherwise is harmless).
        let _ = unsafe { RevokeDragDrop(self.hwnd) };
        if let Some(state) = self.target.0.get() {
            // Taken outside the borrow: dropping the handler runs no COM.
            let handler = state
                .handler
                .try_borrow_mut()
                .ok()
                .and_then(|mut h| h.take());
            drop(handler);
            *state.data.borrow_mut() = None;
        }
        let unknown: IUnknown = self.target.to_interface();
        // SAFETY: disconnects remote proxies of our own object; the object stays alive
        // while references remain.
        let _ = unsafe { CoDisconnectObject(&unknown, None) };
    }
}

/// Makes `hwnd` a drop target served by `handler` until the returned registration is
/// revoked.
pub fn register_drop_target(hwnd: HWND, handler: Box<dyn DropHandler>) -> Result<DropRegistration> {
    // SAFETY: plain object creation; failure only loses the drag image.
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
    let target = ComObject::new(DropTarget(ThreadBound::new(TargetState {
        hwnd,
        handler: RefCell::new(Some(handler)),
        helper,
        data: RefCell::new(None),
    })));
    let iface: IDropTarget = target.to_interface();
    // SAFETY: hwnd is a window of this thread; OLE keeps its own reference to the target.
    unsafe { RegisterDragDrop(hwnd, &iface) }?;
    Ok(DropRegistration { hwnd, target })
}

/// Hides or shows the drag image drawn over our windows: hide it around scrolling or
/// repainting under a drag, or the image leaves trails.
pub fn show_drag_image(show: bool) {
    // SAFETY: plain object creation and call; the helper is process-wide, so a fresh
    // instance controls the same image.
    unsafe {
        if let Ok(helper) = CoCreateInstance::<_, IDropTargetHelper>(
            &CLSID_DragDropHelper,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            let _ = helper.Show(show);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(p: &std::path::Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().collect()
    }

    /// A fresh folder under %TEMP%, as a long path: CI runners give %TEMP% as an 8.3 short
    /// path (`C:\Users\RUNNER~1\...`), while the shell hands paths back in long form.
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sc-dnd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let long = std::fs::canonicalize(&dir).unwrap();
        // canonicalize returns a verbatim `\\?\C:\...` path; the shell gives `C:\...`.
        let text = long.to_string_lossy();
        std::path::PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
    }

    #[test]
    fn paths_round_trip_through_shell_data_object() {
        let _ole = OleApartment::init().unwrap();
        let dir = temp_dir("roundtrip");
        let a = dir.join("a.txt");
        std::fs::write(&a, b"x").unwrap();
        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let paths = vec![wide(&a), wide(&sub)];
        let data = data_object_for_paths(&paths).unwrap();
        assert!(has_files(&data));
        assert_eq!(hdrop_paths(&data), Some(paths));
        drop(data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_data_object_has_no_files() {
        let _ole = OleApartment::init().unwrap();
        let data = empty_data_object();
        assert!(!has_files(&data));
        assert_eq!(hdrop_paths(&data), None);
    }
}
