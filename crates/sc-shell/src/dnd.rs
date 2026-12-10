//! OLE drag and drop: shell data objects for outgoing drags, `CF_HDROP` reading and an
//! `IDropTarget` that forwards to a Rust trait.
//!
//! Everything runs on the UI thread, which must be initialized with [`OleApartment`]
//! (drag and drop needs `OleInitialize`, not only `CoInitializeEx`).

use crate::contextmenu::{FolderItems, Pidls};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_ABORT, E_NOTIMPL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, POINTL, S_OK,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoDisconnectObject, DVASPECT_CONTENT, FORMATETC,
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM,
    TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, DragQueryFileW, HDROP, IDataObjectAsyncCapability,
    IDropTargetHelper, SHCreateShellItemArray, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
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

/// The shell's data object for `paths` (full display paths, NUL-free, any folders): the
/// formats Explorer itself offers (`CF_HDROP`, shell ID lists, file names), so every
/// drop target that takes files understands it.
pub fn data_object_for_paths(paths: &[Vec<u16>]) -> Result<IDataObject> {
    if paths.is_empty() {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    // Items of one folder (the usual drag out of a panel): the folder is parsed once and
    // each name inside it, rather than every full path from the desktop down.
    let items = match FolderItems::parse(HWND::default(), paths) {
        // SAFETY: the IDs live as long as `items`; the array copies them.
        Ok(items) => unsafe {
            SHCreateShellItemArray(
                Some(items.folder_id()),
                &items.folder,
                Some(&items.children()),
            )
        }?,
        // Items of several folders (search results) or a drive root: every full path.
        Err(_) => {
            let mut pidls = Pidls(Vec::with_capacity(paths.len()));
            for p in paths {
                pidls.push_parsed(p)?;
            }
            // SAFETY: the PIDLs are valid for the call; the array copies them.
            unsafe { SHCreateShellItemArrayFromIDLists(&pidls.as_const()) }?
        }
    };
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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DragFiles {
    /// No `CF_HDROP` (virtual files, text, our own archive drag).
    #[default]
    None,
    /// Files, not read yet: the source renders them on demand (it supports asynchronous
    /// drops, typically an archiver that extracts on request), so they are read only after
    /// the drop, through [`AsyncDrop::read_paths`].
    Unread,
    Paths(Vec<Vec<u16>>),
}

impl DragFiles {
    /// What `data` offers. Reads the paths at once (`GetData`, which a source that renders
    /// files on demand answers only after extracting them) unless the source is
    /// asynchronous.
    fn of(data: &IDataObject) -> Self {
        if !has_files(data) {
            DragFiles::None
        } else if AsyncDrop::supported(data) {
            DragFiles::Unread
        } else {
            hdrop_paths(data).map_or(DragFiles::None, DragFiles::Paths)
        }
    }
}

/// Keeps a drop's files alive until our job is done with them, then lets them go: until
/// this is finished or dropped, a source that hands over temporary files cannot delete
/// them under us. Two kinds of source:
/// - asynchronous ones (`IDataObjectAsyncCapability`): the source itself keeps its data
///   until we end the operation; dropping this unfinished reports a failure to it;
/// - copy-only sources of files in the temporary folder that are not asynchronous (an
///   archiver that deletes them as soon as the drag ends): their files are hard-linked
///   into a folder of ours before `Drop` returns, which costs no copying, and the job
///   reads the links; the folder is removed when this ends.
pub struct AsyncDrop {
    op: Option<IDataObjectAsyncCapability>,
    /// The data object of an asynchronous drop, for [`AsyncDrop::read_paths`].
    data: Option<IDataObject>,
    /// Our folder of links to the source's temporary files.
    snapshot: Option<PathBuf>,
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
        Some(Self {
            op: Some(op),
            data: Some(data.clone()),
            snapshot: None,
        })
    }

    /// True when the source supports asynchronous drops.
    fn supported(data: &IDataObject) -> bool {
        let Ok(op) = data.cast::<IDataObjectAsyncCapability>() else {
            return false;
        };
        // SAFETY: plain COM call on a live interface.
        unsafe { op.GetAsyncMode() }.is_ok_and(|b| b.as_bool())
    }

    /// The files of an asynchronous drop. Call it after `Drop` has returned: the source
    /// renders them now (an archiver extracts them), and it can only do that once its own
    /// drag loop has ended. None for other drops, or when the source gives none.
    pub fn read_paths(&self) -> Option<Vec<Vec<u16>>> {
        self.data.as_ref().and_then(hdrop_paths)
    }

    /// For the files of a drop (`paths`, from a source that allows `allowed`): when they
    /// lie in the temporary folder and the source only allows a copy (see the type's doc),
    /// hard-links them into a folder of ours and returns the links (same names, in the
    /// same order) with the hold that removes them. None when not needed, or when linking
    /// fails (another volume, a file system without hard links): the drop then reads the
    /// source's own files, as before.
    pub fn snapshot(paths: &[Vec<u16>], allowed: DROPEFFECT) -> Option<(Self, Vec<Vec<u16>>)> {
        if allowed.0 & DROPEFFECT_MOVE.0 != 0 {
            return None; // decided before asking the system for the temporary folder
        }
        let roots = temp_roots();
        if !needs_snapshot(paths, &roots, allowed) {
            return None;
        }
        let root = temp_root_of(&paths[0], &roots)?;
        let folder = snapshot_folder(&os_path(root));
        let links = match link_all(paths, &folder) {
            Ok(links) => links,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&folder);
                return None;
            }
        };
        let hold = Self {
            op: None,
            data: None,
            snapshot: Some(folder),
        };
        Some((hold, links))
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
        self.data = None;
        if let Some(folder) = self.snapshot.take() {
            // Only links: removing them leaves every file of the source as it is. On a
            // thread of its own, as a large tree takes a while.
            let remove = move || {
                let _ = std::fs::remove_dir_all(&folder);
            };
            let spawned = std::thread::Builder::new()
                .name("drop-snapshot-cleanup".into())
                .spawn(remove.clone());
            if spawned.is_err() {
                remove();
            }
        }
    }
}

impl Drop for AsyncDrop {
    fn drop(&mut self) {
        self.end(false);
    }
}

/// The temporary folder as the system gives it, and in long form when that differs (it
/// may be an 8.3 short path, while a source may hand over long paths, or the other way
/// round).
fn temp_roots() -> Vec<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let temp = std::env::temp_dir();
    let mut roots = vec![temp.as_os_str().encode_wide().collect::<Vec<u16>>()];
    if let Ok(long) = std::fs::canonicalize(&temp) {
        let long: Vec<u16> = long.as_os_str().encode_wide().collect();
        let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
        let long = long
            .strip_prefix(verbatim.as_slice())
            .unwrap_or(&long)
            .to_vec();
        if !roots.contains(&long) {
            roots.push(long);
        }
    }
    roots
}

/// The one of `temp_roots` that holds `path` (strictly below it), compared without
/// regard to case.
fn temp_root_of<'a>(path: &[u16], temp_roots: &'a [Vec<u16>]) -> Option<&'a [u16]> {
    let upper = |s: &[u16]| String::from_utf16_lossy(s).to_uppercase();
    let path = upper(path);
    temp_roots
        .iter()
        .find(|root| {
            let root = upper(root);
            let root = root.strip_suffix('\\').unwrap_or(&root);
            path.strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('\\'))
                .is_some_and(|rest| !rest.is_empty())
        })
        .map(|r| r.as_slice())
}

/// Whether the files of a drop must be linked into a folder of ours before `Drop`
/// returns: all lie in a temporary folder and the source only allows a copy. Explorer
/// allows a move, and a move out of the temporary folder must stay one; an archiver
/// handing over files it extracted allows a copy only.
fn needs_snapshot(paths: &[Vec<u16>], temp_roots: &[Vec<u16>], allowed: DROPEFFECT) -> bool {
    !paths.is_empty()
        && allowed.0 & DROPEFFECT_MOVE.0 == 0
        && paths.iter().all(|p| temp_root_of(p, temp_roots).is_some())
}

fn os_path(wide: &[u16]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_wide(wide))
}

/// A new folder name under `root` for one drop's links.
fn snapshot_folder(root: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    root.join(format!("sc-drop-{}-{n}", std::process::id()))
}

/// Links each of `paths` into `folder\<index>\<its name>` (a subfolder each, so items of
/// the same name from different folders do not meet) and returns the links.
fn link_all(paths: &[Vec<u16>], folder: &Path) -> std::io::Result<Vec<Vec<u16>>> {
    use std::os::windows::ffi::OsStrExt;
    std::fs::create_dir(folder)?;
    let mut links = Vec::with_capacity(paths.len());
    for (i, p) in paths.iter().enumerate() {
        let src = os_path(p);
        let name = src
            .file_name()
            .ok_or_else(|| std::io::Error::other("no name"))?;
        let slot = folder.join(i.to_string());
        std::fs::create_dir(&slot)?;
        let dst = slot.join(name);
        link_tree(&src, &dst)?;
        links.push(dst.as_os_str().encode_wide().collect());
    }
    Ok(links)
}

/// Hard-links the file `src` as `dst`, or recreates the folder `src` as `dst` with links
/// to everything in it. A link of any kind (symbolic, junction) is an error: nothing is
/// followed out of the tree.
fn link_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Err(std::io::Error::other("a link in the dropped files"));
    }
    if !kind.is_dir() {
        return std::fs::hard_link(src, dst);
    }
    std::fs::create_dir(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        link_tree(&entry.path(), &dst.join(entry.file_name()))?;
    }
    // A link is the file itself; a recreated folder takes the source's attributes and
    // dates, which the copy carries over. Best effort: a missing date is no reason to
    // fall back to the source's own files.
    copy_folder_look(&meta, dst);
    Ok(())
}

fn copy_folder_look(meta: &std::fs::Metadata, dst: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // Read-only, hidden, system, archive, not content indexed.
    const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x2000;
    let attrs = meta.file_attributes() & SETTABLE;
    if attrs != 0 {
        let wide: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: wide is a NUL-terminated path.
        let _ =
            unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) };
    }
    let mut times = std::fs::FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = meta.accessed() {
        times = times.set_accessed(t);
    }
    if let Ok(t) = meta.created() {
        times = times.set_created(t);
    }
    let dir = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dst);
    if let Ok(dir) = dir {
        let _ = dir.set_times(times);
    }
}

/// What a window does with drags over it. Points are screen coordinates, `keys` the
/// `MK_*` state (with `MK_ALT`, 0x20, for Alt), `allowed` the effects the source permits.
/// Each call returns the effect to show (`DROPEFFECT_NONE` refuses).
pub trait DropHandler {
    /// `files` is read once here; the same drag's `over` calls do not read it again.
    fn enter(&self, files: &DragFiles, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT;
    fn over(&self, keys: u32, pt: POINT, allowed: DROPEFFECT) -> DROPEFFECT;
    fn leave(&self);
    /// `files`: what was dropped: the paths (for a copy-only source of temporary files,
    /// our own links to them), `Unread` for an asynchronous source (read them with
    /// [`AsyncDrop::read_paths`] of `hold` once this has returned), `None` when the data
    /// has no `CF_HDROP` (for example our own archive drag). `hold` keeps the source's
    /// files alive until the work is done. Must not run a modal loop: post the work and
    /// return.
    fn dropped(
        &self,
        files: DragFiles,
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
    /// The files that drag offers, read at enter and reused by the drop.
    files: RefCell<DragFiles>,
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

    /// Forgets the drag in progress. The data object is released after the borrow has
    /// ended: releasing a source's object is a call into it, which may come back to us.
    fn clear_drag(&self) {
        let data = self.data.try_borrow_mut().ok().and_then(|mut d| d.take());
        let files = self
            .files
            .try_borrow_mut()
            .map(|mut f| std::mem::take(&mut *f));
        drop((data, files));
    }
}

/// The files of a drop and what keeps them: for an asynchronous source the operation is
/// started and the files stay unread (see [`AsyncDrop::read_paths`]); a copy-only source
/// of temporary files gets its files linked (see [`AsyncDrop::snapshot`]).
fn settle(
    data: Option<&IDataObject>,
    files: DragFiles,
    allowed: DROPEFFECT,
) -> (DragFiles, Option<AsyncDrop>) {
    match files {
        DragFiles::Unread => match data.and_then(AsyncDrop::begin) {
            Some(hold) => (DragFiles::Unread, Some(hold)),
            // The source would not start an operation: its files are read now.
            None => {
                let paths = data.and_then(hdrop_paths);
                settle(
                    data,
                    paths.map_or(DragFiles::None, DragFiles::Paths),
                    allowed,
                )
            }
        },
        DragFiles::Paths(paths) => match AsyncDrop::snapshot(&paths, allowed) {
            Some((hold, links)) => (DragFiles::Paths(links), Some(hold)),
            None => (DragFiles::Paths(paths), None),
        },
        DragFiles::None => (DragFiles::None, None),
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
        let files = data.as_ref().map_or(DragFiles::None, DragFiles::of);
        let allowed = read_effect(pdweffect);
        let effect = this
            .with(|h| h.enter(&files, grfkeystate.0, point(pt), allowed))
            .unwrap_or(DROPEFFECT_NONE);
        set_effect(pdweffect, effect);
        if let (Some(helper), Some(d)) = (&this.helper, &data) {
            let p = point(pt);
            // SAFETY: valid window, live data object, point on the stack.
            let _ = unsafe { helper.DragEnter(this.hwnd, d, &p, effect) };
        }
        // The previous drag's leftovers (normally none) are released after the swap.
        let old_data = this
            .data
            .try_borrow_mut()
            .map(|mut d| std::mem::replace(&mut *d, data));
        let old_files = this
            .files
            .try_borrow_mut()
            .map(|mut f| std::mem::replace(&mut *f, files));
        drop((old_data, old_files));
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
        this.clear_drag();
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
        // The files read at enter: OLE drops the object that entered, so they need not be
        // read (GetData) again.
        let entered = this.data.try_borrow_mut().ok().and_then(|mut d| d.take());
        let cached = this
            .files
            .try_borrow_mut()
            .map(|mut f| std::mem::take(&mut *f))
            .unwrap_or_default();
        let files = if entered.is_some() && entered == data {
            cached
        } else {
            data.as_ref().map_or(DragFiles::None, DragFiles::of)
        };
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
                // Settled only for a drop someone handles: an unfinished hold ends itself.
                let (files, hold) = settle(data.as_ref(), files, allowed);
                h.dropped(files, hold, grfkeystate.0, point(pt), allowed)
            })
            .unwrap_or(DROPEFFECT_NONE);
        set_effect(pdweffect, effect);
        drop((entered, data));
        Ok(())
    }
}

/// A window registered as a drop target until this is revoked or dropped. Revoke it (or
/// drop it) before the window, or anything its handler points to, goes away.
pub struct DropRegistration {
    hwnd: HWND,
    target: ComObject<DropTarget>,
}

impl DropRegistration {
    /// Unregisters the window, drops the handler and cuts off any source still holding a
    /// proxy to the target, so no call reaches the handler afterwards. Dropping the
    /// registration does the same.
    pub fn revoke(self) {
        drop(self);
    }
}

impl Drop for DropRegistration {
    fn drop(&mut self) {
        // SAFETY: hwnd was registered with this target (an error otherwise is harmless).
        let _ = unsafe { RevokeDragDrop(self.hwnd) };
        if let Some(state) = self.target.0.get() {
            // Taken out of the cells first and dropped after the borrows have ended: the
            // handler and the data object may run code that comes back to the target.
            let handler = state
                .handler
                .try_borrow_mut()
                .ok()
                .and_then(|mut h| h.take());
            drop(handler);
            state.clear_drag();
        }
        let unknown: IUnknown = self.target.to_interface();
        // SAFETY: disconnects remote proxies of our own object; the object stays alive
        // while references remain.
        let _ = unsafe { CoDisconnectObject(&unknown, None) };
    }
}

/// Makes `hwnd` a drop target served by `handler` until the returned registration is
/// revoked or dropped.
pub fn register_drop_target(hwnd: HWND, handler: Box<dyn DropHandler>) -> Result<DropRegistration> {
    // SAFETY: plain object creation; failure only loses the drag image.
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
    let target = ComObject::new(DropTarget(ThreadBound::new(TargetState {
        hwnd,
        handler: RefCell::new(Some(handler)),
        helper,
        data: RefCell::new(None),
        files: RefCell::new(DragFiles::None),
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

    #[test]
    fn paths_of_several_folders_round_trip() {
        let _ole = OleApartment::init().unwrap();
        let dir = temp_dir("folders");
        std::fs::create_dir_all(dir.join("one")).unwrap();
        std::fs::create_dir_all(dir.join("two")).unwrap();
        let a = dir.join("one").join("a.txt");
        let b = dir.join("two").join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let paths = vec![wide(&a), wide(&b)];
        let data = data_object_for_paths(&paths).unwrap();
        assert_eq!(hdrop_paths(&data), Some(paths));
        drop(data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn temp_folder_of_a_path() {
        let roots = [
            w(r"C:\Users\ANN~1\AppData\Local\Temp"),
            w(r"C:\Users\ann\AppData\Local\Temp\"),
        ];
        let root = |p: &str| temp_root_of(&w(p), &roots).map(String::from_utf16_lossy);
        assert!(root(r"C:\Users\Ann\AppData\Local\Temp\7zE1\a.txt").is_some());
        assert!(root(r"c:\users\ann~1\appdata\local\temp\Rar$DRa1\b").is_some());
        assert_eq!(
            root(r"C:\Users\ann\AppData\Local\Temp"),
            None,
            "the folder itself"
        );
        assert_eq!(root(r"C:\Users\ann\AppData\Local\Temporary\a"), None);
        assert_eq!(root(r"D:\data\a.txt"), None);
    }

    #[test]
    fn only_copy_only_sources_of_temporary_files_are_linked() {
        let roots = [w(r"C:\Temp")];
        let temp = [w(r"C:\Temp\7zE1\a.txt"), w(r"C:\Temp\7zE1\sub")];
        let mixed = [w(r"C:\Temp\7zE1\a.txt"), w(r"D:\b.txt")];
        let move_too = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert!(needs_snapshot(&temp, &roots, DROPEFFECT_COPY));
        // Explorer allows a move: moving out of the temp folder stays a move.
        assert!(!needs_snapshot(&temp, &roots, move_too));
        assert!(!needs_snapshot(&mixed, &roots, DROPEFFECT_COPY));
        assert!(!needs_snapshot(&[w(r"D:\b.txt")], &roots, DROPEFFECT_COPY));
        assert!(!needs_snapshot(&[], &roots, DROPEFFECT_COPY));
    }

    #[test]
    fn snapshot_outlives_the_source_files() {
        let src = temp_dir("snap-src");
        std::fs::create_dir_all(src.join("x").join("sub").join("empty")).unwrap();
        std::fs::create_dir_all(src.join("y")).unwrap();
        std::fs::write(src.join("x").join("a.txt"), b"first").unwrap();
        std::fs::write(src.join("y").join("a.txt"), b"second").unwrap();
        std::fs::write(src.join("x").join("sub").join("b.txt"), b"deep").unwrap();
        let paths = vec![
            wide(&src.join("x").join("a.txt")),
            wide(&src.join("y").join("a.txt")),
            wide(&src.join("x").join("sub")),
        ];
        let (hold, links) = AsyncDrop::snapshot(&paths, DROPEFFECT_COPY).expect("linked");
        let links: Vec<std::path::PathBuf> = links
            .iter()
            .map(|l| std::path::PathBuf::from(String::from_utf16(l).unwrap()))
            .collect();
        let names: Vec<_> = links
            .iter()
            .map(|l| l.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["a.txt", "a.txt", "sub"], "names are kept");
        assert_ne!(links[0], links[1]);
        // The source deletes its files when the drag ends.
        std::fs::remove_dir_all(&src).unwrap();
        assert_eq!(std::fs::read(&links[0]).unwrap(), b"first");
        assert_eq!(std::fs::read(&links[1]).unwrap(), b"second");
        assert_eq!(std::fs::read(links[2].join("b.txt")).unwrap(), b"deep");
        assert!(links[2].join("empty").is_dir());
        let root = links[0].parent().unwrap().parent().unwrap().to_owned();
        hold.finish(true);
        // Removed on a thread of its own.
        let start = std::time::Instant::now();
        while root.exists() && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!root.exists(), "the snapshot is removed");
    }

    #[test]
    fn no_snapshot_for_a_source_that_allows_a_move() {
        let src = temp_dir("snap-move");
        std::fs::write(src.join("a.txt"), b"x").unwrap();
        let paths = vec![wide(&src.join("a.txt"))];
        let both = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        assert!(AsyncDrop::snapshot(&paths, both).is_none());
        let _ = std::fs::remove_dir_all(&src);
    }

    /// Takes any drag of paths as a link and notes what it was given.
    struct Recorder(std::rc::Rc<RefCell<Vec<DragFiles>>>);

    impl DropHandler for Recorder {
        fn enter(&self, files: &DragFiles, _: u32, _: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
            self.0.borrow_mut().push(files.clone());
            DROPEFFECT(allowed.0 & 4) // DROPEFFECT_LINK
        }
        fn over(&self, _: u32, _: POINT, _: DROPEFFECT) -> DROPEFFECT {
            DROPEFFECT_NONE
        }
        fn leave(&self) {}
        fn dropped(
            &self,
            files: DragFiles,
            hold: Option<AsyncDrop>,
            _: u32,
            _: POINT,
            allowed: DROPEFFECT,
        ) -> DROPEFFECT {
            assert!(hold.is_none(), "files that stay need no keeping");
            self.0.borrow_mut().push(files);
            DROPEFFECT(allowed.0 & 4)
        }
    }

    /// A drag as Explorer and our own panels offer it, through the COM object OLE calls.
    #[test]
    fn a_drop_hands_over_the_paths() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        let _ole = OleApartment::init().unwrap();
        let dir = temp_dir("target");
        let file = dir.join("a b.txt");
        std::fs::write(&file, b"a").unwrap();
        let paths = vec![wide(&file)];
        let data = data_object_for_paths(&paths).unwrap();
        // SAFETY: a plain message-only window, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        let reg = register_drop_target(hwnd, Box::new(Recorder(seen.clone()))).unwrap();
        let target: IDropTarget = reg.target.to_interface();
        let all = DROPEFFECT(7);
        let (mut enter, mut drop_) = (all, all);
        // SAFETY: live objects of this thread, effects on the stack.
        unsafe {
            let keys = MODIFIERKEYS_FLAGS(0);
            target
                .DragEnter(&data, keys, POINTL::default(), &mut enter)
                .unwrap();
            target
                .Drop(&data, keys, POINTL::default(), &mut drop_)
                .unwrap();
        }
        assert_eq!((enter.0, drop_.0), (4, 4), "a link, so nothing is deleted");
        let want = DragFiles::Paths(paths);
        assert_eq!(*seen.borrow(), vec![want.clone(), want]);
        reg.revoke();
        // SAFETY: our window, destroyed once.
        let _ = unsafe { DestroyWindow(hwnd) };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
