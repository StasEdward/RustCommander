//! A downloaded release zip: its SHA-256 against the release's `.sha256` file, and the exe
//! taken out of it.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// Largest release zip downloaded, in bytes.
pub const MAX_ZIP: u64 = 64 << 20;
/// Largest exe taken out of it, in bytes.
pub const MAX_EXE: u64 = 64 << 20;

/// The exe in a release zip, at its root.
const EXE_IN_ZIP: &str = "RustCommander.exe";

/// The hash in a `.sha256` file (`<64 hex digits>  <file name>`, as CI writes it, or with
/// `*` before the name as `sha256sum -b` does). The name must be `zip_name`.
pub fn parse_sha256_file(text: &str, zip_name: &str) -> Result<[u8; 32], String> {
    let bad = || format!("The checksum file of {zip_name} is not valid.");
    let line = text.lines().next().ok_or_else(bad)?.trim();
    let (hex, name) = line.split_once(char::is_whitespace).ok_or_else(bad)?;
    let name = name.trim_start();
    let name = name.strip_prefix('*').unwrap_or(name);
    if name != zip_name {
        return Err(format!("The checksum file is for {name}, not {zip_name}."));
    }
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}

/// SHA-256 of a file.
pub fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut f = BufReader::new(File::open(path)?);
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// Writes the zip's `RustCommander.exe` to `dest`. On any failure `dest` does not exist
/// afterwards (it is written as `<dest>.part` and renamed at the end).
pub fn extract_exe(zip: &Path, dest: &Path) -> Result<(), String> {
    extract_with_limit(zip, dest, MAX_EXE)
}

fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

pub(super) fn extract_with_limit(zip: &Path, dest: &Path, max: u64) -> Result<(), String> {
    let part = part_path(dest);
    let result = (|| -> Result<(), String> {
        let file = File::open(zip).map_err(|e| format!("The download cannot be read: {e}"))?;
        let mut archive = zip::ZipArchive::new(BufReader::new(file))
            .map_err(|e| format!("The download is not a valid zip: {e}"))?;
        let mut entry = archive
            .by_name(EXE_IN_ZIP)
            .map_err(|_| format!("The download has no {EXE_IN_ZIP}."))?;
        if entry.size() > max {
            return Err(format!("{EXE_IN_ZIP} in the download is too large."));
        }
        let mut out = File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        // The declared size may lie: never read past the limit.
        let copied = io::copy(&mut (&mut entry).take(max + 1), &mut out)
            .map_err(|e| format!("{EXE_IN_ZIP} cannot be unpacked: {e}"))?;
        if copied > max {
            return Err(format!("{EXE_IN_ZIP} in the download is too large."));
        }
        out.flush()
            .and_then(|()| out.sync_all())
            .map_err(|e| format!("{}: {e}", part.display()))?;
        drop(out);
        std::fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(dest);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::index::tests::TempDir;
    use std::io::Write;

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, data) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }

    const HEX: &str = "bae99030e90ca4c138b56f9267f5db1f294a5737cb15467fe5538755ecef72a4";

    #[test]
    fn hash_file_is_read_for_its_zip() {
        let h = parse_sha256_file(&format!("{HEX}  A.zip\r\n"), "A.zip").unwrap();
        assert_eq!(h[0], 0xba);
        assert_eq!(h[31], 0xa4);
        let upper = HEX.to_uppercase();
        assert_eq!(
            parse_sha256_file(&format!("{upper} *A.zip"), "A.zip").unwrap(),
            h
        );
        assert!(parse_sha256_file(&format!("{}  A.zip", &HEX[..60]), "A.zip").is_err());
        assert!(parse_sha256_file(&format!("{}zz  A.zip", &HEX[..62]), "A.zip").is_err());
        assert!(parse_sha256_file("", "A.zip").is_err());
    }

    #[test]
    fn hash_file_for_another_zip_is_rejected() {
        assert!(parse_sha256_file(&format!("{HEX}  B.zip"), "A.zip").is_err());
    }

    #[test]
    fn files_are_hashed() {
        let t = TempDir::new("upd-hash");
        let f = t.file("abc");
        std::fs::write(&f, b"abc").unwrap();
        let h = sha256_file(&f).unwrap();
        // SHA-256("abc")
        assert_eq!(h[..4], [0xba, 0x78, 0x16, 0xbf]);
    }

    #[test]
    fn the_exe_is_taken_out_of_the_zip() {
        let t = TempDir::new("upd-extract");
        let zip = t.file("r.zip");
        make_zip(
            &zip,
            &[
                ("README.md", b"readme"),
                ("RustCommander.exe", b"MZ-new-exe"),
                ("LICENSE", b"mit"),
            ],
        );
        let dest = t.file("RustCommander.new-1.exe");
        extract_exe(&zip, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"MZ-new-exe");
        assert!(!t.file("RustCommander.new-1.exe.part").exists());
    }

    #[test]
    fn a_failed_extraction_leaves_nothing() {
        let t = TempDir::new("upd-extract-fail");
        let dest = t.file("rc.new-1.exe");
        let part = t.file("rc.new-1.exe.part");
        // (a) no exe in the zip (one in a sub-folder does not count)
        let zip = t.file("a.zip");
        make_zip(
            &zip,
            &[("README.md", b"r"), ("sub/RustCommander.exe", b"MZ")],
        );
        assert!(extract_exe(&zip, &dest).is_err());
        assert!(!dest.exists() && !part.exists());
        // (b) not a zip
        let zip = t.file("b.zip");
        std::fs::write(&zip, b"<html>not found</html>").unwrap();
        assert!(extract_exe(&zip, &dest).is_err());
        assert!(!dest.exists() && !part.exists());
        // (c) an exe larger than the limit
        let zip = t.file("c.zip");
        make_zip(&zip, &[("RustCommander.exe", &[b'M'; 20])]);
        assert!(extract_with_limit(&zip, &dest, 10).is_err());
        assert!(!dest.exists() && !part.exists());
        assert!(extract_with_limit(&zip, &dest, 20).is_ok());
    }
}
