//! Fail-closed Ed25519 signature verification for release `SHA256SUMS.txt`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};

use crate::check::Update;
use crate::error::UpdateError;
use crate::target::Os;

pub const SUMS_FILE: &str = "SHA256SUMS.txt";
pub const SIG_FILE: &str = "SHA256SUMS.txt.sig";

/// Base64-encoded Ed25519 public keys trusted to sign `SHA256SUMS.txt`.
///
/// Generate a keypair with `rivetline-cli update-key new --out <outside-repo>/update.key`,
/// paste the printed public key here (multiple keys are allowed for rotation), and store the
/// private key contents in the GitHub Actions secret `UPDATE_SIGNING_KEY`.
///
/// When empty, the updater still checks for updates and links to the release page, and refuses
/// automatic downloads/installs (fail-closed).
pub const UPDATE_PUBLIC_KEYS: &[&str] = &["ddPbaza2pyjK+LH4BTa9heTMaFiESn1hX/p+K2k82SM="];

const MAX_SUMS_BYTES: u64 = 1024 * 1024;
const MAX_SIG_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateKey(Vec<VerifyingKey>);

impl UpdateKey {
    pub fn parse(text: &str) -> Result<UpdateKey, String> {
        Ok(UpdateKey(vec![parse_one(text)?]))
    }

    pub fn parse_list(texts: &[&str]) -> Result<UpdateKey, String> {
        if texts.is_empty() {
            return Err("no key".into());
        }
        let keys = texts
            .iter()
            .enumerate()
            .map(|(i, t)| parse_one(t).map_err(|e| format!("key {}: {e}", i + 1)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(UpdateKey(keys))
    }

    pub fn pinned() -> Option<UpdateKey> {
        UpdateKey::parse_list(UPDATE_PUBLIC_KEYS).ok()
    }

    pub fn to_text(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|k| STANDARD.encode(k.as_bytes()))
            .collect()
    }

    pub fn verify(&self, list: &[u8], signature: &str) -> Result<(), UpdateError> {
        let raw = STANDARD.decode(signature.trim()).map_err(|_| {
            UpdateError::Signature(format!("{SIG_FILE} is not a signature (not base64)"))
        })?;
        let raw: [u8; 64] = raw.as_slice().try_into().map_err(|_| {
            UpdateError::Signature(format!(
                "{SIG_FILE} is not a signature ({} bytes, not 64)",
                raw.len()
            ))
        })?;
        let signature = Signature::from_bytes(&raw);
        if self
            .0
            .iter()
            .any(|key| key.verify_strict(list, &signature).is_ok())
        {
            return Ok(());
        }
        Err(UpdateError::Signature(format!(
            "{SUMS_FILE} is not signed by this app's update key (the list or its signature was changed, or another key signed it)"
        )))
    }
}

fn parse_one(text: &str) -> Result<VerifyingKey, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("no key".into());
    }
    if text.contains(':') {
        return Err("this is not a public key (a private key file was pasted?)".into());
    }
    let bytes = STANDARD
        .decode(text)
        .map_err(|e| format!("not base64: {e}"))?;
    let bytes: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| format!("{} bytes, not 32", bytes.len()))?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| "not an ed25519 public key".to_string())
}

pub fn sibling(url: &str, name: &str) -> Option<String> {
    let path = url.trim().split(['?', '#']).next().unwrap_or("");
    let (dir, file) = path.rsplit_once('/')?;
    if file.is_empty() || dir.ends_with('/') || !dir.contains("://") {
        return None;
    }
    Some(format!("{dir}/{name}"))
}

pub fn signed_sha256(
    update: &Update,
    key: &UpdateKey,
    https_only: bool,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<String, UpdateError> {
    let (Some(sums_url), Some(sig_url)) = (
        sibling(&update.asset.url, SUMS_FILE),
        sibling(&update.asset.url, SIG_FILE),
    ) else {
        return Err(UpdateError::Signature(format!(
            "the release's {SUMS_FILE} cannot be located from the file's address"
        )));
    };
    let list = crate::http::get_bytes(&sums_url, MAX_SUMS_BYTES, https_only, cancel.clone())
        .map_err(|e| match e {
            UpdateError::Cancelled => e,
            e => UpdateError::Signature(format!(
                "the release's checksum list ({SUMS_FILE}) could not be read: {e}"
            )),
        })?;
    let signature = match crate::http::get_bytes(&sig_url, MAX_SIG_BYTES, https_only, cancel) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(UpdateError::Http { code: 404, .. }) => {
            return Err(UpdateError::Signature(format!(
                "the release's checksum list is not signed ({SIG_FILE} is missing)"
            )));
        }
        Err(UpdateError::Cancelled) => return Err(UpdateError::Cancelled),
        Err(e) => {
            return Err(UpdateError::Signature(format!(
                "the checksum list's signature ({SIG_FILE}) could not be read: {e}"
            )));
        }
    };
    key.verify(&list, &signature)?;
    let name = crate::download::safe_file_name(&update.asset.name)?;
    let version = update.version.to_text();
    if !names_version(&name, &version) {
        return Err(UpdateError::Signature(format!(
            "{name} is not version {version} (its name doesn't carry that version): the release's files belong to another release"
        )));
    }
    let text = String::from_utf8_lossy(&list);
    crate::checksum::lookup(&text, &name).ok_or_else(|| {
        UpdateError::Signature(format!(
            "the release's signed {SUMS_FILE} does not list {name}"
        ))
    })
}

/// Anti-replay check: asset filename must contain `-<version>-<os>-` or `-v<version>-<os>-`
/// as a whole token so a signed older release cannot be served under a newer tag.
pub fn names_version(name: &str, version: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let version = version.trim().to_ascii_lowercase();
    let version = version.strip_prefix('v').unwrap_or(&version);
    if version.is_empty() {
        return false;
    }
    let tokens = [format!("-{version}-"), format!("-v{version}-")];
    tokens.iter().any(|token| {
        name.match_indices(token).any(|(at, _)| {
            let rest = name
                .get(at.saturating_add(token.len())..)
                .unwrap_or_default();
            at > 0
                && [Os::Windows, Os::Macos, Os::Linux].iter().any(|os| {
                    rest.strip_prefix(os.slug())
                        .is_some_and(|r| r.starts_with('-'))
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};

    fn test_key(seed: u8) -> (SigningKey, UpdateKey) {
        let signing = SigningKey::from_bytes(&[seed; 32]);
        let public =
            UpdateKey::parse(&STANDARD.encode(signing.verifying_key().as_bytes())).unwrap();
        (signing, public)
    }

    fn sign(key: &SigningKey, list: &[u8]) -> String {
        STANDARD.encode(key.sign(list).to_bytes())
    }

    const LIST: &[u8] =
        b"aa11bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff00112233  Rivetline-v0.2.0-windows-x86_64-setup.exe\n";

    #[test]
    fn names_version_accepts_rivetline_tokens_and_rejects_spoofs() {
        for (name, ver) in [
            ("Rivetline-v0.2.0-windows-x86_64-setup.exe", "0.2.0"),
            ("rivetline-v0.2.0-windows-x86_64.zip", "0.2.0"),
            ("Rivetline-v0.2.0-macos-arm64.dmg", "0.2.0"),
            ("rivetline-0.2.0-linux-x86_64.AppImage", "0.2.0"),
            ("Rivetline-v0.3.0-rc.1-macos-arm64.dmg", "0.3.0-rc.1"),
        ] {
            assert!(names_version(name, ver), "{name} should match {ver}");
        }
        for (name, ver) in [
            ("Rivetline-v0.1.5-windows-x86_64-setup.exe", "0.2.0"),
            ("Rivetline-v0.2.0-rc.1-windows-x86_64-setup.exe", "0.2.0"),
            ("Rivetline-v0.2.01-windows-x86_64-setup.exe", "0.2.0"),
            ("Rivetline-v10.2.0-windows-x86_64-setup.exe", "0.2.0"),
            ("-v0.2.0-windows-x86_64-setup.exe", "0.2.0"),
            ("Rivetline-v0.2.0.exe", "0.2.0"),
            ("Rivetline-windows-x86_64-setup.exe", "0.2.0"),
        ] {
            assert!(!names_version(name, ver), "{name} must not match {ver}");
        }
    }

    #[test]
    fn verifies_with_any_listed_key_and_rejects_tampering() {
        let (old, old_pub) = test_key(7);
        let (new, new_pub) = test_key(8);
        let (other, _) = test_key(9);
        let both =
            UpdateKey::parse_list(&[&new_pub.to_text().join(""), &old_pub.to_text().join("")])
                .unwrap();
        assert!(both.verify(LIST, &sign(&old, LIST)).is_ok());
        assert!(
            both.verify(LIST, &format!("{}\n", sign(&new, LIST)))
                .is_ok()
        );
        assert!(both.verify(LIST, &sign(&other, LIST)).is_err());

        let mut tampered = LIST.to_vec();
        tampered[0] = b'b';
        assert!(old_pub.verify(&tampered, &sign(&old, LIST)).is_err());
        assert!(old_pub.verify(LIST, "").is_err());
        assert!(old_pub.verify(LIST, "not base64 !").is_err());
        assert!(old_pub.verify(LIST, &STANDARD.encode([1u8; 63])).is_err());
    }

    #[test]
    fn pinned_keys_always_parse_if_non_empty() {
        if let Err(why) = UpdateKey::parse_list(UPDATE_PUBLIC_KEYS) {
            assert!(
                UPDATE_PUBLIC_KEYS.is_empty(),
                "UPDATE_PUBLIC_KEYS must contain valid base64 Ed25519 public keys: {why}"
            );
        }
    }
}
