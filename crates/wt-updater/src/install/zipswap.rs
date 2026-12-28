//! Atomic Windows portable-zip in-place self-updater with rollback manifest.

use std::fs::{self, File, TryLockError};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::UpdateError;

pub const OLD_SUFFIX: &str = ".update-old";
pub const FAILED_SUFFIX: &str = ".update-failed";
pub const AFTER_UPDATE: &str = "AFTER_UPDATE";
const LOCK_SUFFIX: &str = ".lock";
const TMP_SUFFIX: &str = ".tmp";
const MAX_ENTRIES: usize = 4096;
const MAX_UNPACKED: u64 = 4 << 30;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const RETRY_FOR: Duration = Duration::from_secs(3);
const LEFTOVER_WAIT: Duration = Duration::from_secs(10);
const RETRY_PAUSE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Go,
    Exit,
}

fn folded(name: &str) -> String {
    name.to_lowercase()
}

fn stem(exe_name: &str) -> String {
    Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn stage_prefix(exe_name: &str) -> String {
    format!(".{}-update-", stem(exe_name))
}

pub fn manifest_path(dir: &Path, exe_name: &str) -> PathBuf {
    dir.join(format!(".{}-update.json", stem(exe_name)))
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    file.with_file_name(name)
}

fn old_path(file: &Path) -> PathBuf {
    with_suffix(file, OLD_SUFFIX)
}

fn failed_path(file: &Path) -> PathBuf {
    with_suffix(file, FAILED_SUFFIX)
}

fn install_error(what: impl std::fmt::Display) -> UpdateError {
    UpdateError::Install(what.to_string())
}

pub fn writable(dir: &Path, exe_name: &str) -> bool {
    let probe = dir.join(format!(
        "{}probe-{}",
        stage_prefix(exe_name),
        std::process::id()
    ));
    match File::options().write(true).create_new(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn safe_name(part: &str) -> bool {
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    if part.is_empty() || part.ends_with('.') || part.ends_with(' ') {
        return false;
    }
    if part.chars().any(|c| {
        c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return false;
    }
    let base = folded(part.split('.').next().unwrap_or(part).trim_end());
    let numbered = |prefix: &str| {
        base.strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()))
    };
    !(RESERVED.contains(&base.as_str()) || numbered("com") || numbered("lpt"))
}

fn safe_relative(path: &Path) -> bool {
    path.components().count() > 0
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(safe_name)))
}

fn is_program(rel: &Path, exe_name: &str) -> bool {
    rel.components().count() == 1 && rel.to_string_lossy().eq_ignore_ascii_case(exe_name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Swapping,
    Swapped,
    Confirmed,
    Undone,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::Swapping => "swapping",
            State::Swapped => "swapped",
            State::Confirmed => "confirmed",
            State::Undone => "undone",
        }
    }

    fn parse(s: &str) -> Option<State> {
        [
            State::Swapping,
            State::Swapped,
            State::Confirmed,
            State::Undone,
        ]
        .into_iter()
        .find(|st| st.text() == s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Manifest {
    from: String,
    to: String,
    files: Vec<PathBuf>,
    added: Vec<PathBuf>,
    state: State,
}

impl Manifest {
    fn to_json(&self) -> String {
        let text = |list: &[PathBuf]| -> Vec<String> {
            list.iter()
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .collect()
        };
        json!({
            "from": self.from,
            "to": self.to,
            "files": text(&self.files),
            "added": text(&self.added),
            "state": self.state.text(),
        })
        .to_string()
    }

    fn paths(v: &Value) -> Option<Vec<PathBuf>> {
        let list = v.as_array()?;
        if list.len() > MAX_ENTRIES {
            return None;
        }
        list.iter()
            .map(|f| {
                let s = f.as_str()?;
                s.split('/')
                    .all(safe_name)
                    .then(|| s.split('/').collect::<PathBuf>())
            })
            .collect()
    }

    fn parse(text: &str) -> Option<Manifest> {
        let v: Value = serde_json::from_str(text).ok()?;
        let files = Manifest::paths(v.get("files")?)?;
        let added = Manifest::paths(v.get("added")?)?;
        if !added.iter().all(|a| files.contains(a)) {
            return None;
        }
        Some(Manifest {
            from: v.get("from")?.as_str()?.to_string(),
            to: v.get("to")?.as_str()?.to_string(),
            files,
            added,
            state: State::parse(v.get("state")?.as_str()?)?,
        })
    }
}

struct Held {
    lock: File,
    path: PathBuf,
}

fn lock(path: &Path) -> io::Result<Option<File>> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.attributes(0x2);
    }
    let file = options.open(with_suffix(path, LOCK_SUFFIX))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Held {
    fn create(path: &Path) -> io::Result<Held> {
        let lock = lock(path)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::WouldBlock, "update manifest is locked")
        })?;
        if path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "an update manifest already exists",
            ));
        }
        Ok(Held {
            lock,
            path: path.to_path_buf(),
        })
    }

    fn open(path: &Path) -> io::Result<Option<Held>> {
        let tmp = with_suffix(path, TMP_SUFFIX);
        if !path.exists() && !tmp.exists() {
            return Ok(None);
        }
        let Some(lock) = lock(path)? else {
            return Ok(None);
        };
        if !path.exists() {
            let whole = fs::read(&tmp)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .and_then(|t| Manifest::parse(&t))
                .is_some();
            if !whole || fs::rename(&tmp, path).is_err() {
                let _ = fs::remove_file(&tmp);
                return Ok(None);
            }
        }
        Ok(Some(Held {
            lock,
            path: path.to_path_buf(),
        }))
    }

    fn read(&self) -> io::Result<Option<Manifest>> {
        let mut bytes = Vec::new();
        File::open(&self.path)?
            .take(MAX_MANIFEST_BYTES)
            .read_to_end(&mut bytes)?;
        Ok(String::from_utf8(bytes)
            .ok()
            .and_then(|text| Manifest::parse(&text)))
    }

    fn write(&self, m: &Manifest) -> io::Result<()> {
        let text = m.to_json();
        if text.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(io::Error::other("update manifest too large"));
        }
        let tmp = with_suffix(&self.path, TMP_SUFFIX);
        let mut file = File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        retry_for(RETRY_FOR, || fs::rename(&tmp, &self.path))
    }

    fn remove(self) {
        let Held { lock, path } = self;
        let _ = fs::remove_file(with_suffix(&path, TMP_SUFFIX));
        let _ = fs::remove_file(&path);
        drop(lock);
    }
}

fn contents(held: Held) -> Option<(Held, Manifest)> {
    match held.read() {
        Ok(Some(m)) => Some((held, m)),
        Ok(None) => {
            held.remove();
            None
        }
        Err(_) => None,
    }
}

static RUNNING: Mutex<Vec<Held>> = Mutex::new(Vec::new());

fn keep_running(held: Held) {
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(held);
}

fn take_running(path: &Path) -> Option<Held> {
    let mut list = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let i = list.iter().position(|h| h.path == path)?;
    Some(list.swap_remove(i))
}

fn retry_for<T>(limit: Duration, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if start.elapsed() >= limit => return Err(e),
            Err(_) => std::thread::sleep(RETRY_PAUSE),
        }
    }
}

fn unpack(zip_path: &Path, dest: &Path, exe_name: &str) -> Result<Vec<PathBuf>, UpdateError> {
    let file = File::open(zip_path)
        .map_err(|e| install_error(format!("could not open {}: {e}", zip_path.display())))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| install_error(format!("invalid update zip: {e}")))?;
    if archive.len() > MAX_ENTRIES {
        return Err(install_error("update zip contains too many files"));
    }

    let mut total_bytes = 0u64;
    let mut raw_paths = Vec::new();
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| install_error(format!("corrupt zip entry: {e}")))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(install_error("update zip contains an unsafe path"));
        };
        if entry.is_dir() {
            continue;
        }
        if entry.is_symlink() {
            return Err(install_error("update zip contains a symlink"));
        }
        if !safe_relative(&rel) {
            return Err(install_error(format!(
                "update zip contains an unsafe file name: {}",
                rel.display()
            )));
        }
        total_bytes = total_bytes.saturating_add(entry.size());
        if total_bytes > MAX_UNPACKED {
            return Err(install_error("update zip unpacks to more than 4 GiB"));
        }
        raw_paths.push((i, rel));
    }

    // Strip a single wrapping folder if present (e.g. `rivetline-v0.2.0/rivetline.exe`).
    let strip_prefix = {
        let first_components: Vec<_> = raw_paths
            .iter()
            .filter_map(|(_, p)| p.components().next().map(|c| c.as_os_str().to_os_string()))
            .collect();
        if let Some(first) = first_components.first()
            && raw_paths.iter().all(|(_, p)| p.components().count() > 1)
            && first_components.iter().all(|c| c == first)
        {
            Some(PathBuf::from(first))
        } else {
            None
        }
    };

    let mut files = Vec::new();
    for (i, rel) in raw_paths {
        let rel = match &strip_prefix {
            Some(prefix) => rel.strip_prefix(prefix).unwrap_or(&rel).to_path_buf(),
            None => rel,
        };
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                install_error(format!("could not create {}: {e}", parent.display()))
            })?;
        }
        let entry = archive
            .by_index(i)
            .map_err(|e| install_error(format!("could not read zip entry: {e}")))?;
        let mut out = File::create(&target)
            .map_err(|e| install_error(format!("could not write {}: {e}", target.display())))?;
        let mut limited = entry.take(MAX_UNPACKED);
        io::copy(&mut limited, &mut out)
            .map_err(|e| install_error(format!("could not unpack {}: {e}", rel.display())))?;
        files.push(rel);
    }

    if !files.iter().any(|p| is_program(p, exe_name)) {
        return Err(install_error(format!(
            "update zip does not contain {exe_name}"
        )));
    }
    Ok(files)
}

pub fn swap_in(
    zip: &Path,
    dir: &Path,
    exe_name: &str,
    from: &str,
    to: &str,
    start: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<usize, UpdateError> {
    let manifest_file = manifest_path(dir, exe_name);
    let held = Held::create(&manifest_file)
        .map_err(|e| install_error(format!("could not lock update folder: {e}")))?;

    let stage = dir.join(format!("{}{}", stage_prefix(exe_name), std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)
        .map_err(|e| install_error(format!("could not create staging dir: {e}")))?;

    let files = match unpack(zip, &stage, exe_name) {
        Ok(f) => f,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            held.remove();
            return Err(e);
        }
    };

    let mut added = Vec::new();
    for rel in &files {
        if !dir.join(rel).exists() {
            added.push(rel.clone());
        }
    }

    let mut manifest = Manifest {
        from: from.to_string(),
        to: to.to_string(),
        files: files.clone(),
        added,
        state: State::Swapping,
    };
    if let Err(e) = held.write(&manifest) {
        let _ = fs::remove_dir_all(&stage);
        held.remove();
        return Err(install_error(format!(
            "could not write update manifest: {e}"
        )));
    }

    let mut moved: Vec<PathBuf> = Vec::new();
    let mut swapped_res = Ok(());
    for rel in &files {
        let dest = dir.join(rel);
        let src = stage.join(rel);
        if let Some(parent) = dest.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            swapped_res = Err(e);
            break;
        }
        if dest.exists() {
            let old = old_path(&dest);
            let _ = fs::remove_file(&old);
            if let Err(e) = retry_for(RETRY_FOR, || fs::rename(&dest, &old)) {
                swapped_res = Err(e);
                break;
            }
        }
        if let Err(e) = retry_for(RETRY_FOR, || fs::rename(&src, &dest)) {
            if old_path(&dest).exists() {
                let _ = fs::rename(old_path(&dest), &dest);
            }
            swapped_res = Err(e);
            break;
        }
        moved.push(rel.clone());
    }

    if let Err(e) = swapped_res {
        undo_files(dir, &moved, &manifest.added, State::Undone);
        let _ = fs::remove_dir_all(&stage);
        held.remove();
        return Err(install_error(format!(
            "could not replace files ({e}); restored previous version"
        )));
    }

    let _ = fs::remove_dir_all(&stage);
    manifest.state = State::Swapped;
    if let Err(e) = held.write(&manifest) {
        undo_files(dir, &manifest.files, &manifest.added, State::Undone);
        held.remove();
        return Err(install_error(format!(
            "could not record swapped state: {e}"
        )));
    }

    let exe = dir.join(exe_name);
    if let Err(e) = start(&exe) {
        undo_files(dir, &manifest.files, &manifest.added, State::Undone);
        held.remove();
        return Err(install_error(format!(
            "the new version could not start ({e}); restored previous version"
        )));
    }
    Ok(files.len())
}

fn undo_files(dir: &Path, files: &[PathBuf], added: &[PathBuf], _state: State) {
    for rel in files {
        let dest = dir.join(rel);
        let old = old_path(&dest);
        if dest.exists() {
            let _ = retry_for(RETRY_FOR, || fs::rename(&dest, failed_path(&dest)));
        }
        if old.exists() {
            let _ = retry_for(RETRY_FOR, || fs::rename(&old, &dest));
        } else if added.contains(rel) {
            let _ = fs::remove_file(failed_path(&dest));
        }
    }
}

pub fn on_start(
    exe: &Path,
    after_update: bool,
    wait_for_old: &mut dyn FnMut(),
    launch_previous: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Start {
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name()) else {
        return Start::Go;
    };
    let exe_name = exe_name.to_string_lossy();
    let path = manifest_path(dir, &exe_name);
    if after_update {
        wait_for_old();
    }
    let Ok(Some(held)) = Held::open(&path) else {
        return Start::Go;
    };
    let Some((held, mut m)) = contents(held) else {
        return Start::Go;
    };
    match m.state {
        State::Swapped if after_update => {
            keep_running(held);
            Start::Go
        }
        State::Swapped => {
            undo_files(dir, &m.files, &m.added, State::Undone);
            m.state = State::Undone;
            let _ = held.write(&m);
            let _ = launch_previous(exe);
            Start::Exit
        }
        State::Confirmed | State::Undone => {
            finish(dir, held, &m);
            Start::Go
        }
        State::Swapping => {
            undo_files(dir, &m.files, &m.added, State::Undone);
            m.state = State::Undone;
            let _ = held.write(&m);
            finish(dir, held, &m);
            Start::Go
        }
    }
}

pub fn confirm(exe: &Path) {
    let (Some(dir), Some(exe_name)) = (exe.parent(), exe.file_name()) else {
        return;
    };
    let exe_name = exe_name.to_string_lossy();
    let path = manifest_path(dir, &exe_name);
    let held = match take_running(&path) {
        Some(h) => h,
        None => match Held::open(&path) {
            Ok(Some(h)) => h,
            _ => return,
        },
    };
    let Some((held, mut m)) = contents(held) else {
        return;
    };
    if m.state != State::Swapped {
        return;
    }
    m.state = State::Confirmed;
    if held.write(&m).is_ok() {
        finish(dir, held, &m);
    }
}

fn finish(dir: &Path, held: Held, m: &Manifest) {
    let leftover = |f: &Path| match m.state {
        State::Confirmed => old_path(f),
        _ => failed_path(f),
    };
    let mut left = 0usize;
    for rel in &m.files {
        let file = leftover(&dir.join(rel));
        match retry_for(LEFTOVER_WAIT, || fs::remove_file(&file)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => left += 1,
        }
    }
    if left == 0 {
        held.remove();
    }
}

pub fn clean_up(dir: &Path, exe_name: &str) {
    let path = manifest_path(dir, exe_name);
    let tmp = with_suffix(&path, TMP_SUFFIX);
    if let Ok(Some(held)) = Held::open(&path) {
        let _ = fs::remove_file(&tmp);
        if let Some((held, m)) = contents(held)
            && matches!(m.state, State::Confirmed | State::Undone)
        {
            finish(dir, held, &m);
        }
    }
    let prefix = folded(&stage_prefix(exe_name));
    let ours = format!("{prefix}{}", std::process::id());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = folded(&entry.file_name().to_string_lossy());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !name.starts_with(&prefix) || name == ours {
            continue;
        }
        let _ = if kind.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn swaps_confirms_and_cleans_up_portable_zip() {
        let root = std::env::temp_dir().join(format!("wt-updater-zs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let app_dir = root.join("app");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(app_dir.join("rivetline.exe"), b"old-exe").unwrap();
        fs::write(app_dir.join("portable.txt"), b"keep").unwrap();

        let zip_path = root.join("update.zip");
        make_zip(
            &zip_path,
            &[
                ("pkg/rivetline.exe", b"new-exe"),
                ("pkg/extra.txt", b"bonus"),
            ],
        );

        let mut launched = Vec::new();
        let count = swap_in(
            &zip_path,
            &app_dir,
            "rivetline.exe",
            "0.1.5",
            "0.2.0",
            &mut |p| {
                launched.push(p.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(launched, vec![app_dir.join("rivetline.exe")]);
        assert_eq!(fs::read(app_dir.join("rivetline.exe")).unwrap(), b"new-exe");
        assert_eq!(fs::read(app_dir.join("extra.txt")).unwrap(), b"bonus");
        assert_eq!(fs::read(app_dir.join("portable.txt")).unwrap(), b"keep");
        assert_eq!(
            fs::read(app_dir.join("rivetline.exe.update-old")).unwrap(),
            b"old-exe"
        );

        assert_eq!(
            on_start(
                &app_dir.join("rivetline.exe"),
                true,
                &mut || {},
                &mut |_| Ok(())
            ),
            Start::Go
        );
        confirm(&app_dir.join("rivetline.exe"));
        assert!(!app_dir.join("rivetline.exe.update-old").exists());
        assert!(!manifest_path(&app_dir, "rivetline.exe").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_zip_slip_and_missing_exe() {
        let root = std::env::temp_dir().join(format!("wt-updater-zs-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let bad_zip = root.join("bad.zip");
        make_zip(&bad_zip, &[("../evil.exe", b"x")]);
        assert!(unpack(&bad_zip, &root.join("out"), "rivetline.exe").is_err());

        let no_exe = root.join("noexe.zip");
        make_zip(&no_exe, &[("README.md", b"hi")]);
        assert!(unpack(&no_exe, &root.join("out2"), "rivetline.exe").is_err());

        assert!(!safe_name("CON.txt"));
        assert!(!safe_name("COM1"));
        assert!(safe_name("rivetline.exe"));
        let _ = fs::remove_dir_all(&root);
    }
}
