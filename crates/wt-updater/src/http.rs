//! Safe HTTPS transport wrapper over `ureq` 3 with streaming, resume, and reachability tracking.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::download::part_path;
use crate::error::UpdateError;

const CHUNK_BYTES: usize = 64 * 1024;

static NETWORK_UNREACHABLE: AtomicBool = AtomicBool::new(false);

pub fn user_agent() -> String {
    format!("Rivetline/{}", env!("CARGO_PKG_VERSION"))
}

pub fn network_unreachable() -> bool {
    NETWORK_UNREACHABLE.load(Ordering::Relaxed)
}

fn mark_reachable() {
    NETWORK_UNREACHABLE.store(false, Ordering::Relaxed);
}

fn mark_unreachable() {
    NETWORK_UNREACHABLE.store(true, Ordering::Relaxed);
}

fn agent(connect_timeout: Duration, recv_timeout: Duration, https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(connect_timeout))
        .timeout_recv_body(Some(recv_timeout))
        .http_status_as_error(false)
        .https_only(https_only)
        .max_redirects(5)
        .user_agent(user_agent())
        .build()
        .into()
}

pub(crate) fn get_bytes(
    url: &str,
    max_bytes: u64,
    https_only: bool,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Vec<u8>, UpdateError> {
    if cancel
        .as_deref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
    {
        return Err(UpdateError::Cancelled);
    }
    let client = agent(Duration::from_secs(8), Duration::from_secs(20), https_only);
    let mut resp = client
        .get(url)
        .header(
            "Accept",
            "application/vnd.github+json, application/json, */*",
        )
        .call()
        .map_err(|e| {
            mark_unreachable();
            UpdateError::Net(e.to_string())
        })?;
    mark_reachable();
    let status = resp.status().as_u16();
    let mut reader = resp.body_mut().as_reader();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        if cancel
            .as_deref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(UpdateError::Cancelled);
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|e| UpdateError::Net(e.to_string()))?;
        if n == 0 {
            break;
        }
        if (buf.len() as u64).saturating_add(n as u64) > max_bytes {
            return Err(UpdateError::Parse(format!(
                "response exceeds maximum allowed size ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if status == 403 || status == 429 {
        let rate_limited = buf
            .windows(10)
            .any(|w| w.eq_ignore_ascii_case(b"rate limit"));
        let what = if rate_limited {
            "GitHub's rate limit was reached; try again later"
        } else {
            "the feed refused the request"
        };
        return Err(UpdateError::Http {
            code: status,
            what: what.to_string(),
        });
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::Http {
            code: status,
            what: "the release server returned an error".into(),
        });
    }
    Ok(buf)
}

pub(crate) struct DownloadedFile {
    pub bytes: u64,
    pub sha256: String,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn download_file(
    url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    max_size: u64,
    expected_sha256: &str,
    https_only: bool,
    cancel: Option<Arc<AtomicBool>>,
    mut progress: Option<&mut dyn FnMut(u64, Option<u64>)>,
) -> Result<DownloadedFile, UpdateError> {
    let part = part_path(dest);
    let mut retried_range = false;

    loop {
        if cancel
            .as_deref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(UpdateError::Cancelled);
        }

        let existing_len = std::fs::metadata(&part)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0);
        let resume_from = if existing_len > 0
            && expected_size.is_none_or(|s| existing_len < s)
            && existing_len < max_size
        {
            existing_len
        } else {
            if existing_len > 0 {
                let _ = std::fs::remove_file(&part);
            }
            0
        };

        let client = agent(Duration::from_secs(15), Duration::from_secs(60), https_only);
        let mut req = client.get(url);
        if resume_from > 0 {
            req = req.header("Range", format!("bytes={resume_from}-"));
        }
        let mut resp = req.call().map_err(|e| {
            mark_unreachable();
            UpdateError::Net(e.to_string())
        })?;
        mark_reachable();
        let status = resp.status().as_u16();

        if status == 416 && resume_from > 0 && !retried_range {
            retried_range = true;
            let _ = std::fs::remove_file(&part);
            continue;
        }
        if status != 200 && status != 206 {
            return Err(UpdateError::Http {
                code: status,
                what: "the release download failed".into(),
            });
        }

        let (mut file, mut written) = if status == 206 && resume_from > 0 {
            let f = OpenOptions::new().append(true).open(&part).map_err(|e| {
                UpdateError::Io(format!("could not resume {}: {e}", part.display()))
            })?;
            (f, resume_from)
        } else {
            let f = File::create(&part).map_err(|e| {
                UpdateError::Io(format!("could not create {}: {e}", part.display()))
            })?;
            (f, 0u64)
        };

        let total = expected_size.or_else(|| {
            resp.headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(|len| len.saturating_add(written))
        });

        let mut reader = resp.body_mut().as_reader();
        let mut buf = [0u8; CHUNK_BYTES];
        if let Some(cb) = progress.as_deref_mut() {
            cb(written, total);
        }
        loop {
            if cancel
                .as_deref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                let _ = file.flush();
                return Err(UpdateError::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| UpdateError::Net(e.to_string()))?;
            if n == 0 {
                break;
            }
            let next = written.saturating_add(n as u64);
            if next > max_size {
                drop(file);
                let _ = std::fs::remove_file(&part);
                return Err(UpdateError::Verify(format!(
                    "the file is larger than the release says ({next} bytes > {max_size} bytes)"
                )));
            }
            file.write_all(&buf[..n])
                .map_err(|e| UpdateError::Io(format!("could not write {}: {e}", part.display())))?;
            written = next;
            if let Some(cb) = progress.as_deref_mut() {
                cb(written, total);
            }
        }
        file.flush()
            .and_then(|()| file.sync_all())
            .map_err(|e| UpdateError::Io(format!("could not finish {}: {e}", part.display())))?;
        drop(file);

        if let Some(want_size) = expected_size
            && written != want_size
        {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::Verify(format!(
                "the release says {want_size} bytes, the downloaded file has {written}"
            )));
        }

        let got_sha = hash_part(&part)?;
        if !got_sha.eq_ignore_ascii_case(expected_sha256) {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::Verify(format!(
                "SHA-256 mismatch (expected {expected_sha256}, got {got_sha})"
            )));
        }

        std::fs::rename(&part, dest).map_err(|e| {
            UpdateError::Io(format!("could not move {} into place: {e}", dest.display()))
        })?;
        return Ok(DownloadedFile {
            bytes: written,
            sha256: got_sha,
        });
    }
}

fn hash_part(path: &Path) -> Result<String, UpdateError> {
    let mut file = File::open(path)
        .map_err(|e| UpdateError::Io(format!("could not read {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| UpdateError::Io(format!("could not hash {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
