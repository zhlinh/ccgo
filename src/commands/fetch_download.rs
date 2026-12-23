//! Streaming HTTP(S) downloads with retry, resume, and length validation.
use anyhow::{bail, Context, Result};
use reqwest::header::{CONTENT_RANGE, RANGE};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

const ATTEMPTS: usize = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(200);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const STALE_PARTIAL_AGE: Duration = Duration::from_secs(24 * 60 * 60);

struct LockedFile(File);

impl LockedFile {
    fn open(destination: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(destination)
            .with_context(|| {
                format!(
                    "Failed to open download destination {}",
                    destination.display()
                )
            })?;
        fs2::FileExt::lock_exclusive(&file).with_context(|| {
            format!(
                "Failed to lock download destination {}",
                destination.display()
            )
        })?;
        Ok(Self(file))
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

type ThreadLockMap = Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>;

fn thread_lock_for(destination: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<ThreadLockMap> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = locks.get(destination).and_then(Weak::upgrade) {
        return existing;
    }
    locks.retain(|_, weak| weak.upgrade().is_some());
    let lock = Arc::new(Mutex::new(()));
    locks.insert(destination.to_path_buf(), Arc::downgrade(&lock));
    lock
}

/// Download `url` into `path`, resuming from any partial bytes already present.
///
/// The destination file itself is locked across threads and processes, so no
/// extra lock file is left behind and concurrent callers cannot truncate or
/// interleave each other's partial data.
pub(super) fn download_to_path(url: &str, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .context("Download destination has no parent")?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .context("Download destination has no file name")?;
    let parent = parent
        .canonicalize()
        .with_context(|| format!("Failed to resolve {}", parent.display()))?;
    let destination = parent.join(file_name);

    let thread_lock = thread_lock_for(&destination);
    let _thread_guard = thread_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut locked = LockedFile::open(&destination)?;
    if partial_is_stale(&locked.0)? {
        reset_download_file(&mut locked.0)?;
    }

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(READ_TIMEOUT)
        .build()
        .context("Failed to build HTTP client")?;
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match download_once(&client, url, &mut locked.0) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < ATTEMPTS {
                    std::thread::sleep(RETRY_BASE_DELAY * (1u32 << attempt));
                }
            }
        }
    }
    let error = last_error.expect("download attempts are non-empty");
    let empty = locked
        .0
        .metadata()
        .map(|metadata| metadata.len() == 0)
        .unwrap_or(false);
    drop(locked);
    if empty {
        let _ = fs::remove_file(&destination);
    }
    Err(error)
        .with_context(|| format!("Failed to download ZIP from {url} after {ATTEMPTS} attempts"))
}

fn partial_is_stale(file: &File) -> Result<bool> {
    let metadata = file.metadata()?;
    if metadata.len() == 0 {
        return Ok(false);
    }
    Ok(metadata
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_PARTIAL_AGE))
}

fn download_once(client: &reqwest::blocking::Client, url: &str, file: &mut File) -> Result<()> {
    let existing = file.metadata()?.len();
    let mut request = client.get(url);
    if existing > 0 {
        request = request.header(RANGE, format!("bytes={existing}-"));
    }
    let mut response = request
        .send()
        .with_context(|| format!("Failed to download ZIP from {}", url))?;
    let (already_written, body_length, expected_total) =
        prepare_download_target(&response, file, existing, url)?;
    let written = copy_response_body(&mut response, file)?;
    file.sync_all()
        .context("Failed to flush downloaded archive")?;
    validate_download_length(url, already_written, body_length, expected_total, written)
}

fn prepare_download_target(
    response: &reqwest::blocking::Response,
    file: &mut File,
    existing: u64,
    url: &str,
) -> Result<(u64, Option<u64>, Option<u64>)> {
    let status = response.status();
    let body_length = response.content_length();
    if status.as_u16() == 206 {
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .with_context(|| format!("HTTP 206 without Content-Range from {}", url))?;
        let (start, total) = parse_content_range(range)?;
        if start != existing {
            reset_download_file(file)?;
            bail!(
                "HTTP 206 resumed at byte {} instead of {} from {}",
                start,
                existing,
                url
            );
        }
        file.seek(SeekFrom::Start(existing))?;
        return Ok((existing, body_length, total));
    }
    if status.is_success() {
        reset_download_file(file)?;
        return Ok((0, body_length, body_length));
    }
    if status.as_u16() == 416 && existing > 0 {
        reset_download_file(file)?;
        bail!("HTTP 416 for resumable download from {}", url);
    }
    bail!("HTTP {} downloading ZIP from {}", status, url)
}

fn reset_download_file(file: &mut File) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(())
}

fn copy_response_body(response: &mut reqwest::blocking::Response, file: &mut File) -> Result<u64> {
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut written = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .context("Failed to read download response")?;
        if read == 0 {
            return Ok(written);
        }
        file.write_all(&buffer[..read])?;
        written += read as u64;
    }
}

fn validate_download_length(
    url: &str,
    already_written: u64,
    body_length: Option<u64>,
    expected_total: Option<u64>,
    written: u64,
) -> Result<()> {
    if let Some(expected_body) = body_length {
        if written != expected_body {
            bail!(
                "Incomplete download from {}: received {} of {} bytes",
                url,
                written,
                expected_body
            );
        }
    }
    if let Some(total) = expected_total {
        let received = already_written + written;
        if received != total {
            bail!(
                "Incomplete download from {}: file has {} of {} bytes",
                url,
                received,
                total
            );
        }
    }
    Ok(())
}

fn parse_content_range(value: &str) -> Result<(u64, Option<u64>)> {
    let value = value.trim();
    let range = value
        .strip_prefix("bytes ")
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let (bounds, total) = range
        .split_once('/')
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let start = bounds
        .split_once('-')
        .and_then(|(start, _)| start.trim().parse::<u64>().ok())
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let total = match total.trim() {
        "*" => None,
        total => Some(
            total
                .parse::<u64>()
                .with_context(|| format!("Invalid Content-Range: {value}"))?,
        ),
    };
    if total.is_some_and(|total| start >= total) {
        bail!("Invalid Content-Range: {value}");
    }
    Ok((start, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    fn read_request(reader: &mut BufReader<&mut std::net::TcpStream>) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader.read_line(&mut line).unwrap();
            if read == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            lines.push(line.trim().to_owned());
        }
        lines
    }

    #[test]
    fn resumes_partial_download_after_truncated_response() {
        let payload: Vec<u8> = (0..4096).map(|index| (index % 251) as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = payload.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            {
                let mut reader = BufReader::new(&mut stream);
                let request = read_request(&mut reader);
                assert!(request[0].starts_with("GET /archive.zip HTTP/1.1"));
                assert!(!request
                    .iter()
                    .any(|line| line.to_ascii_lowercase().starts_with("range:")));
            }
            let partial = expected.len() / 2;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                expected.len()
            )
            .unwrap();
            stream.write_all(&expected[..partial]).unwrap();
            stream.flush().unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            {
                let mut reader = BufReader::new(&mut stream);
                let request = read_request(&mut reader);
                let range = format!("bytes={partial}-");
                assert!(
                    request
                        .iter()
                        .any(|line| line.eq_ignore_ascii_case(&format!("range: {range}"))),
                    "{request:?}"
                );
            }
            let remaining = expected.len() - partial;
            write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {partial}-{}/{}\r\nContent-Length: {remaining}\r\nConnection: close\r\n\r\n",
                expected.len() - 1,
                expected.len()
            )
            .unwrap();
            stream.write_all(&expected[partial..]).unwrap();
            stream.flush().unwrap();
            drop(stream);
        });

        let tmp = tempfile::tempdir().unwrap();
        let destination = tmp.path().join("archive.zip");
        download_to_path(&format!("http://{address}/archive.zip"), &destination).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(destination).unwrap(), payload);
    }

    #[test]
    fn retries_server_errors_before_succeeding() {
        let payload = b"complete archive".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = payload.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            {
                let mut reader = BufReader::new(&mut stream);
                let _ = read_request(&mut reader);
            }
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            stream.flush().unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            {
                let mut reader = BufReader::new(&mut stream);
                let _ = read_request(&mut reader);
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                expected.len()
            )
            .unwrap();
            stream.write_all(&expected).unwrap();
            stream.flush().unwrap();
            drop(stream);
        });

        let tmp = tempfile::tempdir().unwrap();
        let destination = tmp.path().join("archive.zip");
        download_to_path(&format!("http://{address}/archive.zip"), &destination).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(destination).unwrap(), payload);
    }

    #[test]
    fn concurrent_downloads_serialize_on_the_destination_file() {
        let payload = b"serialized archive".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = payload.clone();
        let server = thread::spawn(move || {
            let mut served = 0;
            while served < 3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let request = read_request(&mut reader);
                let has_range = request
                    .iter()
                    .any(|line| line.to_ascii_lowercase().starts_with("range:"));
                if has_range {
                    stream
                        .write_all(
                            b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                    stream.flush().unwrap();
                    served += 1;
                    continue;
                }
                served += 1;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    expected.len()
                )
                .unwrap();
                stream.write_all(&expected).unwrap();
                stream.flush().unwrap();
                drop(stream);
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let destination = tmp.path().join("archive.zip");
        let url = format!("http://{address}/archive.zip");
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let url = url.clone();
                let destination = destination.clone();
                thread::spawn(move || download_to_path(&url, &destination))
            })
            .collect();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }
        server.join().unwrap();
        assert_eq!(fs::read(destination).unwrap(), payload);
    }
}
