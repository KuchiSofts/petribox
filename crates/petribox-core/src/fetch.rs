//! Downloads that are checked against a known checksum before they are used.
//!
//! This is the only code in the workspace that opens a network connection.

use crate::{Error, Result};
use sha2::{Digest as _, Sha256, Sha512};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Sent as the `User-Agent`. It is all a server learns about this program.
const CLIENT_NAME: &str = "petri";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
/// A download may take as long as it needs, but may not stand still this long.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK: usize = 64 * 1024;
/// `fetch_text` is for checksum lists. A larger file is not one.
const TEXT_LIMIT: u64 = 1024 * 1024;

/// An expected checksum as hex text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Digest {
    Sha256(String),
    Sha512(String),
}

impl Digest {
    fn hasher(&self) -> Hasher {
        match self {
            Digest::Sha256(_) => Hasher::Sha256(Sha256::new()),
            Digest::Sha512(_) => Hasher::Sha512(Sha512::new()),
        }
    }

    fn matches(&self, actual_hex: &str) -> bool {
        let (Digest::Sha256(expected) | Digest::Sha512(expected)) = self;
        expected.eq_ignore_ascii_case(actual_hex)
    }
}

enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(hasher) => hasher.update(data),
            Hasher::Sha512(hasher) => hasher.update(data),
        }
    }

    /// The checksum as lowercase hex.
    fn finish(self) -> String {
        match self {
            Hasher::Sha256(hasher) => hex(hasher.finalize().as_slice()),
            Hasher::Sha512(hasher) => hex(hasher.finalize().as_slice()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A download that starts on HTTPS may not be redirected to plain HTTP.
fn https_only(url: &str) -> bool {
    const SCHEME: &str = "https://";
    url.get(..SCHEME.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(SCHEME))
}

fn agent(url: &str) -> ureq::Agent {
    agent_as(url, CLIENT_NAME)
}

/// `client` is the whole user agent: a program name and version, nothing
/// about the user or the PC.
fn agent_as(url: &str, client: &str) -> ureq::Agent {
    // The operating system's own TLS code and certificate store.
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .user_agent(client)
        .https_only(https_only(url))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .timeout_per_read(Some(STALL_TIMEOUT))
        .tls_config(tls)
        .build()
        .new_agent()
}

fn request_error(context: &str, error: ureq::Error) -> Error {
    Error::io(context, io::Error::other(error.to_string()))
}

fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

/// Downloads `url` to `dest` and keeps it only if its checksum is `digest`.
/// The data goes to `<dest>.partial` first, so `dest` is never a broken file.
/// When `dest` already holds the right content, no request is made.
/// `progress` gets the bytes received so far and the full size when known.
pub fn download_verified(
    url: &str,
    digest: &Digest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    download_verified_until(url, digest, dest, progress, &AtomicBool::new(false))
}

/// `download_verified` that ends with `Error::Cancelled` soon after `cancel`
/// is set, and leaves no partial file then either.
pub fn download_verified_until(
    url: &str,
    digest: &Digest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<()> {
    if dest.is_file() && digest.matches(&hash_file(dest, digest.hasher())?) {
        return Ok(());
    }
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    if let Some(folder) = dest.parent() {
        fs::create_dir_all(folder).map_err(|e| Error::io(format!("saving {name}"), e))?;
    }
    let partial = partial_path(dest);
    let result = download_to(url, digest, &name, &partial, progress, cancel).and_then(|()| {
        fs::rename(&partial, dest).map_err(|e| Error::io(format!("saving {name}"), e))
    });
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// How many times a dropped download asks again for the rest.
const RETRIES: u32 = 5;
#[cfg(not(test))]
const RETRY_PAUSE: Duration = Duration::from_secs(3);
#[cfg(test)]
const RETRY_PAUSE: Duration = Duration::ZERO;

/// Waits before a retry, and ends it at once when `cancel` is set.
fn pause(cancel: &AtomicBool) -> Result<()> {
    let until = std::time::Instant::now() + RETRY_PAUSE;
    while std::time::Instant::now() < until {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The first byte a `Content-Range: bytes <first>-<last>/<size>` answer holds.
fn range_start(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    let value = response.headers().get("content-range")?.to_str().ok()?;
    let range = value.trim().strip_prefix("bytes ")?;
    range.split('-').next()?.trim().parse().ok()
}

fn download_to(
    url: &str,
    digest: &Digest,
    name: &str,
    partial: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<()> {
    let context = format!("downloading {name}");
    let fail = |e: io::Error| Error::io(context.as_str(), e);
    let mut file = File::create(partial).map_err(fail)?;
    let mut hasher = digest.hasher();
    let mut buffer = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    let mut total: Option<u64> = None;
    let mut retries = 0;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        let mut request = agent(url).get(url);
        if done > 0 {
            request = request.header("Range", format!("bytes={done}-"));
        }
        let mut response = match request.call() {
            Ok(response) => response,
            // Nothing is left to send: the file was whole, and the checksum
            // says whether it is right.
            Err(ureq::Error::StatusCode(416)) if done > 0 => break,
            Err(e @ ureq::Error::StatusCode(_)) => return Err(request_error(&context, e)),
            Err(_) if done > 0 && retries < RETRIES => {
                retries += 1;
                pause(cancel)?;
                continue;
            }
            Err(e) => return Err(request_error(&context, e)),
        };
        let resumed =
            done > 0 && response.status().as_u16() == 206 && range_start(&response) == Some(done);
        if !resumed {
            // A first answer, or a server that sends the whole file again.
            if done > 0 {
                file.set_len(0).map_err(fail)?;
                file.seek(io::SeekFrom::Start(0)).map_err(fail)?;
                hasher = digest.hasher();
                done = 0;
            }
            total = response.body().content_length();
        }
        let mut reader = response.body_mut().as_reader();
        let before = done;
        let cut = loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            let read = match reader.read(&mut buffer) {
                Ok(read) => read,
                Err(e) => break Some(e),
            };
            if read == 0 {
                break None;
            }
            file.write_all(&buffer[..read]).map_err(fail)?;
            hasher.update(&buffer[..read]);
            done += read as u64;
            progress(done, total);
        };
        let cut = cut.or_else(|| {
            total.is_some_and(|total| done != total).then(|| {
                let reason = "the connection closed before the end of the file";
                io::Error::new(io::ErrorKind::UnexpectedEof, reason)
            })
        });
        // The limit is for drops in a row: one that moved on starts it again.
        if resumed && done > before {
            retries = 0;
        }
        match cut {
            None => break,
            Some(_) if retries < RETRIES => {
                retries += 1;
                pause(cancel)?;
            }
            Some(e) => return Err(fail(e)),
        }
    }
    file.sync_all().map_err(fail)?;
    drop(file);
    if !digest.matches(&hasher.finish()) {
        return Err(Error::Checksum(name.to_string()));
    }
    Ok(())
}

/// The last part of a URL's path, for messages.
fn url_file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("file")
}

/// Downloads a small text file such as a checksum list.
pub fn fetch_text(url: &str) -> Result<String> {
    fetch_text_as(url, CLIENT_NAME)
}

/// [`fetch_text`] with `client` as the user agent, such as `Petribox/0.2.0`.
pub fn fetch_text_as(url: &str, client: &str) -> Result<String> {
    let context = format!("downloading {}", url_file_name(url));
    let mut response = agent_as(url, client)
        .get(url)
        .call()
        .map_err(|e| request_error(&context, e))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(TEXT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::io(context.as_str(), e))?;
    if bytes.len() as u64 > TEXT_LIMIT {
        return Err(Error::io(
            context,
            io::Error::other("the file is larger than expected"),
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        Error::io(
            context,
            io::Error::new(io::ErrorKind::InvalidData, "not text"),
        )
    })
}

/// Finds the checksum of `file_name` in a list in the format of `sha256sum`:
/// `<hex>  name` or `<hex> *name`. Returns it as lowercase hex.
pub fn parse_sums(text: &str, file_name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hex, rest) = line.trim_end().split_once(' ')?;
        let name = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('*'))?;
        let is_hex = !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
        (name == file_name && is_hex).then(|| hex.to_ascii_lowercase())
    })
}

fn hash_file(path: &Path, mut hasher: Hasher) -> Result<String> {
    const CONTEXT: &str = "reading a file to check it";
    let mut file = File::open(path).map_err(|e| Error::io(CONTEXT, e))?;
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = file.read(&mut buffer).map_err(|e| Error::io(CONTEXT, e))?;
        if read == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buffer[..read]);
    }
}

/// The SHA-256 checksum of a file as lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String> {
    hash_file(path, Hasher::Sha256(Sha256::new()))
}

/// The SHA-512 checksum of a file as lowercase hex.
pub fn sha512_file(path: &Path) -> Result<String> {
    hash_file(path, Hasher::Sha512(Sha512::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    const BODY: &[u8] = b"hello petri";

    struct Server {
        url: String,
        hits: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    /// Answers every request with `status` and `Content-Length: declared_len`
    /// followed by `body`, then closes the connection.
    fn serve_status(status: &'static str, body: Vec<u8>, declared_len: usize) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (hit_count, seen) = (hits.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => break,
                    }
                }
                hit_count.fetch_add(1, Ordering::SeqCst);
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).to_lowercase());
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(&body);
            }
        });
        Server {
            url,
            hits,
            requests,
        }
    }

    fn serve(body: Vec<u8>, declared_len: usize) -> (String, Arc<AtomicUsize>) {
        let server = serve_status("200 OK", body, declared_len);
        (server.url, server.hits)
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn good() -> Digest {
        use sha2::Digest as _;
        Digest::Sha256(hex_of(&sha2::Sha256::digest(BODY)))
    }

    #[test]
    fn downloads_and_verifies() {
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
        assert_eq!(Digest::Sha256(sha256_file(&dest).unwrap()), good());
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            1,
            "the partial file is gone"
        );
    }

    #[test]
    fn wrong_digest_leaves_no_file() {
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        let err = download_verified(&url, &Digest::Sha256("0".repeat(64)), &dest, &mut |_, _| {})
            .unwrap_err();
        assert!(
            matches!(&err, Error::Checksum(name) if name == "f"),
            "{err}"
        );
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn cut_off_download_leaves_no_file() {
        let (url, _) = serve(BODY.to_vec(), BODY.len() + 100);
        let d = tempfile::tempdir().unwrap();
        assert!(download_verified(&url, &good(), &d.path().join("f"), &mut |_, _| {}).is_err());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    /// Sends half of `BODY` and drops the connection, then answers a range
    /// request with the rest, as large file servers do.
    fn serve_cut_then_rest() -> Server {
        serve_cut_then(Resume::Rest)
    }

    #[derive(Clone, Copy)]
    enum Resume {
        /// A 206 with the rest.
        Rest,
        /// The whole file again, with a 200.
        Whole,
    }

    fn serve_cut_then(resume: Resume) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (hit_count, seen) = (hits.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => break,
                    }
                }
                hit_count.fetch_add(1, Ordering::SeqCst);
                let head = String::from_utf8_lossy(&head).to_lowercase();
                seen.lock().unwrap().push(head.clone());
                let half = BODY.len() / 2;
                let ranged = head.contains(&format!("range: bytes={half}-"));
                if ranged && matches!(resume, Resume::Whole) {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    let _ = stream.write_all(BODY);
                } else if ranged {
                    let rest = &BODY[half..];
                    let _ = write!(
                        stream,
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {half}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len() - 1,
                        BODY.len(),
                        rest.len()
                    );
                    let _ = stream.write_all(rest);
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    let _ = stream.write_all(&BODY[..half]);
                }
            }
        });
        Server {
            url,
            hits,
            requests,
        }
    }

    /// A dropped connection costs nothing already received: the rest is
    /// asked for and the file is still checked as a whole.
    #[test]
    fn a_dropped_download_carries_on_where_it_stopped() {
        let server = serve_cut_then_rest();
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        download_verified(&server.url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
        assert_eq!(server.hits.load(Ordering::SeqCst), 2);
        let requests = server.requests.lock().unwrap();
        assert!(requests[1].contains(&format!("range: bytes={}-", BODY.len() / 2)));
    }

    /// A server that ignores the range sends the whole file again; it is
    /// taken from the start, not added to what was there.
    #[test]
    fn a_resume_answered_with_the_whole_file_starts_over() {
        let server = serve_cut_then(Resume::Whole);
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        download_verified(&server.url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
        assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_cancel_during_the_pause_before_a_retry_stops_it() {
        let server = serve_cut_then(Resume::Rest);
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        let cancel = AtomicBool::new(false);
        // Cancel as soon as the first half has arrived.
        let result = download_verified_until(
            &server.url,
            &good(),
            &dest,
            &mut |done, _| {
                if done > 0 {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
            &cancel,
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn http_error_leaves_no_file() {
        let server = serve_status("404 Not Found", b"nope".to_vec(), 4);
        let d = tempfile::tempdir().unwrap();
        let result = download_verified(&server.url, &good(), &d.path().join("f"), &mut |_, _| {});
        assert!(matches!(result, Err(Error::Io { .. })));
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn valid_existing_file_needs_no_request() {
        let (url, hits) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        fs::write(&dest, BODY).unwrap();
        download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn existing_file_with_other_content_is_replaced() {
        let (url, hits) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("f");
        fs::write(&dest, "an older download").unwrap();
        fs::write(d.path().join("f.partial"), "left over from a crash").unwrap();
        download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn creates_the_destination_folder() {
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let dest = d.path().join("a").join("b").join("f");
        download_verified(&url, &good(), &dest, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), BODY);
    }

    /// The local tests use plain HTTP. This one proves the TLS setup against
    /// the real server the Ubuntu image comes from.
    #[test]
    #[ignore = "needs the internet"]
    fn reads_the_ubuntu_checksum_list_over_https() {
        let url = "https://cloud-images.ubuntu.com/releases/26.04/release/SHA256SUMS";
        let sum = parse_sums(
            &fetch_text(url).unwrap(),
            "ubuntu-26.04-server-cloudimg-amd64.img",
        );
        assert_eq!(sum.map(|s| s.len()), Some(64));
    }

    #[test]
    fn a_cancelled_download_stops_and_leaves_no_file() {
        let big = vec![7u8; 4 * 1024 * 1024];
        let (url, _) = serve(big.clone(), big.len());
        let d = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let result = download_verified_until(
            &url,
            &good(),
            &d.path().join("f"),
            &mut |_, _| {
                cancel.store(true, Ordering::SeqCst);
            },
            &cancel,
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            0,
            "no partial file is left"
        );
    }

    #[test]
    fn progress_ends_at_the_full_size() {
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let mut calls = Vec::new();
        download_verified(&url, &good(), &d.path().join("f"), &mut |done, total| {
            calls.push((done, total));
        })
        .unwrap();
        let size = BODY.len() as u64;
        assert_eq!(calls.last(), Some(&(size, Some(size))));
    }

    #[test]
    fn digest_letter_case_does_not_matter() {
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let Digest::Sha256(lower) = good() else {
            unreachable!()
        };
        let upper = Digest::Sha256(lower.to_uppercase());
        download_verified(&url, &upper, &d.path().join("f"), &mut |_, _| {}).unwrap();
    }

    #[test]
    fn sha512_digests_are_checked_too() {
        use sha2::Digest as _;
        let (url, _) = serve(BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        let right = Digest::Sha512(hex_of(&sha2::Sha512::digest(BODY)));
        download_verified(&url, &right, &d.path().join("f"), &mut |_, _| {}).unwrap();
        let wrong = Digest::Sha512("0".repeat(128));
        let result = download_verified(&url, &wrong, &d.path().join("g"), &mut |_, _| {});
        assert!(matches!(result, Err(Error::Checksum(_))));
    }

    #[test]
    fn file_hashes_match_the_published_test_values() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("abc");
        fs::write(&path, "abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha512_file(&path).unwrap(),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert!(matches!(
            sha256_file(&d.path().join("missing")),
            Err(Error::Io { .. })
        ));
    }

    #[test]
    fn every_request_names_the_client_petri() {
        let server = serve_status("200 OK", BODY.to_vec(), BODY.len());
        let d = tempfile::tempdir().unwrap();
        download_verified(&server.url, &good(), &d.path().join("f"), &mut |_, _| {}).unwrap();
        fetch_text(&server.url).unwrap();
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert!(request.contains("\r\nuser-agent: petri\r\n"), "{request}");
            assert!(
                !request.contains("cookie") && !request.contains("referer"),
                "{request}"
            );
        }
    }

    #[test]
    fn fetch_text_as_names_only_the_given_client() {
        let server = serve_status("200 OK", b"{}".to_vec(), 2);
        assert_eq!(fetch_text_as(&server.url, "Petribox/9.8.7").unwrap(), "{}");
        let requests = server.requests.lock().unwrap();
        assert!(
            requests[0].contains("user-agent: petribox/9.8.7\r\n"),
            "{}",
            requests[0]
        );
        assert!(!requests[0].contains("cookie"), "{}", requests[0]);
    }

    #[test]
    fn fetch_text_reads_a_small_file() {
        let (url, _) = serve(b"abc  one.img\n".to_vec(), 13);
        assert_eq!(fetch_text(&url).unwrap(), "abc  one.img\n");
    }

    #[test]
    fn fetch_text_refuses_a_file_over_the_limit() {
        let size = TEXT_LIMIT as usize + 1;
        let (url, _) = serve(vec![b'a'; size], size);
        assert!(fetch_text(&url).is_err());
        let (url, _) = serve(vec![b'a'; size - 1], size - 1);
        assert_eq!(fetch_text(&url).unwrap().len(), size - 1);
    }

    #[test]
    fn a_download_that_starts_on_https_stays_on_https() {
        assert!(https_only("https://example.com/file"));
        assert!(https_only("HTTPS://example.com/file"));
        assert!(!https_only("http://127.0.0.1:8080/file"));
    }

    #[test]
    fn reads_both_sums_formats() {
        let text = format!(
            "{a}  one.img\n{b} *two.img\n",
            a = "a".repeat(64),
            b = "b".repeat(64)
        );
        assert_eq!(parse_sums(&text, "two.img"), Some("b".repeat(64)));
        assert_eq!(parse_sums(&text, "one.img"), Some("a".repeat(64)));
        assert_eq!(parse_sums(&text, "three.img"), None);
    }

    #[test]
    fn sums_lines_must_match_the_whole_name_and_hold_hex() {
        let text = format!(
            "{}  someone.img\nnot-hex  two.img\n{} *UP.img\r\n",
            "a".repeat(64),
            "AB".repeat(32)
        );
        assert_eq!(parse_sums(&text, "one.img"), None);
        assert_eq!(parse_sums(&text, "two.img"), None);
        assert_eq!(parse_sums(&text, "UP.img"), Some("ab".repeat(32)));
    }
}
