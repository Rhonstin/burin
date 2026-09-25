//! HTTP(S) image input.
//!
//! When the server honours `Range` requests the input is seekable: probing
//! can read metadata at the end of the file (xz index, zip directory, gzip
//! trailer) and a dropped connection resumes where it stopped. Otherwise it
//! degrades to a forward-only stream.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use ureq::http::{HeaderMap, StatusCode, header};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, BodyReader, ResponseExt};

use crate::{Error, Result};

const MAX_RETRIES: u32 = 5;

pub struct HttpInput {
    agent: Agent,
    url: String,
    position: u64,
    len: Option<u64>,
    seekable: bool,
    body: Option<BodyReader<'static>>,
    /// File name suggested by the server or the URL path.
    pub name: String,
}

pub fn validate_url(url: &str) -> Result<()> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Ok(())
    } else {
        Err(Error::Validation("only http:// and https:// URLs are supported".into()))
    }
}

fn agent() -> Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .user_agent(concat!("burin/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

impl HttpInput {
    pub fn open(url: &str) -> Result<Self> {
        validate_url(url)?;
        let agent = agent();
        let response = agent
            .get(url)
            .header(header::RANGE, "bytes=0-")
            .call()
            .map_err(|e| http_error(url, e))?;
        let status = response.status();
        let headers = response.headers().clone();
        let (seekable, len) = match status {
            StatusCode::PARTIAL_CONTENT => (true, content_range_total(&headers)),
            StatusCode::OK => (false, content_length(&headers)),
            s => return Err(Error::Validation(format!("{url}: server answered {s}"))),
        };
        // After redirects: gives a better file name and skips the hop later.
        let final_url = response.get_uri().to_string();
        let name = disposition_name(&headers).unwrap_or_else(|| url_name(&final_url));
        Ok(Self {
            agent,
            url: final_url,
            position: 0,
            len,
            seekable,
            body: Some(response.into_body().into_reader()),
            name,
        })
    }

    pub fn content_length(&self) -> Option<u64> {
        self.len
    }

    pub fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn request_from(&mut self, offset: u64) -> io::Result<()> {
        let response = self
            .agent
            .get(&self.url)
            .header(header::RANGE, format!("bytes={offset}-"))
            .call()
            .map_err(io::Error::other)?;
        match response.status() {
            StatusCode::PARTIAL_CONTENT => {}
            // Only acceptable when asking for the whole file anyway.
            StatusCode::OK if offset == 0 => {}
            s => return Err(io::Error::other(format!("server answered {s} to a range request"))),
        }
        self.body = Some(response.into_body().into_reader());
        Ok(())
    }

    fn at_end(&self) -> bool {
        self.len.is_some_and(|len| self.position >= len)
    }
}

impl Read for HttpInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.at_end() {
            return Ok(0);
        }
        let mut attempt = 0;
        loop {
            if self.body.is_none() {
                self.request_from(self.position)?;
            }
            let outcome = self.body.as_mut().unwrap().read(buf);
            let error = match outcome {
                Ok(n) if n > 0 => {
                    self.position += n as u64;
                    return Ok(n);
                }
                Ok(_) if self.len.is_none() => return Ok(0),
                Ok(_) => io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed early"),
                Err(e) => e,
            };
            // Resume from the current offset if the server lets us.
            if !self.seekable || attempt >= MAX_RETRIES {
                return Err(io::Error::new(
                    error.kind(),
                    format!("download failed at byte {}: {error}", self.position),
                ));
            }
            attempt += 1;
            self.body = None;
            std::thread::sleep(Duration::from_secs(1 << attempt.min(4)));
        }
    }
}

impl Seek for HttpInput {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.position.checked_add_signed(d),
            SeekFrom::End(d) => match self.len {
                Some(len) => len.checked_add_signed(d),
                None => return Err(io::Error::new(io::ErrorKind::Unsupported, "unknown length")),
            },
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;

        if target == self.position {
            return Ok(target);
        }
        if self.seekable {
            // Reconnect lazily at the new offset on the next read.
            self.body = None;
            self.position = target;
        } else if target > self.position {
            let skip = target - self.position;
            let skipped = io::copy(&mut self.by_ref().take(skip), &mut io::sink())?;
            if skipped < skip {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "seek past end"));
            }
        } else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the server does not support seeking"));
        }
        Ok(target)
    }
}

fn http_error(url: &str, e: ureq::Error) -> Error {
    Error::Validation(format!("cannot download {url}: {e}"))
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    header_str(headers, header::CONTENT_LENGTH)?.trim().parse().ok()
}

/// `Content-Range: bytes 0-99/1234` -> 1234.
fn content_range_total(headers: &HeaderMap) -> Option<u64> {
    header_str(headers, header::CONTENT_RANGE)?.rsplit('/').next()?.trim().parse().ok()
}

fn disposition_name(headers: &HeaderMap) -> Option<String> {
    let value = header_str(headers, header::CONTENT_DISPOSITION)?;
    let part = value.split(';').map(str::trim).find(|p| p.starts_with("filename="))?;
    let name = part["filename=".len()..].trim_matches('"');
    sanitize(name)
}

fn url_name(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let after_scheme = without_query.split_once("://").map_or(without_query, |(_, rest)| rest);
    // Drop the host so "https://example.org/" doesn't become "example.org".
    let path = after_scheme.split_once('/').map_or("", |(_, path)| path);
    path.rsplit('/')
        .find(|s| !s.is_empty())
        .and_then(|s| sanitize(&percent_decode(s)))
        .unwrap_or_else(|| "download".to_owned())
}

fn sanitize(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_urls() {
        assert_eq!(url_name("https://x.org/a/ubuntu%2022.iso?x=1"), "ubuntu 22.iso");
        assert_eq!(url_name("https://x.org/"), "download");
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("HTTPS://x.org/a.img").is_ok());
    }
}
