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
const PARALLEL_MIN_SIZE: u64 = 4 * 1024 * 1024;
const MIN_CHUNK_SIZE: u64 = 1024 * 1024;
const MAX_PARALLELISM: usize = 8;
const CHUNK_BUFFER_SIZE: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("server does not support Range requests")]
struct RangeUnsupported;

#[derive(Debug, Clone, Copy)]
struct Chunk {
    start: u64,
    end: u64,
}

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

    let result = if locked.0.metadata()?.len() == 0 {
        match try_download_parallel(&client, url, &mut locked.0) {
            Ok(true) => Ok(()),
            Ok(false) => download_sequential(&client, url, &mut locked.0),
            Err(error) => Err(error),
        }
    } else {
        download_sequential(&client, url, &mut locked.0)
    };
    cleanup_empty_destination(&destination, locked)?;
    result
}

fn download_sequential(
    client: &reqwest::blocking::Client,
    url: &str,
    file: &mut File,
) -> Result<()> {
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match download_once(client, url, file) {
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
    Err(error)
        .with_context(|| format!("Failed to download ZIP from {url} after {ATTEMPTS} attempts"))
}

fn cleanup_empty_destination(destination: &Path, locked: LockedFile) -> Result<()> {
    let empty = locked
        .0
        .metadata()
        .map(|metadata| metadata.len() == 0)
        .unwrap_or(false);
    drop(locked);
    if empty {
        let _ = fs::remove_file(destination);
    }
    Ok(())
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

fn probe_remote_size(client: &reqwest::blocking::Client, url: &str) -> Option<u64> {
    let response = client.get(url).header(RANGE, "bytes=0-1").send().ok()?;
    if response.status().as_u16() != 206 {
        return None;
    }
    let range = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (start, _end, total) = parse_content_range(range).ok()?;
    if start != 0 {
        return None;
    }
    let total = total?;
    (total > 0).then_some(total)
}

fn split_chunks(total: u64) -> Vec<Chunk> {
    if total < PARALLEL_MIN_SIZE {
        return Vec::new();
    }
    let parallelism = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(2, MAX_PARALLELISM);
    let max_chunks = (total / MIN_CHUNK_SIZE).max(1) as usize;
    let count = parallelism.min(max_chunks);
    if count < 2 {
        return Vec::new();
    }
    let chunk_size = total.div_ceil(count as u64);
    let mut chunks = Vec::with_capacity(count);
    for index in 0..count {
        let start = index as u64 * chunk_size;
        if start >= total {
            break;
        }
        let end = (start + chunk_size).min(total) - 1;
        chunks.push(Chunk { start, end });
    }
    chunks
}

fn try_download_parallel(
    client: &reqwest::blocking::Client,
    url: &str,
    file: &mut File,
) -> Result<bool> {
    let Some(total) = probe_remote_size(client, url) else {
        return Ok(false);
    };
    let chunks = split_chunks(total);
    if chunks.is_empty() {
        return Ok(false);
    }
    file.set_len(total)?;
    file.seek(SeekFrom::Start(0))?;
    let shared = Mutex::new(file);
    let outcomes = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                let client = client.clone();
                let shared = &shared;
                scope.spawn(move || download_chunk(&client, url, chunk, total, shared))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join())
            .collect::<Vec<_>>()
    });
    let file = shared
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut first_error = None;
    let mut range_unsupported = false;
    for outcome in outcomes {
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                if error.downcast_ref::<RangeUnsupported>().is_some() {
                    range_unsupported = true;
                } else if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            Err(_) => {
                if first_error.is_none() {
                    first_error = Some(anyhow::anyhow!("download worker panicked"));
                }
            }
        }
    }
    if let Some(error) = first_error {
        reset_download_file(file)?;
        return Err(error);
    }
    if range_unsupported {
        reset_download_file(file)?;
        return Ok(false);
    }
    file.sync_all()
        .context("Failed to flush downloaded archive")?;
    Ok(true)
}

fn download_chunk(
    client: &reqwest::blocking::Client,
    url: &str,
    chunk: Chunk,
    total: u64,
    shared: &Mutex<&mut File>,
) -> Result<()> {
    let mut progress = 0u64;
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match download_chunk_once(client, url, chunk, total, &mut progress, shared) {
            Ok(()) => return Ok(()),
            Err(error) if error.downcast_ref::<RangeUnsupported>().is_some() => {
                return Err(error);
            }
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < ATTEMPTS {
                    std::thread::sleep(RETRY_BASE_DELAY * (1u32 << attempt));
                }
            }
        }
    }
    let error = last_error.expect("chunk attempts are non-empty");
    Err(error).with_context(|| {
        format!(
            "Failed chunk bytes {}-{} from {} after {ATTEMPTS} attempts",
            chunk.start, chunk.end, url
        )
    })
}

fn download_chunk_once(
    client: &reqwest::blocking::Client,
    url: &str,
    chunk: Chunk,
    total: u64,
    progress: &mut u64,
    shared: &Mutex<&mut File>,
) -> Result<()> {
    let start = chunk.start + *progress;
    if start > chunk.end {
        return Ok(());
    }
    let mut response = client
        .get(url)
        .header(RANGE, format!("bytes={start}-{}", chunk.end))
        .send()
        .with_context(|| format!("Failed to download chunk {start}-{} from {url}", chunk.end))?;
    validate_chunk_response(&response, start, chunk.end, total, url)?;
    let expected = chunk.end - start + 1;
    let mut buffer = vec![0u8; CHUNK_BUFFER_SIZE];
    let mut written = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .context("Failed to read chunk response")?;
        if read == 0 {
            break;
        }
        write_chunk_bytes(shared, start + written, &buffer[..read])?;
        written += read as u64;
        *progress += read as u64;
    }
    if written != expected {
        bail!(
            "Incomplete chunk from {}: received {} of {} bytes",
            url,
            written,
            expected
        );
    }
    Ok(())
}

fn validate_chunk_response(
    response: &reqwest::blocking::Response,
    start: u64,
    end: u64,
    total: u64,
    url: &str,
) -> Result<()> {
    let status = response.status();
    if status.as_u16() == 200 || status.as_u16() == 416 {
        return Err(RangeUnsupported.into());
    }
    if status.as_u16() != 206 {
        bail!("HTTP {} downloading chunk {start}-{end} from {url}", status);
    }
    let range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .with_context(|| format!("HTTP 206 without Content-Range from {url}"))?;
    let (range_start, range_end, range_total) = parse_content_range(range)?;
    if range_start != start || range_end != end {
        bail!(
            "Unexpected Content-Range from {}: requested {start}-{end}, got {range:?}",
            url
        );
    }
    if let Some(range_total) = range_total {
        if range_total != total {
            bail!(
                "Content-Range total changed from {} to {} while downloading {}",
                total,
                range_total,
                url
            );
        }
    }
    let expected = end - start + 1;
    if let Some(body_length) = response.content_length() {
        if body_length != expected {
            bail!(
                "Unexpected chunk length from {}: expected {}, got {}",
                url,
                expected,
                body_length
            );
        }
    }
    Ok(())
}

fn write_chunk_bytes(shared: &Mutex<&mut File>, offset: u64, bytes: &[u8]) -> Result<()> {
    let mut file = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(bytes)?;
    Ok(())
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
        let (start, _end, total) = parse_content_range(range)?;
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

fn parse_content_range(value: &str) -> Result<(u64, u64, Option<u64>)> {
    let value = value.trim();
    let range = value
        .strip_prefix("bytes ")
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let (bounds, total) = range
        .split_once('/')
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let (start, end) = bounds
        .split_once('-')
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let start = start
        .trim()
        .parse::<u64>()
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    let end = end
        .trim()
        .parse::<u64>()
        .with_context(|| format!("Invalid Content-Range: {value}"))?;
    if start > end {
        bail!("Invalid Content-Range: {value}");
    }
    let total = match total.trim() {
        "*" => None,
        total => Some(
            total
                .parse::<u64>()
                .with_context(|| format!("Invalid Content-Range: {value}"))?,
        ),
    };
    if total.is_some_and(|total| end >= total) {
        bail!("Invalid Content-Range: {value}");
    }
    Ok((start, end, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn read_request(reader: &mut BufReader<&mut TcpStream>) -> Vec<String> {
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

    fn request_range(request: &[String]) -> Option<(u64, u64)> {
        let line = request
            .iter()
            .find(|line| line.to_ascii_lowercase().starts_with("range:"))?;
        let spec = line.split_once(':')?.1.trim().strip_prefix("bytes=")?;
        let (start, end) = spec.split_once('-')?;
        Some((start.parse().ok()?, end.parse().ok()?))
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
                assert_eq!(request_range(&request), Some((0, 1)));
            }
            write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/{}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
                expected.len()
            )
            .unwrap();
            stream.write_all(&expected[..2]).unwrap();
            stream.flush().unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            {
                let mut reader = BufReader::new(&mut stream);
                let request = read_request(&mut reader);
                assert!(request[0].starts_with("GET /archive.zip HTTP/1.1"));
                assert_eq!(request_range(&request), None);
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
            for attempt in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                {
                    let mut reader = BufReader::new(&mut stream);
                    let _ = read_request(&mut reader);
                }
                if attempt < 2 {
                    stream
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .unwrap();
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        expected.len()
                    )
                    .unwrap();
                    stream.write_all(&expected).unwrap();
                }
                stream.flush().unwrap();
                drop(stream);
            }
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
            for _ in 0..3 {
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

    #[test]
    fn parallel_range_download_streams_chunks_into_destination() {
        let tree_size = 4 * 1024 * 1024 + 1024;
        let payload: Vec<u8> = (0..tree_size).map(|index| (index % 251) as u8).collect();
        let chunks = split_chunks(payload.len() as u64);
        assert!(chunks.len() >= 2);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = payload.clone();
        let expected_requests = chunks.len() + 1;
        let server = thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                let (start, end) = {
                    let mut reader = BufReader::new(&mut stream);
                    let request = read_request(&mut reader);
                    request_range(&request).unwrap()
                };
                let end = end.min(expected.len() as u64 - 1);
                let body = &expected[start as usize..=end as usize];
                write!(
                    stream,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    expected.len(),
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
                stream.flush().unwrap();
                drop(stream);
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let destination = tmp.path().join("archive.zip");
        download_to_path(&format!("http://{address}/archive.zip"), &destination).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(destination).unwrap(), payload);
    }
}
