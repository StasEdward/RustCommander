//! One directory entry as delivered by the listing worker.

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_ARCHIVE: u32 = 0x20;
pub const ATTR_REPARSE_POINT: u32 = 0x400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// File name in UTF-16, no NUL.
    pub name: Box<[u16]>,
    /// Index where the extension starts (after the dot), or `name.len()` if none.
    /// Always `name.len()` for directories.
    pub ext_start: u16,
    pub size: u64,
    /// FILETIME as a 64-bit value (100 ns ticks since 1601-01-01 UTC).
    pub mtime: u64,
    pub attrs: u32,
    /// Reparse tag when `attrs` has the reparse-point bit (0 otherwise).
    pub reparse_tag: u32,
}

impl Entry {
    pub fn new(name: &[u16], size: u64, mtime: u64, attrs: u32) -> Self {
        let is_dir = attrs & ATTR_DIRECTORY != 0;
        let ext_start = if is_dir {
            name.len()
        } else {
            // A leading dot (".gitignore") is part of the name, not an extension.
            // Search results fed to a panel carry relative names ("sub.d\file"): only
            // the last component can have an extension.
            let leaf = name
                .iter()
                .rposition(|&c| c == b'\\' as u16)
                .map_or(0, |p| p + 1);
            match name[leaf..].iter().rposition(|&c| c == b'.' as u16) {
                Some(0) | None => name.len(),
                Some(p) => leaf + p + 1,
            }
        };
        Self {
            name: name.into(),
            ext_start: ext_start.min(u16::MAX as usize) as u16,
            size,
            mtime,
            attrs,
            reparse_tag: 0,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    /// A link to another place (symbolic link, junction, mount point): following it can
    /// loop or leave the volume. Other reparse points (OneDrive and other cloud files,
    /// dedup, WSL files) are ordinary folders and files.
    pub fn is_link(&self) -> bool {
        // IsReparseTagNameSurrogate: bit 29 of the tag.
        self.attrs & ATTR_REPARSE_POINT != 0 && self.reparse_tag & 0x2000_0000 != 0
    }

    pub fn is_hidden(&self) -> bool {
        self.attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0
    }

    /// Name without the extension and its dot (whole name for directories).
    pub fn stem(&self) -> &[u16] {
        let e = self.ext_start as usize;
        if e >= self.name.len() {
            &self.name
        } else {
            &self.name[..e - 1]
        }
    }

    pub fn ext(&self) -> &[u16] {
        let e = self.ext_start as usize;
        if e >= self.name.len() {
            &[]
        } else {
            &self.name[e..]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn stem_and_ext() {
        let e = Entry::new(&w("report.final.pdf"), 1, 0, 0);
        assert_eq!(e.stem(), w("report.final").as_slice());
        assert_eq!(e.ext(), w("pdf").as_slice());
        let e = Entry::new(&w(".gitignore"), 1, 0, 0);
        assert_eq!(e.stem(), w(".gitignore").as_slice());
        assert!(e.ext().is_empty());
        let e = Entry::new(&w("noext"), 1, 0, 0);
        assert!(e.ext().is_empty());
        let e = Entry::new(&w("trailing."), 1, 0, 0);
        assert_eq!(e.stem(), w("trailing.").as_slice());
        assert!(e.ext().is_empty());
        let e = Entry::new(&w("dir.with.dots"), 0, 0, ATTR_DIRECTORY);
        assert_eq!(e.stem(), w("dir.with.dots").as_slice());
        assert!(e.ext().is_empty());
        // Relative names from a search feed.
        let e = Entry::new(&w(r"sub.d\file"), 1, 0, 0);
        assert!(e.ext().is_empty());
        let e = Entry::new(&w(r"a.b\c\x.tar.gz"), 1, 0, 0);
        assert_eq!(e.ext(), w("gz").as_slice());
        let e = Entry::new(&w(r"sub\.env"), 1, 0, 0);
        assert!(e.ext().is_empty());
        // Links vs other reparse points.
        let mut e = Entry::new(&w("j"), 0, 0, ATTR_DIRECTORY | ATTR_REPARSE_POINT);
        e.reparse_tag = 0xA000_0003; // IO_REPARSE_TAG_MOUNT_POINT (junction)
        assert!(e.is_link());
        e.reparse_tag = 0x9000_601A; // IO_REPARSE_TAG_CLOUD_6 (OneDrive)
        assert!(!e.is_link());
    }
}
