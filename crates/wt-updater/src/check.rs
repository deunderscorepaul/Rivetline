//! Release feed checks, origin pinning, and memoized check cache.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::REPOSITORY;
use crate::error::UpdateError;
use crate::install::CopyKind;
use crate::release::{self, Release};
use crate::target::{Asset, Kind, Target};
use crate::version::Version;

const MAX_FEED_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const REUSE_AFTER: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub repo: String,
    pub current: Version,
    pub target: Option<Target>,
    pub prerelease: bool,
    pub portable: bool,
    pub copy: CopyKind,
    /// Optional feed override (`https://` required unless under `extra_origin`).
    pub manifest_url: Option<String>,
    /// Tests only: allow one local HTTP origin (e.g. `http://127.0.0.1:12345`).
    pub extra_origin: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        let copy = crate::install::copy_kind();
        let portable = matches!(copy, CopyKind::Zip { .. });
        Options {
            repo: REPOSITORY.to_string(),
            current: Version::current(),
            target: Target::current(),
            prerelease: false,
            portable,
            copy,
            manifest_url: None,
            extra_origin: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub current: Version,
    pub version: Version,
    pub title: String,
    pub tag: String,
    pub asset: Asset,
    /// Informational only; downloads verify strictly against the signed `SHA256SUMS.txt`.
    pub sha256: Option<String>,
    pub published: Option<String>,
    pub notes: String,
    pub action: String,
}

impl Update {
    pub fn version_text(&self) -> String {
        self.version.to_text()
    }
}

pub fn check(
    opts: &Options,
    feed: Option<&str>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<Update>, UpdateError> {
    let Some(target) = opts.target else {
        return Err(UpdateError::Unsupported(format!(
            "there is no automatic update for this build ({} {}); open the releases page to download manually",
            std::env::consts::OS,
            std::env::consts::ARCH
        )));
    };
    let body = match feed {
        Some(text) => text.to_string(),
        None => fetch_feed(opts, cancel.clone())?,
    };
    let release = release::newest(&body, opts.prerelease)?;
    from_release(opts, target, release, cancel)
}

pub fn from_release(
    opts: &Options,
    target: Target,
    mut release: Release,
    _cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<Update>, UpdateError> {
    if release.version <= opts.current {
        return Ok(None);
    }
    for offered in [
        release.best_asset(&target, opts.portable),
        release.checksum_asset(),
    ]
    .into_iter()
    .flatten()
    {
        release_file(opts, &offered.url)?;
    }
    release
        .assets
        .retain(|a| release_file(opts, &a.url) == Ok(true));
    let Some(asset) = release.best_asset(&target, opts.portable).cloned() else {
        return Err(UpdateError::NoAssetFor {
            version: release.version.to_text(),
            target: target.slug(),
        });
    };
    let sha256 = asset.sha256.clone();
    let action = if opts.portable && asset.kind == Kind::Archive && opts.copy.swappable() {
        "download it, replace this copy's files with the new ones and start the app again".into()
    } else if opts.portable && asset.kind == Kind::Archive {
        "download it and open the folder it is in, so you can unpack it over this copy".into()
    } else {
        target.describe()
    };
    Ok(Some(Update {
        current: opts.current.clone(),
        version: release.version,
        title: release.title,
        tag: release.tag,
        asset,
        sha256,
        published: release.published,
        notes: release.notes,
        action,
    }))
}

fn fetch_feed(opts: &Options, cancel: Option<Arc<AtomicBool>>) -> Result<String, UpdateError> {
    let https_only = opts.extra_origin.is_none();
    if let Some(url) = &opts.manifest_url {
        if under_test_origin(opts, url).is_none() {
            require_https(url, "the release feed")?;
        }
        let bytes = crate::http::get_bytes(url, MAX_FEED_BYTES, https_only, cancel)?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    if opts.prerelease {
        match crate::http::get_bytes(&api_url(&opts.repo), MAX_FEED_BYTES, true, cancel.clone()) {
            Ok(bytes) => return Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(UpdateError::Http {
                code: 403 | 429, ..
            }) => {}
            Err(e) => return Err(e),
        }
    }
    match crate::http::get_bytes(
        &manifest_url(&opts.repo),
        MAX_FEED_BYTES,
        true,
        cancel.clone(),
    ) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(UpdateError::Http { code: 404, .. }) => {
            let bytes = crate::http::get_bytes(&api_url(&opts.repo), MAX_FEED_BYTES, true, cancel)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }
        Err(e) => Err(e),
    }
}

fn owner_name(repo: &str) -> &str {
    let r = repo.trim();
    let r = ["https://github.com/", "http://github.com/", "github.com/"]
        .iter()
        .find_map(|p| r.strip_prefix(p))
        .unwrap_or(r);
    let r = r.trim_matches('/');
    r.strip_suffix(".git").unwrap_or(r)
}

pub fn manifest_url(repo: &str) -> String {
    format!(
        "https://github.com/{}/releases/latest/download/latest.json",
        owner_name(repo)
    )
}

pub fn api_url(repo: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/releases?per_page=30",
        owner_name(repo)
    )
}

pub fn release_download_prefix(repo: &str) -> String {
    format!("https://github.com/{}/releases/download/", owner_name(repo))
}

pub fn release_page_url(repo: &str, tag: Option<&str>) -> String {
    let base = format!("https://github.com/{}/releases", owner_name(repo));
    match tag {
        Some(t) if !t.trim().is_empty() => format!("{base}/tag/{}", t.trim()),
        _ => base,
    }
}

pub fn network_unreachable() -> bool {
    crate::http::network_unreachable()
}

fn release_file(opts: &Options, url: &str) -> Result<bool, UpdateError> {
    if let Some(rest) = under_test_origin(opts, url) {
        return Ok(plain_path(rest));
    }
    require_https(url, "the update's file")?;
    let prefix = release_download_prefix(&opts.repo);
    Ok(strip_prefix_ignore_case(url.trim(), &prefix).is_some_and(plain_path))
}

fn under_test_origin<'a>(opts: &Options, url: &'a str) -> Option<&'a str> {
    let origin = opts
        .extra_origin
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty())?;
    let origin = origin.trim_end_matches('/');
    let rest = strip_prefix_ignore_case(url.trim(), origin)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        text.get(prefix.len()..)
    } else {
        None
    }
}

fn plain_path(rest: &str) -> bool {
    let path = rest.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    !lower.contains('\\')
        && !lower.contains("%2e")
        && !lower.contains("%2f")
        && !lower.contains("%5c")
        && !path.split('/').any(|seg| seg == "." || seg == "..")
}

pub(crate) fn require_https(url: &str, what: &str) -> Result<(), UpdateError> {
    if strip_prefix_ignore_case(url.trim(), "https://").is_some() {
        return Ok(());
    }
    let shown: String = url.trim().chars().take(200).collect();
    Err(UpdateError::Insecure(format!("{what} at {shown}")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Found(Box<Update>),
    Current(String),
    Failed(String),
}

#[derive(Default)]
pub struct Cache {
    last: Mutex<Option<(Instant, Options, Checked)>>,
    running: AtomicBool,
}

impl Cache {
    pub fn get(&self, opts: &Options) -> Option<Checked> {
        let guard = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_ref() {
            Some((when, had, result)) if had == opts && when.elapsed() < REUSE_AFTER => {
                Some(result.clone())
            }
            _ => None,
        }
    }

    pub fn put(&self, opts: &Options, result: Checked) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), opts.clone(), result));
    }

    pub fn begin(&self) -> bool {
        !self.running.swap(true, Ordering::SeqCst)
    }

    pub fn end(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::Os;

    fn opts() -> Options {
        Options {
            repo: REPOSITORY.to_string(),
            current: Version::parse("0.1.5").unwrap(),
            target: Some(Target {
                os: Os::Windows,
                arch: "x86_64",
            }),
            prerelease: false,
            portable: false,
            copy: CopyKind::Other,
            manifest_url: None,
            extra_origin: None,
        }
    }

    fn on_release(file: &str) -> String {
        format!("https://github.com/{REPOSITORY}/releases/download/v0.2.0/{file}")
    }

    #[test]
    fn feed_urls_match_repository() {
        assert_eq!(
            manifest_url(REPOSITORY),
            format!("https://github.com/{REPOSITORY}/releases/latest/download/latest.json")
        );
        assert_eq!(
            api_url(REPOSITORY),
            format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=30")
        );
        assert_eq!(
            release_page_url(REPOSITORY, Some("v0.2.0")),
            format!("https://github.com/{REPOSITORY}/releases/tag/v0.2.0")
        );
    }

    #[test]
    fn refuses_plain_http_and_foreign_origins_and_traversal() {
        let http_feed = Options {
            manifest_url: Some("http://127.0.0.1:1/latest.json".into()),
            ..opts()
        };
        assert!(matches!(
            check(&http_feed, None, None),
            Err(UpdateError::Insecure(_))
        ));

        let http_asset = serde_json::json!([{
            "tag_name": "v0.2.0",
            "assets": [{
                "name": "Rivetline-v0.2.0-windows-x86_64-setup.exe",
                "browser_download_url": "http://github.com/deunderscorepaul/Rivetline/releases/download/v0.2.0/Rivetline-v0.2.0-windows-x86_64-setup.exe",
                "size": 100
            }]
        }])
        .to_string();
        assert!(matches!(
            check(&opts(), Some(&http_asset), None),
            Err(UpdateError::Insecure(_))
        ));

        for bad_url in [
            "https://example.invalid/Rivetline-v0.2.0-windows-x86_64-setup.exe".to_string(),
            "https://github.com/other/repo/releases/download/v0.2.0/Rivetline-v0.2.0-windows-x86_64-setup.exe".to_string(),
            on_release("../../../../other/repo/releases/download/v1/Rivetline-v0.2.0-windows-x86_64-setup.exe"),
            on_release("%2e%2e/%2e%2e/Rivetline-v0.2.0-windows-x86_64-setup.exe"),
        ] {
            let body = serde_json::json!([{
                "tag_name": "v0.2.0",
                "assets": [{
                    "name": "Rivetline-v0.2.0-windows-x86_64-setup.exe",
                    "browser_download_url": bad_url,
                    "size": 100
                }]
            }])
            .to_string();
            assert!(
                matches!(
                    check(&opts(), Some(&body), None),
                    Err(UpdateError::NoAssetFor { .. })
                ),
                "should reject {bad_url}"
            );
        }
    }

    #[test]
    fn finds_newer_release_and_skips_same_or_older() {
        let body = serde_json::json!([{
            "tag_name": "v0.2.0",
            "name": "Rivetline v0.2.0",
            "body": "Changes",
            "published_at": "2026-12-28T12:00:00Z",
            "assets": [{
                "name": "Rivetline-v0.2.0-windows-x86_64-setup.exe",
                "browser_download_url": on_release("Rivetline-v0.2.0-windows-x86_64-setup.exe"),
                "size": 12345
            }]
        }])
        .to_string();
        let u = check(&opts(), Some(&body), None).unwrap().unwrap();
        assert_eq!(u.version.to_text(), "0.2.0");
        assert_eq!(u.asset.kind, Kind::SetupExe);

        let newer = Options {
            current: Version::parse("0.2.0").unwrap(),
            ..opts()
        };
        assert!(check(&newer, Some(&body), None).unwrap().is_none());
    }

    #[test]
    fn cache_memoizes_and_serializes_checks() {
        let c = Cache::default();
        let o = opts();
        assert!(c.get(&o).is_none());
        c.put(&o, Checked::Current("0.1.5".into()));
        assert_eq!(c.get(&o), Some(Checked::Current("0.1.5".into())));
        assert!(c.begin());
        assert!(!c.begin());
        c.end();
        assert!(c.begin());
    }
}
