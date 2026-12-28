//! `SHA256SUMS.txt` lookup.

pub fn lookup(text: &str, name: &str) -> Option<String> {
    let want = name.trim();
    if want.is_empty() {
        return None;
    }
    for line in text.lines().take(4_000) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if !is_sha256(digest) {
            continue;
        }
        let file = rest
            .trim_start()
            .strip_prefix('*')
            .unwrap_or(rest.trim_start())
            .trim();
        if file == want
            || file.rsplit('/').next() == Some(want)
            || file.rsplit('\\').next() == Some(want)
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "aa11bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff00112233";

    #[test]
    fn finds_checksum_by_name_or_path() {
        let upper = SHA.to_ascii_uppercase();
        let text = format!(
            "# Rivetline v0.2.0\n\
             deadbeef  short.exe\n\
             {SHA} *Rivetline-v0.2.0-windows-x86_64-setup.exe\n\
             {upper}  dist/Rivetline-v0.2.0-macos-arm64.dmg\n"
        );
        assert_eq!(lookup(&text, "short.exe"), None);
        assert_eq!(
            lookup(&text, "Rivetline-v0.2.0-windows-x86_64-setup.exe").as_deref(),
            Some(SHA)
        );
        assert_eq!(
            lookup(&text, "Rivetline-v0.2.0-macos-arm64.dmg").as_deref(),
            Some(SHA)
        );
        assert_eq!(lookup(&text, "missing.zip"), None);
        assert_eq!(lookup(&text, ""), None);
    }
}
