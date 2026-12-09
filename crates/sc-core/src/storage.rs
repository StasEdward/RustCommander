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

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;

/// `GetDriveTypeW` of the drive-letter root of `path`, which does no I/O; None for a UNC
/// path.
#[cfg(windows)]
fn drive_type_of_letter(path: &WPath) -> Option<u32> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    let drive = path.as_wide().get(..2).filter(|d| d[1] == b':' as u16)?;
    let root: Vec<u16> = vec![drive[0], b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is NUL-terminated.
    Some(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) })
}

/// The mount point of the volume holding `path` (`C:\`, or a folder a volume is mounted
/// on), NUL-terminated, in the plain form the volume APIs want.
#[cfg(windows)]
fn mount_point(path: &WPath) -> Option<Vec<u16>> {
    use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
    use windows::core::PCWSTR;
    let mut mount = vec![0u16; 1024];
    let full = path.to_shell_display_nul();
    // SAFETY: full is NUL-terminated; mount is a writable buffer of the given length.
    unsafe { GetVolumePathNameW(PCWSTR(full.as_ptr()), &mut mount) }.ok()?;
    let mount_len = mount.iter().position(|&c| c == 0)?;
    mount.truncate(mount_len + 1);
    // \\?\C:\ -> C:\ (GetVolumeNameForVolumeMountPointW wants the plain form).
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    if mount.starts_with(&prefix) && mount.get(5) == Some(&(b':' as u16)) {
        mount.drain(..4);
    }
    Some(mount)
}

/// Asks the device of the volume mounted at `mount` for storage property `property`,
/// into `out`. Returns the bytes written, None when it cannot be asked.
#[cfg(windows)]
fn query_volume_device(
    mount: &[u16],
    property: windows::Win32::System::Ioctl::STORAGE_PROPERTY_ID,
    out: &mut [u64],
) -> Option<usize> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetVolumeNameForVolumeMountPointW, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
    };
    use windows::core::PCWSTR;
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
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut returned = 0u32;
    // SAFETY: valid device handle; the query lives for the call and `out` is writable
    // for the size given (u64 elements keep it aligned for the descriptor read from it).
    let ok = unsafe {
        DeviceIoControl(
            device,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(out.as_mut_ptr().cast()),
            size_of_val(out) as u32,
            Some(&mut returned),
            None,
        )
    };
    // SAFETY: handle from CreateFileW, closed once.
    unsafe {
        let _ = CloseHandle(device);
    }
    ok.ok()?;
    Some(returned as usize)
}

/// True if the volume holding `path` is on a disk with a seek penalty (a spinning HDD),
/// false for SSDs, None when Windows cannot say: network paths, RAM disks, volumes that
/// span several disks, or a refused query. Callers treat None like an SSD.
#[cfg(windows)]
pub fn has_seek_penalty(path: &WPath) -> Option<bool> {
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, StorageDeviceSeekPenaltyProperty,
    };
    // Only local disks: UNC paths and mapped network drives have no device to ask, and
    // touching them could block on the network.
    let kind = drive_type_of_letter(path)?;
    if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
        return None;
    }
    let mount = mount_point(path)?;
    let mut out = [0u64; size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>().div_ceil(8)];
    let returned = query_volume_device(&mount, StorageDeviceSeekPenaltyProperty, &mut out)?;
    // SAFETY: `out` is aligned and at least as large as the descriptor, which is plain
    // data that the device filled (or left zeroed).
    let desc = unsafe { &*out.as_ptr().cast::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() };
    (returned >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()).then_some(desc.IncursSeekPenalty != 0)
}

#[cfg(not(windows))]
pub fn has_seek_penalty(_path: &WPath) -> Option<bool> {
    None
}

/// What the volume holding a file says about how it can go away under a reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeFacts {
    /// A UNC path or a mapped network drive.
    pub remote: bool,
    /// `GetDriveTypeW` of the volume's mount point.
    pub drive_type: u32,
    /// `STORAGE_BUS_TYPE` of the volume's disk, None when it cannot be asked (a network
    /// path, a volume over several disks, a refused query).
    pub bus: Option<i32>,
    /// The disk reports media that can be taken out.
    pub removable_media: bool,
}

/// Facts about the volume holding `path`, best given as the file's final path (links
/// resolved, as `GetFinalPathNameByHandleW` gives it). A network path is never asked.
#[cfg(windows)]
pub fn volume_facts(path: &WPath) -> VolumeFacts {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::Ioctl::{STORAGE_DEVICE_DESCRIPTOR, StorageDeviceProperty};
    use windows::core::PCWSTR;
    let remote = VolumeFacts {
        remote: true,
        drive_type: DRIVE_REMOTE,
        bus: None,
        removable_media: false,
    };
    match drive_type_of_letter(path) {
        None | Some(DRIVE_REMOTE) => return remote,
        Some(_) => {}
    }
    let Some(mount) = mount_point(path) else {
        return VolumeFacts {
            remote: false,
            drive_type: 0,
            bus: None,
            removable_media: false,
        };
    };
    // SAFETY: mount is NUL-terminated.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(mount.as_ptr())) };
    if drive_type == DRIVE_REMOTE {
        return remote;
    }
    let mut out = [0u64; 128];
    let desc = query_volume_device(&mount, StorageDeviceProperty, &mut out)
        .filter(|&n| n >= size_of::<STORAGE_DEVICE_DESCRIPTOR>())
        // SAFETY: `out` is aligned and holds at least the fixed part of the descriptor,
        // plain data that the device filled.
        .map(|_| unsafe { &*out.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() });
    VolumeFacts {
        remote: false,
        drive_type,
        bus: desc.map(|d| d.BusType.0),
        removable_media: desc.is_some_and(|d| d.RemovableMedia != 0),
    }
}

#[cfg(not(windows))]
pub fn volume_facts(_path: &WPath) -> VolumeFacts {
    VolumeFacts {
        remote: false,
        drive_type: 0,
        bus: None,
        removable_media: false,
    }
}

/// Whether a file with attributes `attrs` on a volume like `facts` can be memory-mapped
/// without risking the process: reading a mapped page that cannot be fetched raises
/// `EXCEPTION_IN_PAGE_ERROR`, which ends the process. Only internal fixed disks qualify;
/// network shares, removable and external (USB, SD, FireWire, iSCSI, Fibre Channel,
/// file-backed virtual) disks and cloud placeholders, which fetch data on access, do not.
pub fn may_map(facts: &VolumeFacts, attrs: u32) -> bool {
    // STORAGE_BUS_TYPE values of disks that stay inside the machine.
    const INTERNAL_BUSES: [i32; 10] = [
        1,  // SCSI (also Hyper-V's synthetic disks)
        3,  // ATA
        8,  // RAID
        10, // SAS
        11, // SATA
        14, // virtual (storport miniports of virtual machines)
        16, // Storage Spaces
        17, // NVMe
        18, // storage-class memory
        19, // UFS (built-in flash)
    ];
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    !facts.remote
        && facts.drive_type == DRIVE_FIXED
        && !facts.removable_media
        && facts.bus.is_some_and(|b| INTERNAL_BUSES.contains(&b))
        && attrs & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) == 0
}

/// True if any of `roots` is on a spinning disk.
pub fn any_on_hdd(roots: &[WPath]) -> bool {
    roots.iter().any(|r| has_seek_penalty(r) == Some(true))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const BUS_SATA: i32 = 11;
    const BUS_NVME: i32 = 17;
    const BUS_USB: i32 = 7;
    const BUS_SD: i32 = 12;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

    fn internal(bus: i32) -> VolumeFacts {
        VolumeFacts {
            remote: false,
            drive_type: DRIVE_FIXED,
            bus: Some(bus),
            removable_media: false,
        }
    }

    #[test]
    fn maps_only_from_internal_fixed_disks() {
        assert!(may_map(&internal(BUS_SATA), 0x20));
        assert!(may_map(&internal(BUS_NVME), 0));
        // An external USB disk says "fixed"; the bus tells.
        assert!(!may_map(&internal(BUS_USB), 0));
        assert!(!may_map(&internal(BUS_SD), 0));
        let unknown_bus = VolumeFacts {
            bus: None,
            ..internal(BUS_SATA)
        };
        assert!(!may_map(&unknown_bus, 0));
        let stick = VolumeFacts {
            drive_type: DRIVE_REMOVABLE,
            ..internal(BUS_USB)
        };
        assert!(!may_map(&stick, 0));
        let hot_swap = VolumeFacts {
            removable_media: true,
            ..internal(BUS_SATA)
        };
        assert!(!may_map(&hot_swap, 0));
        let share = VolumeFacts {
            remote: true,
            drive_type: DRIVE_REMOTE,
            bus: None,
            removable_media: false,
        };
        assert!(!may_map(&share, 0));
    }

    #[test]
    fn never_maps_a_cloud_placeholder() {
        assert!(!may_map(&internal(BUS_NVME), OFFLINE));
        assert!(!may_map(&internal(BUS_NVME), RECALL_ON_DATA_ACCESS));
    }

    #[test]
    fn volume_facts_of_local_and_network_paths() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let local = volume_facts(&WPath::parse(&format!("{sys}\\Windows")).unwrap());
        assert!(!local.remote);
        assert_eq!(local.drive_type, DRIVE_FIXED);
        assert!(local.bus.is_some(), "the system disk answers the query");
        // A UNC path is remote by its form; nothing is asked of the network.
        let unc = volume_facts(&WPath::parse(r"\\localhost\c$\Windows").unwrap());
        assert!(unc.remote);
        assert!(!may_map(&unc, 0));
    }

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
