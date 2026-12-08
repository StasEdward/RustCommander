//! What kind of disk a path lives on, to pick how many threads read it.
//!
//! Parallel walks pay off on SSDs (requests overlap) but make a spinning disk seek between
//! the places several threads are reading, which is slower than one thread reading in
//! order. Windows reports this as the "seek penalty" of the device.

use crate::path::WPath;

/// Threads for walking a tree on a disk with a seek penalty: one lists, one stays ready
/// so a slow folder does not stall the walk. Reading file contents uses one.
pub const HDD_WALK_THREADS: usize = 2;
pub const HDD_READ_THREADS: usize = 1;

/// True if the volume holding `path` is on a disk with a seek penalty (a spinning HDD),
/// false for SSDs, None when Windows cannot say: network paths, RAM disks, volumes that
/// span several disks, or a refused query. Callers treat None like an SSD.
#[cfg(windows)]
pub fn has_seek_penalty(path: &WPath) -> Option<bool> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    use windows::core::PCWSTR;

    use windows::Win32::Storage::FileSystem::GetDriveTypeW;

    let plain = path.as_wide();
    // Only local disks: UNC paths and mapped network drives have no device to ask, and
    // touching them could block on the network. GetDriveTypeW does no I/O.
    let drive = plain.get(..2).filter(|d| d[1] == b':' as u16)?;
    let root: Vec<u16> = vec![drive[0], b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is NUL-terminated.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
        return None;
    }
    // Mount point of the volume ("C:\", or a folder a volume is mounted on).
    let mut mount = vec![0u16; 1024];
    let full = path.to_wide_nul();
    // SAFETY: full is NUL-terminated; mount is a writable buffer of the given length.
    unsafe { GetVolumePathNameW(PCWSTR(full.as_ptr()), &mut mount) }.ok()?;
    let mount_len = mount.iter().position(|&c| c == 0)?;
    mount.truncate(mount_len + 1);
    // \\?\C:\ -> C:\ (GetVolumeNameForVolumeMountPointW wants the plain form).
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    if mount.starts_with(&prefix) && mount.get(5) == Some(&(b':' as u16)) {
        mount.drain(..4);
    }
    let mut volume = vec![0u16; 64];
    // SAFETY: mount is NUL-terminated and ends with a backslash; volume is writable.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut volume) }.ok()?;
    // "\\?\Volume{GUID}\" -> "\\?\Volume{GUID}": the device, not its root folder.
    let len = volume.iter().position(|&c| c == 0)?;
    if len == 0 || volume[len - 1] != b'\\' as u16 {
        return None;
    }
    volume[len - 1] = 0;

    // SAFETY: volume is NUL-terminated. Access 0 is enough for this query and needs no
    // administrator rights.
    let device = unsafe {
        CreateFileW(
            PCWSTR(volume.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut desc = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;
    // SAFETY: valid device handle; in/out buffers are sized structs living for the call.
    let ok = unsafe {
        DeviceIoControl(
            device,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(&mut desc as *mut _ as *mut _),
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
    };
    // SAFETY: handle from CreateFileW, closed once.
    unsafe {
        let _ = CloseHandle(device);
    }
    ok.ok()?;
    (returned as usize >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>())
        .then_some(desc.IncursSeekPenalty != 0)
}

#[cfg(not(windows))]
pub fn has_seek_penalty(_path: &WPath) -> Option<bool> {
    None
}

/// True if any of `roots` is on a spinning disk.
pub fn any_on_hdd(roots: &[WPath]) -> bool {
    roots.iter().any(|r| has_seek_penalty(r) == Some(true))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn answers_for_local_and_network_paths() {
        // Local drives: the answer depends on the hardware, and virtual disks (CI VMs)
        // may not report a seek penalty at all, so only check that the query runs and
        // agrees with itself for a folder on the same drive.
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let root = WPath::parse(&format!("{sys}\\")).unwrap();
        let windows = WPath::parse(&format!("{sys}\\Windows")).unwrap();
        assert_eq!(has_seek_penalty(&root), has_seek_penalty(&windows));
        // Network paths and missing drive letters are never queried.
        let unc = WPath::parse(r"\\localhost\c$\Windows").unwrap();
        assert_eq!(has_seek_penalty(&unc), None);
        let present: Vec<char> = (b'A'..=b'Z')
            .map(char::from)
            .filter(|c| std::path::Path::new(&format!("{c}:\\")).exists())
            .collect();
        if let Some(missing) = (b'A'..=b'Z')
            .rev()
            .map(char::from)
            .find(|c| !present.contains(c))
        {
            let path = WPath::parse(&format!("{missing}:\\x")).unwrap();
            assert_eq!(has_seek_penalty(&path), None);
        }
        assert!(!any_on_hdd(&[]));
    }
}
