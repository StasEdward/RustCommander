use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::core::Result;

/// Initializes COM as a single-threaded apartment for the current thread
/// and uninitializes it on drop. Must be created and dropped on the same thread.
pub struct ComApartment {
    // Not Send/Sync: COM apartments are bound to a thread.
    _not_send: std::marker::PhantomData<*const ()>,
}

impl ComApartment {
    pub fn init_sta() -> Result<Self> {
        // SAFETY: no reserved pointer; flags are valid. S_FALSE (already initialized) is
        // a success code and still requires a matching CoUninitialize, which drop provides.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
        Ok(Self {
            _not_send: std::marker::PhantomData,
        })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: paired with the successful CoInitializeEx in init_sta on this thread.
        unsafe { CoUninitialize() };
    }
}
