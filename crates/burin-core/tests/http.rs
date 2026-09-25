//! Flashing from URLs served by a tiny local HTTP server.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use common::*;
use burin_core::source::{self, Compression, Origin, SourceKind};
use burin_core::writer::{self, FlashOptions};

#[derive(Clone, Copy)]
struct Mode {
    ranges: bool,
    /// Cut the response to the request with this index after 1 MB of body.
    drop_request: Option<usize>,
}

const RANGES: Mode = Mode { ranges: true, drop_request: None };
const STREAM: Mode = Mode { ranges: false, drop_request: None };
const CUT_AT: usize = 1_000_000;

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
}

/// Serves `data` at every path.
fn serve(data: Vec<u8>, mode: Mode) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let data = Arc::new(data);
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let data = data.clone();
            thread::spawn(move || handle(stream, &data, mode, mode.drop_request == Some(index)));
        }
    });
    Server { url: format!("http://{addr}"), requests }
}

fn handle(mut stream: TcpStream, data: &[u8], mode: Mode, cut: bool) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut range_start = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
            range_start = v.trim().trim_end_matches('-').parse::<usize>().ok();
        }
    }
    if request_line.contains("/missing") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let len = data.len();
    let (head, body) = match range_start.filter(|_| mode.ranges) {
        Some(start) => (
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{len}\r\nContent-Length: {}\r\n",
                len - 1,
                len - start
            ),
            &data[start..],
        ),
        None => (format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n"), data),
    };
    let _ = stream.write_all(format!("{head}Connection: close\r\n\r\n").as_bytes());
    let body = if cut { &body[..CUT_AT.min(body.len())] } else { body };
    let _ = stream.write_all(body);
}

fn flash_url(url: &str, dir: &Path) -> Result<std::path::PathBuf, String> {
    let target = make_target(dir, "disk");
    let result = writer::flash(
        source::open(Origin::Url(url)).map_err(|e| e.to_string())?,
        &[file_drive(&target)],
        &FlashOptions { unmount: false, chunk_size: 1 << 20, ..Default::default() },
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .map_err(|e| e.to_string())?;
    if !result.failed.is_empty() {
        return Err(format!("{:?}", result.failed));
    }
    Ok(target)
}

fn check_all_formats(mode: Mode) {
    let data = image_bytes();
    for compression in ALL_FORMATS {
        let dir = scratch();
        let file = write_image(dir.path(), compression, &data);
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        let url = format!("{}/images/{name}?token=abc", serve(std::fs::read(&file).unwrap(), mode).url);

        let info = source::inspect(Origin::Url(&url)).unwrap();
        assert_eq!(info.kind, SourceKind::Url);
        assert_eq!(info.name, name);
        assert_eq!(info.compression, compression, "{compression:?}");
        let exact = match compression {
            Compression::None | Compression::Zip => true,
            // The xz index is only reachable with range requests.
            Compression::Xz => mode.ranges,
            _ => false,
        };
        if exact {
            assert_eq!(info.size, Some(IMAGE_LEN as u64), "{compression:?}");
            assert!(!info.is_size_estimated, "{compression:?}");
        }

        let target = flash_url(&url, dir.path()).unwrap_or_else(|e| panic!("{compression:?}: {e}"));
        assert_flashed(&target, &data);
    }
}

#[test]
fn flashes_every_format_with_range_requests() {
    check_all_formats(RANGES);
}

#[test]
fn flashes_every_format_from_a_plain_stream() {
    check_all_formats(STREAM);
}

/// Index of the request that carries the image data when flashing: `open`
/// first makes the probe's requests, then one more for the data stream.
fn data_request_index(file: &Path, ranges: bool) -> usize {
    let server = serve(std::fs::read(file).unwrap(), Mode { ranges, drop_request: None });
    source::inspect(Origin::Url(&server.url)).unwrap();
    server.requests.load(Ordering::SeqCst)
}

#[test]
fn resumes_after_a_dropped_connection() {
    let data = image_bytes();
    let dir = scratch();
    let file = write_image(dir.path(), Compression::None, &data);
    let mode = Mode { ranges: true, drop_request: Some(data_request_index(&file, true)) };
    let server = serve(std::fs::read(&file).unwrap(), mode);
    let target = flash_url(&server.url, dir.path()).unwrap();
    assert_flashed(&target, &data);
    // The cut connection was followed by a resumed range request.
    assert!(server.requests.load(Ordering::SeqCst) > mode.drop_request.unwrap() + 1);
}

#[test]
fn a_dropped_stream_without_ranges_fails() {
    let data = image_bytes();
    let dir = scratch();
    let file = write_image(dir.path(), Compression::None, &data);
    let mode = Mode { ranges: false, drop_request: Some(data_request_index(&file, false)) };
    let server = serve(std::fs::read(&file).unwrap(), mode);
    let err = flash_url(&server.url, dir.path()).unwrap_err();
    assert!(err.contains("download failed") || err.contains("ended after"), "{err}");
}

#[test]
fn http_errors_are_reported() {
    let url = format!("{}/missing.img", serve(vec![0; 10], RANGES).url);
    let err = source::inspect(Origin::Url(&url)).unwrap_err().to_string();
    assert!(err.contains("404"), "{err}");
    assert!(source::inspect(Origin::Url("ftp://example.org/os.img")).is_err());
}
