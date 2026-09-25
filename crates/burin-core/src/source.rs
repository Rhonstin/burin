//! Image sources: plain and compressed images, from a file or a URL.
//!
//! Decompression is streamed straight into the writer (no temporary files).
//! All decoders are pure Rust, which keeps cross-compilation trivial.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::IoResultExt;
use crate::http::HttpInput;
use crate::{Error, Result};

/// Extensions offered in the file picker (same list as Etcher).
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "bin", "bz2", "dsk", "etch", "gz", "hddimg", "img", "iso", "raw", "rpi-sdimg", "sdcard", "vhd",
    "wic", "xz", "zip", "zst",
];

const READ_BUFFER: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    None,
    Gzip,
    Xz,
    Bzip2,
    Zstd,
    Zip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    File,
    Url,
}

/// Where an image comes from.
#[derive(Debug, Clone, Copy)]
pub enum Origin<'a> {
    File(&'a Path),
    Url(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub kind: SourceKind,
    /// File path or URL.
    pub path: String,
    pub name: String,
    /// Size of the file (or download), when known.
    pub compressed_size: Option<u64>,
    /// Number of bytes that will be written, when known.
    pub size: Option<u64>,
    /// `size` is a guess (e.g. gzip's 32-bit trailer) and may be wrong.
    pub is_size_estimated: bool,
    pub compression: Compression,
    /// Image file inside a zip archive.
    pub entry_name: Option<String>,
}

/// An opened source: a stream of image bytes plus a counter of how many raw
/// (compressed) bytes have been consumed, which drives progress reporting.
pub struct OpenSource {
    pub info: SourceInfo,
    pub reader: Box<dyn Read + Send>,
    pub consumed: Arc<AtomicU64>,
}

pub fn inspect(origin: Origin) -> Result<SourceInfo> {
    Ok(probe(origin)?.0)
}

pub fn open(origin: Origin) -> Result<OpenSource> {
    let (info, zip_entry) = probe(origin)?;
    let consumed = Arc::new(AtomicU64::new(0));
    let (input, _) = open_input(origin)?;
    let counting = CountingReader { inner: input, position: 0, counter: consumed.clone() };

    let reader: Box<dyn Read + Send> = match info.compression {
        Compression::None => Box::new(counting),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(buffered(counting))),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(buffered(counting))),
        Compression::Zstd => Box::new(ZstdReader::new(buffered(counting))?),
        // The multi-threaded decoder seeks between blocks: local files only.
        Compression::Xz if matches!(origin, Origin::File(_)) => {
            let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) as u32;
            Box::new(lzma_rust2::XzReaderMt::new(counting, true, workers)?)
        }
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(buffered(counting), true)),
        Compression::Zip => {
            let entry = zip_entry.expect("zip sources always have an entry");
            let mut counting = counting;
            counting.seek(SeekFrom::Start(entry.data_start))?;
            let data = buffered(counting.take(entry.compressed_size.unwrap_or(u64::MAX)));
            match entry.method {
                0 => Box::new(data),
                8 => Box::new(flate2::read::DeflateDecoder::new(data)),
                12 => Box::new(bzip2::read::BzDecoder::new(data)),
                93 => Box::new(ZstdReader::new(data)?),
                95 => Box::new(lzma_rust2::XzReader::new(data, false)),
                m => return Err(Error::UnsupportedFormat(format!("zip compression method {m}"))),
            }
        }
    };
    Ok(OpenSource { info, reader, consumed })
}

/// Anything the probing and decoding code can read from.
trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

struct InputMeta {
    len: Option<u64>,
    seekable: bool,
    name: String,
}

fn open_input(origin: Origin) -> Result<(Box<dyn Input>, InputMeta)> {
    match origin {
        Origin::File(path) => {
            let mut file = open_file(path)?;
            // Works for regular files and block devices alike.
            let len = file.seek(SeekFrom::End(0))?;
            file.seek(SeekFrom::Start(0))?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            Ok((Box::new(file), InputMeta { len: Some(len), seekable: true, name }))
        }
        Origin::Url(url) => {
            let input = HttpInput::open(url)?;
            let meta = InputMeta { len: input.content_length(), seekable: input.is_seekable(), name: input.name.clone() };
            Ok((Box::new(input), meta))
        }
    }
}

fn buffered<R: Read>(reader: R) -> BufReader<R> {
    BufReader::with_capacity(READ_BUFFER, reader)
}

fn open_file(path: &Path) -> Result<File> {
    File::open(path).context(|| format!("cannot open {}", path.display()))
}

struct ZipEntry {
    data_start: u64,
    /// Unknown for streamed zips that use data descriptors.
    compressed_size: Option<u64>,
    method: u16,
}

const PREFIX_LEN: usize = 4096;

fn probe(origin: Origin) -> Result<(SourceInfo, Option<ZipEntry>)> {
    let (mut input, meta) = open_input(origin)?;
    let mut prefix = vec![0u8; PREFIX_LEN];
    let prefix_len = read_up_to(&mut input, &mut prefix)?;
    prefix.truncate(prefix_len);
    // Metadata stored at the end of the file needs random access.
    let tail = meta.seekable.then_some(meta.len).flatten();

    let mut info = SourceInfo {
        kind: match origin {
            Origin::File(_) => SourceKind::File,
            Origin::Url(_) => SourceKind::Url,
        },
        path: match origin {
            Origin::File(p) => p.display().to_string(),
            Origin::Url(u) => u.to_owned(),
        },
        name: meta.name,
        compressed_size: meta.len,
        size: meta.len,
        is_size_estimated: meta.len.is_none(),
        compression: Compression::None,
        entry_name: None,
    };

    if prefix.starts_with(&[0x1f, 0x8b]) {
        info.compression = Compression::Gzip;
        info.size = match tail {
            Some(len) => gzip_size(&mut input, len)?,
            None => None,
        };
        info.is_size_estimated = true;
    } else if prefix.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        info.compression = Compression::Xz;
        info.size = match tail {
            Some(len) => xz_size(&mut input, len)?,
            None => None,
        };
        info.is_size_estimated = info.size.is_none();
    } else if prefix.starts_with(b"BZh") {
        info.compression = Compression::Bzip2;
        info.size = None;
        info.is_size_estimated = true;
    } else if prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        info.compression = Compression::Zstd;
        info.size = zstd_frame_size(&prefix);
        // Multi-frame files (pzstd, zstd -T) only declare the first frame.
        info.is_size_estimated = true;
    } else if prefix.starts_with(b"PK\x03\x04") {
        info.compression = Compression::Zip;
        let (entry_name, size, entry) = match tail {
            Some(_) => zip_entry(input)?,
            None => zip_streamed_entry(prefix, &mut input)?,
        };
        info.entry_name = Some(entry_name);
        info.is_size_estimated = size.is_none();
        info.size = size;
        return Ok((info, Some(entry)));
    } else if let Some(len) = tail
        && has_dmg_trailer(&mut input, len)?
    {
        return Err(Error::UnsupportedFormat("Apple disk images (.dmg) are not supported yet".into()));
    }
    Ok((info, None))
}

fn read_up_to(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..])? {
            0 => break,
            r => n += r,
        }
    }
    Ok(n)
}

fn read_at(file: &mut dyn Input, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

/// gzip stores the uncompressed size modulo 2^32 in its last four bytes.
fn gzip_size(file: &mut dyn Input, len: u64) -> Result<Option<u64>> {
    if len < 18 {
        return Ok(None);
    }
    let mut isize = [0u8; 4];
    read_at(file, len - 4, &mut isize)?;
    let mut size = u32::from_le_bytes(isize) as u64;
    // Undo the modulo: an image is essentially never smaller than its archive.
    while size < len {
        size += 1 << 32;
    }
    Ok(Some(size))
}

/// Sums the uncompressed sizes recorded in the index of every xz stream,
/// walking backwards from the end of the file. Exact when it succeeds.
fn xz_size(file: &mut dyn Input, len: u64) -> Result<Option<u64>> {
    let mut end = len;
    let mut total: u64 = 0;
    loop {
        // Stream padding: groups of four zero bytes.
        loop {
            if end < 4 {
                return Ok(None);
            }
            let mut pad = [0u8; 4];
            read_at(file, end - 4, &mut pad)?;
            if pad != [0; 4] {
                break;
            }
            end -= 4;
        }
        if end < 24 {
            return Ok(None);
        }
        let mut footer = [0u8; 12];
        read_at(file, end - 12, &mut footer)?;
        if &footer[10..] != b"YZ" {
            return Ok(None);
        }
        let backward = (u32::from_le_bytes(footer[4..8].try_into().unwrap()) as u64 + 1) * 4;
        let Some(index_start) = (end - 12).checked_sub(backward) else { return Ok(None) };
        let mut index = vec![0u8; backward as usize];
        read_at(file, index_start, &mut index)?;
        if index[0] != 0 {
            return Ok(None);
        }
        let mut pos = 1;
        let Some(records) = read_varint(&index, &mut pos) else { return Ok(None) };
        let mut blocks: u64 = 0;
        for _ in 0..records {
            let (Some(unpadded), Some(uncompressed)) =
                (read_varint(&index, &mut pos), read_varint(&index, &mut pos))
            else {
                return Ok(None);
            };
            blocks = blocks.saturating_add(unpadded.div_ceil(4) * 4);
            total = total.saturating_add(uncompressed);
        }
        let Some(stream_start) = index_start.checked_sub(blocks + 12) else { return Ok(None) };
        let mut header = [0u8; 6];
        read_at(file, stream_start, &mut header)?;
        if header != [0xfd, b'7', b'z', b'X', b'Z', 0x00] {
            return Ok(None);
        }
        if stream_start == 0 {
            return Ok(Some(total));
        }
        end = stream_start;
    }
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value: u64 = 0;
    for i in 0..9 {
        let byte = *buf.get(*pos)?;
        *pos += 1;
        value |= ((byte & 0x7f) as u64) << (i * 7);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Frame_Content_Size from the first zstd frame header, if present.
fn zstd_frame_size(header: &[u8]) -> Option<u64> {
    let &descriptor = header.get(4)?;
    let single_segment = descriptor & 0x20 != 0;
    let fcs_len = match descriptor >> 6 {
        0 if single_segment => 1,
        0 => return None,
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let did_len = [0, 1, 2, 4][(descriptor & 0x03) as usize];
    let start = 5 + usize::from(!single_segment) + did_len;
    let bytes = header.get(start..start + fcs_len)?;
    let mut raw = [0u8; 8];
    raw[..fcs_len].copy_from_slice(bytes);
    let value = u64::from_le_bytes(raw);
    Some(if fcs_len == 2 { value + 256 } else { value })
}

/// UDIF images end with a 512-byte "koly" trailer.
fn has_dmg_trailer(file: &mut dyn Input, len: u64) -> Result<bool> {
    if len < 512 {
        return Ok(false);
    }
    let mut magic = [0u8; 4];
    read_at(file, len - 512, &mut magic)?;
    Ok(&magic == b"koly")
}

fn zip_entry(file: Box<dyn Input>) -> Result<(String, Option<u64>, ZipEntry)> {
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| Error::Parse { what: "zip archive", message: e.to_string() })?;

    // Largest file, preferring ones with an image extension.
    let mut best: Option<(bool, u64, usize)> = None;
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(i) else { continue };
        if !entry.is_file() || entry.name().starts_with("__MACOSX/") {
            continue;
        }
        let is_image = Path::new(entry.name())
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| SUPPORTED_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
        let key = (is_image, entry.size(), i);
        if best.is_none_or(|b| (key.0, key.1) > (b.0, b.1)) {
            best = Some(key);
        }
    }
    let (_, _, index) = best.ok_or_else(|| Error::Validation("the zip archive contains no files".into()))?;
    let entry = archive
        .by_index_raw(index)
        .map_err(|e| Error::Parse { what: "zip entry", message: e.to_string() })?;
    if entry.encrypted() {
        return Err(Error::UnsupportedFormat("encrypted zip archives".into()));
    }
    let (name, size, compressed_size, header_start) =
        (entry.name().to_owned(), entry.size(), entry.compressed_size(), entry.header_start());
    drop(entry);

    // Read method and data offset from the local header ourselves, so the
    // result does not depend on which zip crate features are enabled.
    let mut file = archive.into_inner();
    let file = file.as_mut();
    let mut local = [0u8; 30];
    read_at(file, header_start, &mut local)?;
    if &local[..4] != b"PK\x03\x04" {
        return Err(Error::Parse { what: "zip entry", message: "bad local header".into() });
    }
    let method = u16::from_le_bytes([local[8], local[9]]);
    let name_len = u16::from_le_bytes([local[26], local[27]]) as u64;
    let extra_len = u16::from_le_bytes([local[28], local[29]]) as u64;
    let data_start = header_start + 30 + name_len + extra_len;
    if !matches!(method, 0 | 8 | 12 | 93 | 95) {
        return Err(Error::UnsupportedFormat(format!("zip compression method {method}")));
    }
    Ok((name, Some(size), ZipEntry { data_start, compressed_size: Some(compressed_size), method }))
}

/// Streaming fallback for servers that can't seek to the central directory:
/// walk the local file headers from the start, skipping small non-image
/// entries (README files and the like), until the image shows up.
fn zip_streamed_entry(prefix: Vec<u8>, rest: &mut dyn Input) -> Result<(String, Option<u64>, ZipEntry)> {
    /// A non-image entry this big is assumed to be the image anyway.
    const LIKELY_IMAGE: u64 = 64 << 20;
    let bad = |m: &str| Error::Parse { what: "zip entry", message: m.to_owned() };
    let mut reader = io::Cursor::new(prefix).chain(rest);
    let mut offset: u64 = 0;
    let mut best: Option<(String, Option<u64>, ZipEntry)> = None;

    loop {
        let mut local = [0u8; 30];
        if read_up_to(&mut reader, &mut local)? < 30 || &local[..4] != b"PK\x03\x04" {
            break; // central directory (or garbage): no more entries
        }
        let u16_at = |i: usize| u16::from_le_bytes([local[i], local[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(local[i..i + 4].try_into().unwrap());
        let (flags, method) = (u16_at(6), u16_at(8));
        let (name_len, extra_len) = (u16_at(26) as usize, u16_at(28) as usize);
        let mut name = vec![0u8; name_len];
        let mut extra = vec![0u8; extra_len];
        reader.read_exact(&mut name).map_err(|_| bad("truncated file name"))?;
        reader.read_exact(&mut extra).map_err(|_| bad("truncated extra field"))?;
        let name = String::from_utf8_lossy(&name).into_owned();
        let data_start = offset + 30 + (name_len + extra_len) as u64;

        let (mut compressed, mut size) = (u32_at(18) as u64, u32_at(22) as u64);
        if compressed == u32::MAX as u64 || size == u32::MAX as u64 {
            // ZIP64 extended information: uncompressed size, then compressed size.
            let mut i = 0;
            while i + 4 <= extra.len() {
                let id = u16::from_le_bytes([extra[i], extra[i + 1]]);
                let len = u16::from_le_bytes([extra[i + 2], extra[i + 3]]) as usize;
                if id == 1 && len >= 16 && i + 20 <= extra.len() {
                    size = u64::from_le_bytes(extra[i + 4..i + 12].try_into().unwrap());
                    compressed = u64::from_le_bytes(extra[i + 12..i + 20].try_into().unwrap());
                }
                i += 4 + len;
            }
        }
        // Bit 3: sizes live in a data descriptor after the data.
        let sizes_known = flags & 0x08 == 0;
        let is_dir = name.ends_with('/');
        let is_image = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| SUPPORTED_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));

        if !is_dir {
            if flags & 1 != 0 {
                return Err(Error::UnsupportedFormat("encrypted zip archives".into()));
            }
            let entry = ZipEntry { data_start, compressed_size: sizes_known.then_some(compressed), method };
            let candidate = (name.clone(), sizes_known.then_some(size), entry);
            let chosen = is_image || !sizes_known || size >= LIKELY_IMAGE;
            if chosen || best.as_ref().is_none_or(|b| b.1.unwrap_or(0) < size) {
                best = Some(candidate);
            }
            if chosen {
                break;
            }
        }
        if !sizes_known {
            break; // can't find where the next header starts
        }
        let skipped = io::copy(&mut reader.by_ref().take(compressed), &mut io::sink())?;
        if skipped < compressed {
            break;
        }
        offset = data_start + compressed;
    }

    let (name, size, entry) = best.ok_or_else(|| Error::Validation("the zip archive contains no files".into()))?;
    if entry.compressed_size.is_none() && entry.method == 0 {
        return Err(Error::UnsupportedFormat(
            "streamed zip entries without sizes (the server does not support seeking)".into(),
        ));
    }
    if !matches!(entry.method, 0 | 8 | 12 | 93 | 95) {
        return Err(Error::UnsupportedFormat(format!("zip compression method {}", entry.method)));
    }
    Ok((name, size, entry))
}

/// Counts bytes read from the underlying file, for progress reporting.
struct CountingReader<R> {
    inner: R,
    position: u64,
    counter: Arc<AtomicU64>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position += n as u64;
        self.counter.fetch_max(self.position, Ordering::Relaxed);
        Ok(n)
    }
}

impl<R: Seek> Seek for CountingReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.position = self.inner.seek(pos)?;
        Ok(self.position)
    }
}

/// Streaming zstd decoder that continues across concatenated frames.
struct ZstdReader<R: Read> {
    decoder: Option<ruzstd::decoding::StreamingDecoder<BufReader<R>, ruzstd::decoding::FrameDecoder>>,
}

impl<R: Read> ZstdReader<R> {
    fn new(source: BufReader<R>) -> Result<Self> {
        let decoder = ruzstd::decoding::StreamingDecoder::new(source)
            .map_err(|e| Error::Parse { what: "zstd frame", message: e.to_string() })?;
        Ok(Self { decoder: Some(decoder) })
    }
}

impl<R: Read> Read for ZstdReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::io::BufRead;
        loop {
            let Some(decoder) = self.decoder.as_mut() else { return Ok(0) };
            let n = decoder.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            let mut source = self.decoder.take().unwrap().into_inner();
            if source.fill_buf()?.is_empty() {
                return Ok(0);
            }
            let next = ruzstd::decoding::StreamingDecoder::new(source)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            self.decoder = Some(next);
        }
    }
}
