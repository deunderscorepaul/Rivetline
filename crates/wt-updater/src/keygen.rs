//! Ed25519 update-signing key generation, signing, and verification helpers for CLI & CI.

use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey};

use crate::signature::{SIG_FILE, SUMS_FILE, UpdateKey};

pub const KEY_ENV: &str = "UPDATE_SIGNING_KEY";
pub const SECRET_PREFIX: &str = "rivetline-update-signing-secret:";

pub fn generate_keypair(repo_root: &Path, out: &Path) -> Result<String, String> {
    if out.as_os_str().is_empty() {
        return Err("--out names no file".into());
    }
    if std::fs::symlink_metadata(out).is_ok() {
        return Err(format!(
            "{} already exists: a key file is never overwritten",
            out.display()
        ));
    }
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let parent = parent
        .canonicalize()
        .map_err(|e| format!("{}: {e} (the folder must exist)", parent.display()))?;
    let root = repo_root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", repo_root.display()))?;
    if parent.starts_with(&root) {
        return Err(format!(
            "{} is inside the repository: write the private key somewhere outside so it is never committed",
            out.display()
        ));
    }

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("no randomness from the system: {e}"))?;
    let signing = SigningKey::from_bytes(&seed);
    seed.fill(0);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(out)
        .map_err(|e| format!("{}: {e}", out.display()))?;
    let text = format!("{SECRET_PREFIX}{}\n", STANDARD.encode(signing.to_bytes()));
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(STANDARD.encode(signing.verifying_key().as_bytes()))
}

pub fn sign_folder(folder: &Path, secret_text: &str) -> Result<String, String> {
    let signing = parse_secret(secret_text)?;
    let sums_path = folder.join(SUMS_FILE);
    let sig_path = folder.join(SIG_FILE);
    let list = std::fs::read(&sums_path).map_err(|e| format!("{}: {e}", sums_path.display()))?;
    let sig = STANDARD.encode(signing.sign(&list).to_bytes());
    std::fs::write(&sig_path, format!("{sig}\n"))
        .map_err(|e| format!("{}: {e}", sig_path.display()))?;
    Ok(STANDARD.encode(signing.verifying_key().as_bytes()))
}

pub fn verify_folder(folder: &Path, public_keys: &[&str]) -> Result<String, String> {
    let key = UpdateKey::parse_list(public_keys)?;
    let sums_path = folder.join(SUMS_FILE);
    let sig_path = folder.join(SIG_FILE);
    let list = std::fs::read(&sums_path).map_err(|e| format!("{}: {e}", sums_path.display()))?;
    let sig =
        std::fs::read_to_string(&sig_path).map_err(|e| format!("{}: {e}", sig_path.display()))?;
    key.verify(&list, &sig).map_err(|e| e.to_string())?;
    Ok(format!("{} key(s) checked", public_keys.len()))
}

fn parse_secret(text: &str) -> Result<SigningKey, String> {
    let body = text
        .trim()
        .strip_prefix(SECRET_PREFIX)
        .ok_or_else(|| format!("not a private key file (expected `{SECRET_PREFIX}` prefix)"))?;
    let bytes = STANDARD
        .decode(body.trim())
        .map_err(|_| "the private key is not valid base64".to_string())?;
    let seed: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "the private key is not 32 bytes".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_verifies_folder() {
        let root = std::env::temp_dir().join(format!("wt-updater-kg-{}", std::process::id()));
        let fake_repo = root.join("repo");
        let outside = root.join("outside");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&fake_repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        // Refuses writing inside repo
        assert!(generate_keypair(&fake_repo, &fake_repo.join("key.txt")).is_err());

        let key_path = outside.join("update.key");
        let pub_key = generate_keypair(&fake_repo, &key_path).unwrap();
        let secret = std::fs::read_to_string(&key_path).unwrap();

        let sums_dir = outside.join("release");
        std::fs::create_dir_all(&sums_dir).unwrap();
        std::fs::write(
            sums_dir.join(SUMS_FILE),
            "0000000000000000000000000000000000000000000000000000000000000000  app.exe\n",
        )
        .unwrap();

        let signed_pub = sign_folder(&sums_dir, &secret).unwrap();
        assert_eq!(signed_pub, pub_key);
        assert!(verify_folder(&sums_dir, &[&pub_key]).is_ok());

        let _ = std::fs::remove_dir_all(&root);
    }
}
