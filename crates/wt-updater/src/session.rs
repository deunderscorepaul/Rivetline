//! Non-blocking updater session & persistent user preferences (`updates.json`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::check::{Cache, Checked, Options, Update, release_page_url};
use crate::download::{Downloaded, download, recheck, stage_dir};
use crate::install::{CopyKind, copy_kind, install};
use crate::signature::UpdateKey;
use crate::target::{Kind, Target};
use crate::version::Version;
use crate::{DISPLAY_NAME, ENV_PREFIX, REPOSITORY};

pub const DISABLE_ENV: &str = "DISABLE_UPDATES";
const SETTINGS_FILE: &str = "updates.json";
const SETTINGS_VERSION: u32 = 1;

pub fn disabled_by_env() -> bool {
    let key = format!("{ENV_PREFIX}_{DISABLE_ENV}");
    disabled_by_value(std::env::var(&key).ok().as_deref())
}

pub fn disabled_by_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

pub fn config_dir() -> Option<PathBuf> {
    let override_key = format!("{ENV_PREFIX}_CONFIG_DIR");
    if let Some(dir) = std::env::var_os(&override_key).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    dirs::config_dir().map(|d| d.join(DISPLAY_NAME))
}

pub fn default_stage_dir() -> PathBuf {
    let override_key = format!("{ENV_PREFIX}_CONFIG_DIR");
    if let Some(dir) = std::env::var_os(&override_key).filter(|v| !v.is_empty()) {
        return stage_dir(&PathBuf::from(dir));
    }
    dirs::cache_dir()
        .map(|d| stage_dir(&d.join(DISPLAY_NAME)))
        .or_else(|| config_dir().map(|d| stage_dir(&d)))
        .unwrap_or_else(|| stage_dir(&std::env::temp_dir().join(DISPLAY_NAME)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    /// Opt-in startup update check (default `false`, matching ChromaForge).
    pub check_at_startup: bool,
    pub prerelease: bool,
    pub seen_version: Option<SeenVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenVersion {
    pub version: String,
    pub skipped: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SettingsFile {
    version: u32,
    updates: Prefs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Available {
    pub version: String,
    pub current: String,
    pub title: String,
    pub tag: String,
    pub published: Option<String>,
    pub notes: String,
    pub file: String,
    pub size: u64,
    pub action: String,
    pub kind: Kind,
    pub offers_install: bool,
    pub url: String,
    pub sha256: Option<String>,
}

impl Available {
    fn of(u: &Update, copy: &CopyKind) -> Self {
        let kind = u.asset.kind;
        let offers_install = crate::install::plan(kind, Path::new(""), &u.version.to_text(), copy)
            .restart
            != crate::install::Restart::Manual;
        Self {
            version: u.version.to_text(),
            current: u.current.to_text(),
            title: u.title.clone(),
            tag: u.tag.clone(),
            published: u.published.clone(),
            notes: u.notes.clone(),
            file: u.asset.name.clone(),
            size: u.asset.size,
            action: u.action.clone(),
            kind,
            offers_install,
            url: u.asset.url.clone(),
            sha256: u.sha256.clone(),
        }
    }

    fn to_update(&self) -> Update {
        Update {
            current: Version::parse(&self.current).unwrap_or_else(|_| Version::current()),
            version: Version::parse(&self.version).unwrap_or_else(|_| Version::current()),
            title: self.title.clone(),
            tag: self.tag.clone(),
            asset: crate::target::Asset {
                name: self.file.clone(),
                url: self.url.clone(),
                size: self.size,
                sha256: self.sha256.clone(),
                kind: self.kind,
            },
            sha256: self.sha256.clone(),
            published: self.published.clone(),
            notes: self.notes.clone(),
            action: self.action.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub version: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub file: String,
    pub kind: Kind,
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum CheckState {
    #[default]
    Never,
    Running,
    Current,
    Found(Box<Available>),
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum DownloadState {
    #[default]
    Idle,
    Running {
        bytes: u64,
        total: u64,
    },
    Ready(Box<Staged>),
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledOutcome {
    pub version: String,
    pub message: String,
    pub exit: bool,
}

struct DownloadJob {
    state: Arc<Mutex<DownloadState>>,
    cancel: Arc<AtomicBool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct UpdaterSession {
    prefs: Prefs,
    dir: Option<PathBuf>,
    stage: PathBuf,
    key: Option<UpdateKey>,
    copy: CopyKind,
    target: Option<Target>,
    manifest_url: Option<String>,
    extra_origin: Option<String>,
    cache: Cache,
    check: CheckState,
    download: DownloadState,
    installed: Option<InstalledOutcome>,
    checked_secs: Option<u64>,
    error: Option<String>,
    worker: Option<Receiver<Checked>>,
    job: Option<DownloadJob>,
}

impl Default for UpdaterSession {
    fn default() -> Self {
        Self::with_default_dirs()
    }
}

impl UpdaterSession {
    pub fn with_default_dirs() -> Self {
        Self::new(config_dir(), default_stage_dir())
    }

    pub fn new(dir: Option<PathBuf>, stage: PathBuf) -> Self {
        let prefs = dir.as_deref().map(load_prefs).unwrap_or_default();
        let copy = copy_kind();
        Self {
            prefs,
            dir,
            stage,
            key: UpdateKey::pinned(),
            copy,
            target: Target::current(),
            manifest_url: None,
            extra_origin: None,
            cache: Cache::default(),
            check: CheckState::Never,
            download: DownloadState::Idle,
            installed: None,
            checked_secs: None,
            error: None,
            worker: None,
            job: None,
        }
    }

    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    pub fn check_state(&self) -> &CheckState {
        &self.check
    }

    pub fn download_state(&self) -> &DownloadState {
        &self.download
    }

    pub fn installed(&self) -> Option<&InstalledOutcome> {
        self.installed.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn can_verify(&self) -> bool {
        self.key.is_some()
    }

    pub fn copy_kind(&self) -> &CopyKind {
        &self.copy
    }

    pub fn target(&self) -> Option<Target> {
        self.target
    }

    pub fn persistent(&self) -> bool {
        self.dir.is_some()
    }

    pub fn checking(&self) -> bool {
        matches!(self.check, CheckState::Running)
    }

    pub fn downloading(&self) -> bool {
        matches!(self.download, DownloadState::Running { .. })
    }

    pub fn available(&self) -> Option<&Available> {
        match &self.check {
            CheckState::Found(a) => Some(a),
            _ => None,
        }
    }

    pub fn staged(&self) -> Option<&Staged> {
        match &self.download {
            DownloadState::Ready(s) => Some(s),
            _ => None,
        }
    }

    pub fn already_seen(&self, version: &str) -> bool {
        self.prefs
            .seen_version
            .as_ref()
            .is_some_and(|s| s.version == version)
    }

    pub fn last_checked_ago_secs(&self) -> Option<i64> {
        self.checked_secs
            .map(|t| unix_now().saturating_sub(t) as i64)
    }

    pub fn release_page_url(&self) -> String {
        let tag = self.available().map(|a| a.tag.as_str());
        release_page_url(REPOSITORY, tag)
    }

    pub fn current_version(&self) -> String {
        Version::current().to_text()
    }

    pub fn platform_label(&self) -> String {
        match self.target {
            Some(t) => t.slug(),
            None => format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        }
    }

    pub fn options(&self) -> Options {
        Options {
            repo: REPOSITORY.to_string(),
            current: Version::current(),
            target: self.target,
            prerelease: self.prefs.prerelease,
            portable: matches!(self.copy, CopyKind::Zip { .. }),
            copy: self.copy.clone(),
            manifest_url: self.manifest_url.clone(),
            extra_origin: self.extra_origin.clone(),
        }
    }

    pub fn set_prefs(
        &mut self,
        check_at_startup: Option<bool>,
        prerelease: Option<bool>,
    ) -> Result<bool, String> {
        let before = self.prefs.clone();
        if let Some(v) = check_at_startup {
            self.prefs.check_at_startup = v;
        }
        if let Some(v) = prerelease {
            self.prefs.prerelease = v;
        }
        if self.prefs == before {
            return Ok(false);
        }
        if let Err(e) = self.save_prefs() {
            self.prefs = before;
            return Err(e);
        }
        if before.prerelease != self.prefs.prerelease && !self.checking() {
            self.check = CheckState::Never;
        }
        Ok(true)
    }

    pub fn skip_version(&mut self, version: &str) {
        self.prefs.seen_version = Some(SeenVersion {
            version: version.to_string(),
            skipped: true,
        });
        let _ = self.save_prefs();
    }

    pub fn start_check(&mut self, force: bool) -> Result<(), String> {
        if disabled_by_env() {
            return Err(format!(
                "Update checks are disabled by {ENV_PREFIX}_{DISABLE_ENV}."
            ));
        }
        if self.checking() {
            return Ok(());
        }
        let opts = self.options();
        if !force && let Some(cached) = self.cache.get(&opts) {
            self.apply_checked(cached);
            return Ok(());
        }
        if !self.cache.begin() {
            return Ok(());
        }
        self.check = CheckState::Running;
        self.error = None;
        self.installed = None;
        let (tx, rx) = std::sync::mpsc::channel();
        self.worker = Some(rx);
        std::thread::spawn(move || {
            let result = match crate::check::check(&opts, None, None) {
                Ok(Some(u)) => Checked::Found(Box::new(u)),
                Ok(None) => Checked::Current(opts.current.to_text()),
                Err(e) => Checked::Failed(e.to_string()),
            };
            let _ = tx.send(result);
        });
        Ok(())
    }

    pub fn start_download(&mut self) -> Result<(), String> {
        if self.downloading() {
            return Ok(());
        }
        let Some(avail) = self.available().cloned() else {
            return Err("No update is available to download.".into());
        };
        if !self.can_verify() {
            return Err(crate::error::NO_KEY.to_string());
        }
        let update = avail.to_update();
        let key = self.key.clone();
        let stage = self.stage.clone();
        let https_only = self.extra_origin.is_none();
        let state = Arc::new(Mutex::new(DownloadState::Running {
            bytes: 0,
            total: avail.size,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let state_bg = Arc::clone(&state);
        let cancel_bg = Arc::clone(&cancel);
        self.download = DownloadState::Running {
            bytes: 0,
            total: avail.size,
        };
        self.error = None;
        self.installed = None;
        self.job = Some(DownloadJob { state, cancel });
        std::thread::spawn(move || {
            let mut progress = |done: u64, total: Option<u64>| {
                *lock(&state_bg) = DownloadState::Running {
                    bytes: done,
                    total: total.unwrap_or(avail.size),
                };
            };
            let res = download(
                &update,
                key.as_ref(),
                &stage,
                https_only,
                Some(cancel_bg),
                Some(&mut progress),
            );
            *lock(&state_bg) = match res {
                Ok(got) => DownloadState::Ready(Box::new(Staged {
                    version: avail.version,
                    path: got.path,
                    bytes: got.bytes,
                    sha256: got.sha256,
                    file: got.name,
                    kind: avail.kind,
                    notes: avail.notes,
                })),
                Err(crate::error::UpdateError::Cancelled) => DownloadState::Cancelled,
                Err(e) => DownloadState::Failed(e.to_string()),
            };
        });
        Ok(())
    }

    pub fn cancel_download(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn install_staged(&mut self) -> Result<InstalledOutcome, String> {
        let Some(staged) = self.staged().cloned() else {
            return Err("No verified update is ready to install.".into());
        };
        let dl = Downloaded {
            path: staged.path.clone(),
            bytes: staged.bytes,
            sha256: staged.sha256.clone(),
            name: staged.file.clone(),
        };
        recheck(&dl).map_err(|e| {
            self.download = DownloadState::Failed(e.to_string());
            self.error = Some(e.to_string());
            e.to_string()
        })?;
        let outcome = install(staged.kind, &dl, &staged.version).map_err(|e| e.to_string())?;
        let info = InstalledOutcome {
            version: staged.version,
            message: outcome.message,
            exit: outcome.exit,
        };
        self.installed = Some(info.clone());
        Ok(info)
    }

    /// Poll background check/download threads; returns `true` if any state changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;

        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Ok(checked) => {
                    self.worker = None;
                    self.cache.end();
                    let opts = self.options();
                    self.cache.put(&opts, checked.clone());
                    self.apply_checked(checked);
                    self.checked_secs = Some(unix_now());
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.cache.end();
                    self.check = CheckState::Never;
                    self.error = Some("The update check stopped unexpectedly.".into());
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(job) = &self.job {
            let next = lock(&job.state).clone();
            if next != self.download {
                self.download = next.clone();
                if let DownloadState::Failed(ref msg) = next {
                    self.error = Some(msg.clone());
                }
                changed = true;
            }
            if !matches!(next, DownloadState::Running { .. }) {
                self.job = None;
            }
        }

        changed
    }

    fn apply_checked(&mut self, checked: Checked) {
        match checked {
            Checked::Found(u) => {
                self.check = CheckState::Found(Box::new(Available::of(&u, &self.copy)));
                self.error = None;
            }
            Checked::Current(_) => {
                self.check = CheckState::Current;
                self.error = None;
            }
            Checked::Failed(msg) => {
                self.check = CheckState::Never;
                self.error = Some(msg);
            }
        }
    }

    fn save_prefs(&self) -> Result<(), String> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let path = dir.join(SETTINGS_FILE);
        let file = SettingsFile {
            version: SETTINGS_VERSION,
            updates: self.prefs.clone(),
        };
        let text =
            serde_json::to_vec_pretty(&file).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", path.display()))?;
        let part = dir.join(format!("{SETTINGS_FILE}.part"));
        std::fs::write(&part, text)
            .and_then(|()| std::fs::rename(&part, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&part);
                format!("{}: {e}", path.display())
            })
    }
}

fn load_prefs(dir: &Path) -> Prefs {
    let path = dir.join(SETTINGS_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Prefs::default();
    };
    let Ok(file) = serde_json::from_str::<SettingsFile>(&text) else {
        return Prefs::default();
    };
    if file.version != 0 && file.version != SETTINGS_VERSION {
        return Prefs::default();
    }
    file.updates
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_env_parsing() {
        for on in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(disabled_by_value(Some(on)), "{on}");
        }
        for off in ["0", "false", "no", "", "maybe"] {
            assert!(!disabled_by_value(Some(off)), "{off}");
        }
        assert!(!disabled_by_value(None));
    }

    #[test]
    fn prefs_round_trip_and_skip_version() {
        let dir = std::env::temp_dir().join(format!("wt-updater-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stage = dir.join("stage");
        let mut s = UpdaterSession::new(Some(dir.clone()), stage.clone());
        assert!(!s.prefs().check_at_startup);
        assert!(!s.prefs().prerelease);

        assert!(s.set_prefs(Some(true), Some(true)).unwrap());
        s.skip_version("0.2.0");

        let s2 = UpdaterSession::new(Some(dir.clone()), stage);
        assert!(s2.prefs().check_at_startup);
        assert!(s2.prefs().prerelease);
        assert!(s2.already_seen("0.2.0"));
        assert!(!s2.already_seen("0.2.1"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
