//! Safe, verified, resumable update downloads.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sha2::{Digest, Sha256};

use crate::check::{MAX_DOWNLOAD_BYTES, Update};
use crate::error::UpdateError;
use crate::signature::UpdateKey;

pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloaded {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub name: String,
}

pub fn stage_dir(cache_root: &Path) -> PathBuf {
    cache_root.join("updates")
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

pub fn safe_file_name(name: &str) -> Result<String, UpdateError> {
    let trimmed = name.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    if base.is_empty()
        || base == "."
        || base == ".."
        || base.contains('\0')
        || base.chars().any(char::is_control)
    {
        return Err(UpdateError::Install(format!(
            "the release names its file `{trimmed}`, which is not a usable file name"
        )));
    }
    if base.len() > 180 {
        return Err(UpdateError::Install(
            "the release's file name is too long to save".into(),
        ));
    }
    Ok(base.to_string())
}

pub fn download(
    update: &Update,
    key: Option<&UpdateKey>,
    dir: &Path,
    https_only: bool,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<Progress<'_>>,
) -> Result<Downloaded, UpdateError> {
    let name = safe_file_name(&update.asset.name)?;
    let Some(key) = key else {
        return Err(UpdateError::NoKey);
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| UpdateError::Io(format!("could not create {}: {e}", dir.display())))?;
    let dest = dir.join(&name);
    if dest.parent() != Some(dir) {
        return Err(UpdateError::Io(format!(
            "refusing to write outside {}",
            dir.display()
        )));
    }

    let hash_we_want =
        match crate::signature::signed_sha256(update, key, https_only, cancel.clone()) {
            Ok(sha) => sha,
            Err(e) => {
                if e != UpdateError::Cancelled {
                    remove_staged(&dest);
                }
                return Err(e);
            }
        };

    let size = (update.asset.size > 0).then_some(update.asset.size);
    if let Some(bytes) = size
        && bytes > MAX_DOWNLOAD_BYTES
    {
        return Err(UpdateError::Verify(format!(
            "the release says its file is {bytes} bytes, more than an update may be ({MAX_DOWNLOAD_BYTES} bytes)"
        )));
    }

    if let Some(done) = already_verified(&dest, &name, size, &hash_we_want) {
        return Ok(done);
    }

    let cap = size.map(|b| b.max(1)).unwrap_or(MAX_DOWNLOAD_BYTES);
    let got = crate::http::download_file(
        &update.asset.url,
        &dest,
        size,
        cap,
        &hash_we_want,
        https_only,
        cancel,
        progress,
    )?;

    Ok(Downloaded {
        path: dest,
        bytes: got.bytes,
        sha256: got.sha256,
        name,
    })
}

pub fn recheck(staged: &Downloaded) -> Result<(), UpdateError> {
    let got = match hash_file(&staged.path) {
        Ok(got) => got,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(UpdateError::Signature(format!(
                "{} is no longer in the download folder; download it again",
                staged.name
            )));
        }
        Err(e) => {
            remove_staged(&staged.path);
            return Err(UpdateError::Signature(format!(
                "{} could not be read again before installing ({e}); it was deleted",
                staged.name
            )));
        }
    };
    if staged.sha256.is_empty() || !got.eq_ignore_ascii_case(&staged.sha256) {
        remove_staged(&staged.path);
        return Err(UpdateError::Signature(format!(
            "{} changed after it was downloaded and checked; it was deleted, download it again",
            staged.name
        )));
    }
    Ok(())
}

pub fn hash_file(path: &Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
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

fn already_verified(
    dest: &Path,
    name: &str,
    size: Option<u64>,
    sha256: &str,
) -> Option<Downloaded> {
    let meta = std::fs::metadata(dest).ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = meta.len();
    if let Some(want) = size
        && bytes != want
    {
        return None;
    }
    let got = hash_file(dest).ok()?;
    if !got.eq_ignore_ascii_case(sha256) {
        let _ = std::fs::remove_file(dest);
        return None;
    }
    Some(Downloaded {
        path: dest.to_path_buf(),
        bytes,
        sha256: got,
        name: name.to_string(),
    })
}

fn remove_staged(dest: &Path) {
    let _ = std::fs::remove_file(dest);
    let _ = std::fs::remove_file(part_path(dest));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::{Asset, Kind, Os, Target};
    use crate::version::Version;
    use base64::Engine as _;
    use ed25519_dalek::{Signer as _, SigningKey};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_key(seed: u8) -> (SigningKey, UpdateKey) {
        let signing = SigningKey::from_bytes(&[seed; 32]);
        let pub_b64 =
            base64::engine::general_purpose::STANDARD.encode(signing.verifying_key().as_bytes());
        (signing, UpdateKey::parse(&pub_b64).unwrap())
    }

    fn sign(key: &SigningKey, data: &[u8]) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .encode(key.sign(data).to_bytes())
            .into_bytes()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wt-updater-dl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_update(url: &str, name: &str, size: u64) -> Update {
        Update {
            current: Version::parse("0.1.5").unwrap(),
            version: Version::parse("0.2.0").unwrap(),
            title: "Rivetline v0.2.0".into(),
            tag: "v0.2.0".into(),
            asset: Asset {
                name: name.into(),
                url: url.into(),
                size,
                sha256: None,
                kind: Kind::SetupExe,
            },
            sha256: None,
            published: None,
            notes: String::new(),
            action: Target {
                os: Os::Windows,
                arch: "x86_64",
            }
            .describe(),
        }
    }

    fn serve(
        file: Vec<u8>,
        sums: Option<Vec<u8>>,
        sig: Option<Vec<u8>>,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}/v0.2.0");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut range_start = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                        break;
                    }
                    if let Some(val) = header.to_ascii_lowercase().strip_prefix("range:")
                        && let Some(r) = val.trim().strip_prefix("bytes=")
                        && let Some(s) = r.split('-').next()
                    {
                        range_start = s.parse().unwrap_or(0);
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("");
                let mut sock = stream;
                if path.ends_with("/SHA256SUMS.txt") {
                    if let Some(body) = sums.as_deref() {
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(body);
                    } else {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                } else if path.ends_with("/SHA256SUMS.txt.sig") {
                    if let Some(body) = sig.as_deref() {
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(body);
                    } else {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                } else {
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let slice = file.get(range_start..).unwrap_or_default();
                    if range_start > 0 {
                        let _ = write!(
                            sock,
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {range_start}-{}/{}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            file.len().saturating_sub(1),
                            file.len()
                        );
                    } else {
                        let _ = write!(
                            sock,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            slice.len()
                        );
                    }
                    let _ = sock.write_all(slice);
                }
            }
        });
        (base, hits)
    }

    #[test]
    fn safe_file_name_sanitizes_and_rejects_bad_inputs() {
        assert_eq!(safe_file_name("dist/app.exe").unwrap(), "app.exe");
        assert_eq!(safe_file_name("..\\foo\\bar.zip").unwrap(), "bar.zip");
        for bad in ["", "   ", ".", "..", "a/b/..", "a\0b"] {
            assert!(safe_file_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn fails_closed_without_key() {
        let dir = scratch("nokey");
        let u = make_update(
            "http://127.0.0.1:1/v0.2.0/Rivetline-v0.2.0-windows-x86_64-setup.exe",
            "Rivetline-v0.2.0-windows-x86_64-setup.exe",
            10,
        );
        assert!(matches!(
            download(&u, None, &dir, false, None, None),
            Err(UpdateError::NoKey)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downloads_verifies_resumes_and_rechecks() {
        let dir = scratch("ok");
        let (signing, key) = test_key(1);
        let name = "Rivetline-v0.2.0-windows-x86_64-setup.exe";
        let payload: Vec<u8> = (0..120_000u32).map(|i| (i % 251) as u8).collect();
        let sums = format!("{}  {name}\n", sha256_hex(&payload)).into_bytes();
        let sig = sign(&signing, &sums);
        let (base, hits) = serve(payload.clone(), Some(sums), Some(sig));

        // Seed a partial download so HTTP Range resume is exercised.
        let part = part_path(&dir.join(name));
        std::fs::write(&part, &payload[..40_000]).unwrap();

        let u = make_update(&format!("{base}/{name}"), name, payload.len() as u64);
        let mut last_seen = 0u64;
        let got = download(
            &u,
            Some(&key),
            &dir,
            false,
            None,
            Some(&mut |done, _| last_seen = done),
        )
        .unwrap();
        assert_eq!(got.bytes, payload.len() as u64);
        assert_eq!(last_seen, payload.len() as u64);
        assert_eq!(std::fs::read(&got.path).unwrap(), payload);
        assert!(!part.exists());
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Recheck passes on intact file, fails and deletes on tampered file.
        assert!(recheck(&got).is_ok());
        std::fs::write(&got.path, b"tampered").unwrap();
        assert!(matches!(recheck(&got), Err(UpdateError::Signature(_))));
        assert!(!got.path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsigned_wrong_key_and_replay_without_fetching_binary() {
        let name = "Rivetline-v0.2.0-windows-x86_64-setup.exe";
        let payload = vec![42u8; 4096];
        let (signing, key) = test_key(1);
        let (other, _) = test_key(2);
        let sums = format!("{}  {name}\n", sha256_hex(&payload)).into_bytes();

        // Missing signature
        {
            let dir = scratch("nosig");
            let (base, hits) = serve(payload.clone(), Some(sums.clone()), None);
            let u = make_update(&format!("{base}/{name}"), name, payload.len() as u64);
            assert!(matches!(
                download(&u, Some(&key), &dir, false, None, None),
                Err(UpdateError::Signature(_))
            ));
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Wrong key
        {
            let dir = scratch("wrongkey");
            let bad_sig = sign(&other, &sums);
            let (base, hits) = serve(payload.clone(), Some(sums), Some(bad_sig));
            let u = make_update(&format!("{base}/{name}"), name, payload.len() as u64);
            assert!(matches!(
                download(&u, Some(&key), &dir, false, None, None),
                Err(UpdateError::Signature(_))
            ));
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Replay: older signed filename offered as v0.2.0
        {
            let dir = scratch("replay");
            let old_name = "Rivetline-v0.1.5-windows-x86_64-setup.exe";
            let old_sums = format!("{}  {old_name}\n", sha256_hex(&payload)).into_bytes();
            let old_sig = sign(&signing, &old_sums);
            let (base, hits) = serve(payload.clone(), Some(old_sums), Some(old_sig));
            let u = make_update(
                &format!("{base}/{old_name}"),
                old_name,
                payload.len() as u64,
            );
            assert!(matches!(
                download(&u, Some(&key), &dir, false, None, None),
                Err(UpdateError::Signature(_))
            ));
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
