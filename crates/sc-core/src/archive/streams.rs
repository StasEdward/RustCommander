//! The byte stream of a tar inside its compressed file. Reading goes through every stream
//! of the file: `pbzip2` and others write one tar as several gzip, bzip2 or xz streams, one
//! after another, and a reader that stops after the first loses the rest.

use super::tar_raw::Skip;
use super::{Format, PASS_BUFFER};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The longest signature of a stream (xz).
const MAGIC: usize = 6;

/// The file, with the few bytes looked at between streams put back in front of the rest,
/// and a count of the bytes taken from it.
struct Source {
    file: BufReader<File>,
    /// Looked-at bytes not taken yet: `peeked[at..len]`.
    peeked: [u8; MAGIC],
    at: usize,
    len: usize,
    taken: Arc<AtomicU64>,
}

impl Source {
    /// Skips zeros, then looks at the next bytes: fewer than `MAGIC` only at the end.
    fn peek_after_zeros(&mut self) -> std::io::Result<&[u8]> {
        loop {
            let buf = self.fill_buf()?;
            let zeros = buf.iter().take_while(|&&b| b == 0).count();
            let (all, empty) = (zeros == buf.len(), buf.is_empty());
            self.consume(zeros);
            if empty || !all {
                break;
            }
        }
        let mut head = [0u8; MAGIC];
        let mut n = 0;
        while n < MAGIC {
            match self.read(&mut head[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.taken.fetch_sub(n as u64, Ordering::Relaxed);
        (self.peeked, self.at, self.len) = (head, 0, n);
        Ok(&self.peeked[..n])
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.len {
            let n = self.file.read(buf)?;
            self.taken.fetch_add(n as u64, Ordering::Relaxed);
            return Ok(n);
        }
        let n = buf.len().min(self.len - self.at);
        buf[..n].copy_from_slice(&self.peeked[self.at..self.at + n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Source {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.at < self.len {
            return Ok(&self.peeked[self.at..self.len]);
        }
        self.file.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.taken.fetch_add(n as u64, Ordering::Relaxed);
        if self.at < self.len {
            self.at += n;
        } else {
            self.file.consume(n);
        }
    }
}

enum Decoder {
    Plain(Source),
    Gz(Box<flate2::bufread::GzDecoder<Source>>),
    Bz2(bzip2::bufread::BzDecoder<Source>),
    Xz(Box<lzma_rust2::XzReader<Source>>),
}

impl Decoder {
    fn new(src: Source, format: Format) -> Decoder {
        match format {
            Format::TarGz => Decoder::Gz(Box::new(flate2::bufread::GzDecoder::new(src))),
            Format::TarBz2 => Decoder::Bz2(bzip2::bufread::BzDecoder::new(src)),
            Format::TarXz => Decoder::Xz(Box::new(lzma_rust2::XzReader::new(src, false))),
            _ => Decoder::Plain(src),
        }
    }

    fn into_source(self) -> Source {
        match self {
            Decoder::Plain(s) => s,
            Decoder::Gz(d) => d.into_inner(),
            Decoder::Bz2(d) => d.into_inner(),
            Decoder::Xz(d) => d.into_inner(),
        }
    }
}

impl Read for Decoder {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Decoder::Plain(s) => s.read(buf),
            Decoder::Gz(d) => d.read(buf),
            Decoder::Bz2(d) => d.read(buf),
            Decoder::Xz(d) => d.read(buf),
        }
    }
}

fn starts_stream(head: &[u8], format: Format) -> bool {
    match format {
        Format::TarGz => head.starts_with(&[0x1F, 0x8B]),
        Format::TarBz2 => {
            head.starts_with(b"BZh") && head.get(3).is_some_and(|b| (b'1'..=b'9').contains(b))
        }
        Format::TarXz => head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]),
        _ => false,
    }
}

/// The decompressed bytes of a tar file, all its streams in a row. A damaged stream is an
/// error. Zeros between and after the streams are padding; anything else after the last
/// stream ends the input and is told by `trailing`.
pub(crate) struct Input {
    /// None once the input ended.
    decoder: Option<Decoder>,
    format: Format,
    trailing: bool,
    /// Of the file.
    len: u64,
    taken: Arc<AtomicU64>,
}

impl Input {
    /// `file` from where it stands, for one of the tar formats.
    pub(crate) fn open(file: File, format: Format) -> Input {
        let taken = Arc::new(AtomicU64::new(0));
        let len = file.metadata().map_or(u64::MAX, |m| m.len());
        let src = Source {
            file: BufReader::with_capacity(PASS_BUFFER, file),
            peeked: [0; MAGIC],
            at: 0,
            len: 0,
            taken: taken.clone(),
        };
        // A file of no bytes is an empty tar, compressed or not (see `detect_empty_tar`).
        let empty = len == 0 && format != Format::Tar;
        Input {
            decoder: (!empty).then(|| Decoder::new(src, format)),
            len,
            format,
            trailing: false,
            taken,
        }
    }

    /// The input was read to its end and something other than zeros follows it.
    pub(crate) fn trailing(&self) -> bool {
        self.trailing
    }

    /// How many bytes of the file were used so far.
    pub(crate) fn taken(&self) -> u64 {
        self.taken.load(Ordering::Relaxed)
    }
}

impl Skip for Input {
    /// A plain tar is not read where nobody looks. Past the end of the file it is: the
    /// read then finds the damage.
    fn skip(&mut self, n: u64) -> std::io::Result<bool> {
        let left = self.len.saturating_sub(self.taken());
        let Some(Decoder::Plain(s)) = &mut self.decoder else {
            return Ok(false);
        };
        let (Ok(delta), true) = (i64::try_from(n), n <= left) else {
            return Ok(false);
        };
        s.file.seek_relative(delta)?;
        self.taken.fetch_add(n, Ordering::Relaxed);
        Ok(true)
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while let Some(d) = self.decoder.as_mut() {
            let n = d.read(buf)?;
            if n > 0 || matches!(d, Decoder::Plain(_)) {
                return Ok(n);
            }
            let Some(d) = self.decoder.take() else { break };
            let mut src = d.into_source();
            let head = src.peek_after_zeros()?;
            if starts_stream(head, self.format) {
                self.decoder = Some(Decoder::new(src, self.format));
            } else {
                self.trailing = !head.is_empty();
            }
        }
        Ok(0)
    }
}

/// Threads and block size of an xz made with several threads: more threads win little and
/// each needs its own block and dictionary in memory (docs/metrics.md).
pub(crate) const XZ_THREADS: u32 = 4;
/// The dictionary of the levels used, the least a block can be. Once all data is handed over the
/// compressor cannot be stopped before the blocks it holds are done, so a Cancel waits for them.
pub(crate) const XZ_BLOCK: u64 = 8 << 20;

/// The compressor of a tar being written.
pub(crate) enum Output {
    Plain(BufWriter<File>),
    Gz(flate2::write::GzEncoder<BufWriter<File>>),
    Bz2(bzip2::write::BzEncoder<BufWriter<File>>),
    Xz(Box<lzma_rust2::XzWriter<BufWriter<File>>>),
    XzMt(Box<lzma_rust2::XzWriterMt<BufWriter<File>>>),
}

impl Output {
    /// Compresses into `file` as `format` at `level`; None writes a plain tar. `threads`
    /// matters to xz only.
    pub(crate) fn new(
        file: BufWriter<File>,
        format: Format,
        level: Option<u32>,
        threads: u32,
    ) -> std::io::Result<Output> {
        let Some(level) = level else {
            return Ok(Output::Plain(file));
        };
        Ok(match format {
            Format::TarGz => Output::Gz(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::new(level),
            )),
            Format::TarBz2 => Output::Bz2(bzip2::write::BzEncoder::new(
                file,
                bzip2::Compression::new(level),
            )),
            Format::TarXz => {
                let mut options = lzma_rust2::XzOptions::with_preset(level);
                if threads > 1 {
                    options.set_block_size(std::num::NonZeroU64::new(XZ_BLOCK));
                    Output::XzMt(Box::new(lzma_rust2::XzWriterMt::new(
                        file, options, threads,
                    )?))
                } else {
                    Output::Xz(Box::new(lzma_rust2::XzWriter::new(file, options)?))
                }
            }
            _ => Output::Plain(file),
        })
    }

    /// Ends the compressed stream and gives the file back.
    pub(crate) fn finish(self) -> std::io::Result<BufWriter<File>> {
        match self {
            Output::Plain(w) => Ok(w),
            Output::Gz(w) => w.finish(),
            Output::Bz2(w) => w.finish(),
            Output::Xz(w) => w.finish(),
            Output::XzMt(w) => w.finish(),
        }
    }

    fn inner(&mut self) -> &mut dyn Write {
        match self {
            Output::Plain(w) => w,
            Output::Gz(w) => w,
            Output::Bz2(w) => w,
            Output::Xz(w) => w.as_mut(),
            Output::XzMt(w) => w.as_mut(),
        }
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner().flush()
    }
}

/// The level a bzip2 file was made with, from its first bytes; 9 if they do not say.
pub(crate) fn bzip2_level(head: &[u8]) -> u32 {
    match head {
        [b'B', b'Z', b'h', d @ b'1'..=b'9', ..] => u32::from(d - b'0'),
        _ => 9,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::index::tests::{TempDir, tar_tree};

    pub(crate) const COMPRESSED: [Format; 3] = [Format::TarGz, Format::TarBz2, Format::TarXz];

    /// Tests run at the same time: each call has a folder of its own.
    fn unique_dir() -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        TempDir::new(&format!("streams-{}", NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    /// `data` as one stream of `format`.
    pub(crate) fn packed(data: &[u8], format: Format) -> Vec<u8> {
        let t = unique_dir();
        let p = t.file("x");
        let file = BufWriter::new(File::create(&p).unwrap());
        let mut out = Output::new(file, format, Some(6), 1).unwrap();
        out.write_all(data).unwrap();
        out.finish().unwrap().flush().unwrap();
        std::fs::read(&p).unwrap()
    }

    fn read_all(bytes: &[u8], format: Format) -> (std::io::Result<Vec<u8>>, bool, u64) {
        let t = unique_dir();
        let p = t.file("x");
        std::fs::write(&p, bytes).unwrap();
        let mut input = Input::open(File::open(&p).unwrap(), format);
        let mut v = Vec::new();
        let r = input.read_to_end(&mut v).map(|_| v);
        (r, input.trailing(), input.taken())
    }

    #[test]
    fn reads_every_stream() {
        let tar = tar_tree();
        for f in COMPRESSED {
            let mut file = packed(&tar[..700], f);
            file.extend(packed(&tar[700..], f));
            let (got, trailing, taken) = read_all(&file, f);
            assert_eq!(got.unwrap(), tar, "{f:?}");
            assert!(!trailing, "{f:?}");
            assert_eq!(taken, file.len() as u64, "{f:?}");
        }
    }

    #[test]
    fn zero_padding_is_not_trailing() {
        let tar = tar_tree();
        for f in COMPRESSED {
            let mut file = packed(&tar[..700], f);
            file.extend([0; 8]);
            file.extend(packed(&tar[700..], f));
            file.extend([0; 8]);
            let (got, trailing, _) = read_all(&file, f);
            assert_eq!(got.unwrap(), tar, "{f:?}");
            assert!(!trailing, "{f:?}");
        }
    }

    #[test]
    fn garbage_after_the_stream_is_trailing() {
        let tar = tar_tree();
        for f in COMPRESSED {
            for junk in [&b"junk"[..], b"longer junk", b"\0\0j"] {
                let mut file = packed(&tar, f);
                file.extend(junk);
                let (got, trailing, _) = read_all(&file, f);
                assert_eq!(got.unwrap(), tar, "{f:?}");
                assert!(trailing, "{f:?} {junk:?}");
            }
        }
    }

    #[test]
    fn a_cut_second_stream_is_an_error() {
        let tar = tar_tree();
        for f in COMPRESSED {
            let mut file = packed(&tar[..700], f);
            file.extend(packed(&tar[700..], f));
            file.truncate(file.len() - 10);
            assert!(read_all(&file, f).0.is_err(), "{f:?}");
        }
    }

    #[test]
    fn several_threads_write_the_same_contents() {
        let data: Vec<u8> = (0..60u32 << 20 >> 2)
            .flat_map(|i| (i / 1000).to_le_bytes())
            .collect();
        let t = TempDir::new("streams-mt");
        let p = t.file("x");
        let file = BufWriter::new(File::create(&p).unwrap());
        // Preset 1: only the threads and blocks matter here.
        let mut out = Output::new(file, Format::TarXz, Some(1), XZ_THREADS).unwrap();
        out.write_all(&data).unwrap();
        out.finish().unwrap().flush().unwrap();
        let mut v = Vec::new();
        Input::open(File::open(&p).unwrap(), Format::TarXz)
            .read_to_end(&mut v)
            .unwrap();
        assert!(v == data);
    }

    #[test]
    fn bzip2_level_comes_from_the_header() {
        assert_eq!(bzip2_level(b"BZh1...."), 1);
        assert_eq!(bzip2_level(b"BZh9"), 9);
        assert_eq!(bzip2_level(b"BZh0"), 9);
        assert_eq!(bzip2_level(b""), 9);
    }
}
