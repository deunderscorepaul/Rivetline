//! Parsing GitHub Releases API payloads and static `latest.json` manifests.

use serde_json::Value;

use crate::error::UpdateError;
use crate::target::{Asset, Kind, Target};
use crate::version::Version;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub published: Option<String>,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn parse(v: &Value, allow_prerelease: bool) -> Option<Release> {
        if v.get("draft").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let tag = v
            .get("tag_name")
            .or_else(|| v.get("tag"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let version = version_of(tag)?;
        let prerelease = v
            .get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || !version.is_release();
        if prerelease && !allow_prerelease {
            return None;
        }
        let notes = v
            .get("body")
            .or_else(|| v.get("notes"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(200_000)
            .collect::<String>();
        let assets = v
            .get("assets")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(asset_of).collect())
            .unwrap_or_default();
        Some(Release {
            version,
            tag: tag.to_string(),
            title: v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(tag)
                .trim()
                .to_string(),
            notes,
            published: v
                .get("published_at")
                .or_else(|| v.get("date"))
                .and_then(Value::as_str)
                .map(|s| s.chars().take(10).collect()),
            prerelease,
            assets,
        })
    }

    pub fn best_asset(&self, target: &Target, portable: bool) -> Option<&Asset> {
        let ours = |name: &str| {
            if portable {
                target.matches_portable(name)
            } else {
                target.matches_name(name)
            }
        };
        self.assets
            .iter()
            .filter(|a| a.kind != Kind::Checksums && ours(&a.name))
            .min_by_key(|a| (a.kind.rank(), a.size))
    }

    pub fn checksum_asset(&self) -> Option<&Asset> {
        self.assets.iter().find(|a| a.kind == Kind::Checksums)
    }
}

pub fn version_of(tag: &str) -> Option<Version> {
    Version::parse(tag).ok()
}

fn asset_of(v: &Value) -> Option<Asset> {
    let name = v.get("name").and_then(Value::as_str)?.trim();
    let url = v
        .get("browser_download_url")
        .or_else(|| v.get("url"))
        .and_then(Value::as_str)?
        .trim();
    if url.is_empty() {
        return None;
    }
    let size = v.get("size").and_then(Value::as_u64).unwrap_or(0);
    let sha256 = v
        .get("sha256")
        .and_then(Value::as_str)
        .or_else(|| {
            v.get("digest")
                .and_then(Value::as_str)
                .and_then(|d| d.strip_prefix("sha256:"))
        })
        .map(str::trim)
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    Asset::new(name, url, size, sha256)
}

pub fn newest(body: &str, allow_prerelease: bool) -> Result<Release, UpdateError> {
    let json: Value = serde_json::from_str(body).map_err(|e| UpdateError::Parse(e.to_string()))?;
    let list: Vec<&Value> = match &json {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => match json.get("releases").and_then(Value::as_array) {
            Some(items) => items.iter().collect(),
            None => vec![&json],
        },
        _ => return Err(UpdateError::Parse("not a release list".into())),
    };
    list.iter()
        .filter_map(|v| Release::parse(v, allow_prerelease))
        .max_by(|a, b| a.version.cmp(&b.version))
        .ok_or_else(|| UpdateError::Parse("the release list holds no release of this app".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_release(tag: &str, prerelease: bool, assets: &[(&str, &str, u64)]) -> Value {
        serde_json::json!({
            "tag_name": tag,
            "name": format!("Rivetline {tag}"),
            "body": "### Fixed\n- something",
            "published_at": "2026-12-28T10:00:00Z",
            "prerelease": prerelease,
            "draft": false,
            "assets": assets.iter().map(|(n, u, s)| {
                serde_json::json!({"name": n, "browser_download_url": u, "size": s})
            }).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn picks_highest_semver_and_prefers_installer_over_archive() {
        let feed = serde_json::json!([
            api_release(
                "v0.1.4",
                false,
                &[(
                    "Rivetline-v0.1.4-windows-x86_64-setup.exe",
                    "https://x/14",
                    10
                )]
            ),
            api_release(
                "v0.2.0",
                false,
                &[
                    ("rivetline-v0.2.0-windows-x86_64.zip", "https://x/z", 30),
                    (
                        "Rivetline-v0.2.0-windows-x86_64-setup.exe",
                        "https://x/exe",
                        40
                    ),
                    ("SHA256SUMS.txt", "https://x/sums", 2),
                ]
            ),
            api_release(
                "v0.3.0-rc.1",
                true,
                &[(
                    "Rivetline-v0.3.0-rc.1-windows-x86_64-setup.exe",
                    "https://x/rc",
                    50
                )]
            ),
            api_release(
                "nightly",
                false,
                &[(
                    "Rivetline-nightly-windows-x86_64-setup.exe",
                    "https://x/n",
                    1
                )]
            ),
        ])
        .to_string();

        let stable = newest(&feed, false).unwrap();
        assert_eq!(stable.version.to_text(), "0.2.0");
        let win = Target::of("windows", "x86_64").unwrap();
        assert_eq!(stable.best_asset(&win, false).unwrap().kind, Kind::SetupExe);
        assert_eq!(stable.best_asset(&win, true).unwrap().kind, Kind::Archive);
        assert_eq!(stable.checksum_asset().unwrap().name, "SHA256SUMS.txt");

        let with_pre = newest(&feed, true).unwrap();
        assert_eq!(with_pre.version.to_text(), "0.3.0-rc.1");
    }

    #[test]
    fn parses_static_latest_json_manifest() {
        let sha = "ab".repeat(32);
        let manifest = serde_json::json!({
            "version": "0.2.0",
            "name": "Rivetline v0.2.0",
            "pub_date": "2026-12-28T00:00:00Z",
            "notes": "Release notes",
            "releases": [{
                "tag": "v0.2.0",
                "name": "Rivetline v0.2.0",
                "notes": "Release notes",
                "date": "2026-12-28",
                "prerelease": false,
                "assets": [{
                    "name": "Rivetline-v0.2.0-macos-arm64.dmg",
                    "url": "https://x/dmg",
                    "size": 15000000,
                    "sha256": sha
                }]
            }]
        })
        .to_string();

        let r = newest(&manifest, false).unwrap();
        assert_eq!(r.version.to_text(), "0.2.0");
        assert_eq!(r.published.as_deref(), Some("2026-12-28"));
        assert_eq!(r.assets[0].kind, Kind::Dmg);
        assert_eq!(r.assets[0].sha256.as_deref(), Some(sha.as_str()));
    }

    #[test]
    fn rejects_invalid_and_draft_feeds() {
        assert!(matches!(
            newest("not json", false),
            Err(UpdateError::Parse(_))
        ));
        assert!(matches!(newest("[]", false), Err(UpdateError::Parse(_))));
        let draft =
            serde_json::json!([{"tag_name": "v9.9.9", "draft": true, "assets": []}]).to_string();
        assert!(newest(&draft, false).is_err());
    }
}
