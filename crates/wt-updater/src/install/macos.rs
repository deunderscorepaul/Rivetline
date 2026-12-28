//! In-process macOS `.dmg` installer: mounts read-only, copies `Rivetline.app` beside the
//! running bundle, checks `Info.plist` + minimum macOS version, swaps atomically with rollback,
//! and relaunches after this process exits.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use super::Outcome;
use crate::error::UpdateError;
use crate::version::Version;
use crate::{DISPLAY_NAME, MACOS_BUNDLE_ID, REPOSITORY};

const HDIUTIL: &str = "/usr/bin/hdiutil";
const DITTO: &str = "/usr/bin/ditto";
const PLUTIL: &str = "/usr/bin/plutil";
const SW_VERS: &str = "/usr/bin/sw_vers";
#[cfg(target_os = "macos")]
const SH: &str = "/bin/sh";
const MAX_PLIST: u64 = 1 << 20;
#[cfg(target_os = "macos")]
const RELAUNCH: &str = "i=0; while kill -0 \"$1\" 2>/dev/null; do [ \"$i\" -ge 6000 ] && exit 0; /bin/sleep 0.1; i=$((i+1)); done; exec /usr/bin/open -n \"$2\"";

#[cfg(target_os = "macos")]
pub(super) fn install_dmg(dmg: &Path, version: &str) -> Result<Outcome, UpdateError> {
    install_dmg_at(dmg, super::app_bundle().as_deref(), version, &mut relaunch)
}

#[allow(dead_code)]
pub(super) fn install_dmg_at(
    dmg: &Path,
    bundle: Option<&Path>,
    version: &str,
    launch: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<Outcome, UpdateError> {
    let Some(bundle) = bundle else {
        return Err(UpdateError::Install(format!(
            "this copy is not running from {DISPLAY_NAME}.app; download {} from {}",
            plain(version),
            release_page(version)
        )));
    };
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return Err(UpdateError::Install(format!(
            "could not determine the folder containing {}",
            bundle.display()
        )));
    };
    let name = name.to_string_lossy();
    let staged = dir.join(format!(".{name}.partial"));
    let old = dir.join(format!(".{name}.old"));
    if bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(move_first(bundle));
    }
    if !bundle.is_dir() {
        return Err(UpdateError::Install(format!(
            "{} is not an app bundle this update can replace",
            bundle.display()
        )));
    }
    if !dmg.is_file() {
        return Err(UpdateError::Install(format!(
            "the disk image {} is no longer present",
            dmg.display()
        )));
    }
    clear(&staged)?;
    clear(&old)?;

    {
        let mount = Mount::attach(dmg)?;
        let source = mount.app()?;
        copy(&source, &staged)?;
    }
    if let Err(e) = check_version(&staged, version) {
        remove_quietly(&staged);
        return Err(e);
    }
    swap(bundle, &staged, &old)?;

    match launch(bundle) {
        Ok(()) => Ok(Outcome {
            message: format!(
                "{} was installed as {}. It will restart as soon as Rivetline closes.",
                plain(version),
                bundle.display()
            ),
            exit: true,
        }),
        Err(e) => Ok(Outcome {
            message: format!(
                "{} was installed as {}, but could not restart automatically ({e}). Quit and reopen it.",
                plain(version),
                bundle.display()
            ),
            exit: true,
        }),
    }
}

fn plain(version: &str) -> &str {
    let v = version.trim();
    v.strip_prefix(['v', 'V']).unwrap_or(v)
}

fn short_version(version: &str) -> &str {
    plain(version).split('-').next().unwrap_or_default()
}

fn release_page(version: &str) -> String {
    format!(
        "https://github.com/{REPOSITORY}/releases/tag/v{}",
        plain(version)
    )
}

struct Mount {
    point: PathBuf,
}

impl Mount {
    fn attach(dmg: &Path) -> Result<Mount, UpdateError> {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = dmg.parent().ok_or_else(|| {
            UpdateError::Install(format!("could not determine folder of {}", dmg.display()))
        })?;
        let point = dir.join(format!(
            ".mount-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&point).map_err(|e| {
            UpdateError::Install(format!(
                "could not create mount point {}: {e}",
                point.display()
            ))
        })?;
        let out = Command::new(HDIUTIL)
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&point)
            .arg(dmg)
            .stdin(Stdio::null())
            .output();
        let failed = match out {
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(tool_error(&o.stderr)),
            Err(e) => Some(e.to_string()),
        };
        if let Some(why) = failed {
            remove_quietly(&point);
            return Err(UpdateError::Install(format!(
                "could not open disk image {} ({why})",
                dmg.display()
            )));
        }
        Ok(Mount { point })
    }

    fn app(&self) -> Result<PathBuf, UpdateError> {
        let name = format!("{DISPLAY_NAME}.app");
        let app = self.point.join(&name);
        match std::fs::symlink_metadata(&app) {
            Ok(m) if m.file_type().is_symlink() => Err(UpdateError::Install(format!(
                "{name} in the disk image is a symlink, not an app bundle"
            ))),
            Ok(m) if m.is_dir() => Ok(app),
            _ => Err(UpdateError::Install(format!(
                "the disk image does not contain {name}"
            ))),
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let detach = |force: bool| {
            let mut cmd = Command::new(HDIUTIL);
            cmd.arg("detach").arg(&self.point).arg("-quiet");
            if force {
                cmd.arg("-force");
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        if detach(false) || detach(true) {
            let _ = std::fs::remove_dir(&self.point);
        }
    }
}

fn copy(from: &Path, to: &Path) -> Result<(), UpdateError> {
    let out = Command::new(DITTO)
        .args(["--norsrc", "--noextattr", "--noacl"])
        .arg(from)
        .arg(to)
        .stdin(Stdio::null())
        .output();
    let failed = match out {
        Ok(o) if o.status.success() => return Ok(()),
        Ok(o) => tool_error(&o.stderr),
        Err(e) => e.to_string(),
    };
    remove_quietly(to);
    let dir = to.parent().unwrap_or(to);
    if failed.contains("Read-only file system") {
        return Err(move_first(dir));
    }
    Err(UpdateError::Install(format!(
        "could not copy the new version into {} ({failed})",
        dir.display()
    )))
}

fn move_first(place: &Path) -> UpdateError {
    UpdateError::Install(format!(
        "the app is running from a read-only location ({}). Move {DISPLAY_NAME}.app to Applications and update again",
        place.display()
    ))
}

fn check_version(bundle: &Path, version: &str) -> Result<(), UpdateError> {
    let contents = bundle.join("Contents");
    if !std::fs::symlink_metadata(&contents).is_ok_and(|m| m.is_dir()) {
        return Err(UpdateError::Install(
            "the new version's Contents folder is missing or a symlink".into(),
        ));
    }
    let plist = contents.join("Info.plist");
    let meta = std::fs::symlink_metadata(&plist)
        .map_err(|e| UpdateError::Install(format!("could not read Info.plist: {e}")))?;
    if !meta.is_file() || meta.len() > MAX_PLIST {
        return Err(UpdateError::Install("Info.plist is invalid".into()));
    }
    let out = Command::new(PLUTIL)
        .args(["-convert", "xml1", "-o", "-"])
        .arg(&plist)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| UpdateError::Install(format!("could not run plutil: {e}")))?;
    if !out.status.success() {
        return Err(UpdateError::Install(format!(
            "plutil failed: {}",
            tool_error(&out.stderr)
        )));
    }
    let xml = String::from_utf8_lossy(&out.stdout);
    check_plist(&xml, version)?;
    check_system(&xml, system_version().as_deref())
}

pub(crate) fn check_plist(xml: &str, version: &str) -> Result<(), UpdateError> {
    if let Some(id) = plist_string(xml, "CFBundleIdentifier")
        && id != MACOS_BUNDLE_ID
    {
        return Err(UpdateError::Install(format!(
            "bundle identifier mismatch (expected {MACOS_BUNDLE_ID}, got {id})"
        )));
    }
    let found = plist_string(xml, "CFBundleShortVersionString").ok_or_else(|| {
        UpdateError::Install("Info.plist has no CFBundleShortVersionString".into())
    })?;
    let want_short = short_version(version);
    if found != want_short {
        return Err(UpdateError::Install(format!(
            "disk image holds version {found}, not {want_short}"
        )));
    }
    if let Some(full) = plist_string(xml, "AppFullVersion") {
        let have = Version::parse(&full)
            .map_err(|_| UpdateError::Install(format!("unreadable AppFullVersion ({full})")))?;
        let want = Version::parse(version)
            .map_err(|_| UpdateError::Install(format!("unreadable version ({version})")))?;
        if have.to_text() != want.to_text() {
            return Err(UpdateError::Install(format!(
                "disk image holds version {}, not {}",
                have.to_text(),
                want.to_text()
            )));
        }
    }
    Ok(())
}

pub(crate) fn check_system(xml: &str, have: Option<&str>) -> Result<(), UpdateError> {
    let Some(need) = plist_string(xml, "LSMinimumSystemVersion") else {
        return Ok(());
    };
    let Some(have) = have else {
        return Ok(());
    };
    if system_at_least(have, &need) == Some(false) {
        return Err(UpdateError::Install(format!(
            "the new version requires macOS {need} or later, and this Mac runs macOS {have}"
        )));
    }
    Ok(())
}

pub(crate) fn system_at_least(have: &str, need: &str) -> Option<bool> {
    let parts = |v: &str| -> Option<Vec<u32>> {
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        v.split('.').map(|p| p.parse::<u32>().ok()).collect()
    };
    let (mut have, mut need) = (parts(have)?, parts(need)?);
    let len = have.len().max(need.len());
    have.resize(len, 0);
    need.resize(len, 0);
    Some(have >= need)
}

fn system_version() -> Option<String> {
    let out = Command::new(SW_VERS)
        .arg("-productVersion")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!v.is_empty()).then_some(v)
}

pub(crate) fn plist_string(xml: &str, key: &str) -> Option<String> {
    let mut depth: usize = 0;
    let mut matched = false;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = rest.get(lt..)?;
        if rest.starts_with("<!--") {
            let end = rest.find("-->")?;
            rest = rest.get(end.checked_add(3)?..)?;
            continue;
        }
        let gt = rest.find('>')?;
        let tag = rest.get(1..gt)?;
        rest = rest.get(gt.checked_add(1)?..)?;
        if tag.starts_with(['?', '!']) {
            continue;
        }
        let open = !tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or_default();
        if matched {
            if name != "string" || !open {
                return None;
            }
            return Some(unescape(rest.get(..rest.find("</string>")?)?.trim()));
        }
        match name {
            "dict" | "array" if open => depth = depth.saturating_add(1),
            "/dict" | "/array" => depth = depth.saturating_sub(1),
            "key" if open => {
                let end = rest.find("</key>")?;
                matched = depth == 1 && unescape(rest.get(..end)?.trim()) == key;
                rest = rest.get(end.checked_add("</key>".len())?..)?;
            }
            _ => {}
        }
    }
    None
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn swap(bundle: &Path, staged: &Path, old: &Path) -> Result<(), UpdateError> {
    if let Err(e) = std::fs::rename(bundle, old) {
        remove_quietly(staged);
        return Err(UpdateError::Install(format!(
            "could not move {} aside ({e})",
            bundle.display()
        )));
    }
    if let Err(e) = std::fs::rename(staged, bundle) {
        let back = std::fs::rename(old, bundle);
        remove_quietly(staged);
        return Err(UpdateError::Install(match back {
            Ok(()) => format!("could not put the new version in place ({e}); restored the old app"),
            Err(back) => format!(
                "could not put the new version in place ({e}), and could not restore {} ({back}); previous app is at {}",
                bundle.display(),
                old.display()
            ),
        }));
    }
    Ok(())
}

#[allow(dead_code)]
pub(super) fn remove_previous(bundle: Option<&Path>) -> std::io::Result<Option<PathBuf>> {
    let Some(bundle) = bundle.filter(|b| b.is_dir()) else {
        return Ok(None);
    };
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return Ok(None);
    };
    let old = dir.join(format!(".{}.old", name.to_string_lossy()));
    match std::fs::symlink_metadata(&old) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&old).map(|()| Some(old)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn clear(path: &Path) -> Result<(), UpdateError> {
    let removed = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
    };
    removed.map_err(|e| UpdateError::Install(format!("could not remove {}: {e}", path.display())))
}

fn remove_quietly(path: &Path) {
    let _ = clear(path);
}

fn tool_error(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        "no details".into()
    } else {
        trimmed.chars().take(300).collect()
    }
}

#[cfg(target_os = "macos")]
fn relaunch(bundle: &Path) -> Result<(), String> {
    Command::new(SH)
        .arg("-c")
        .arg(RELAUNCH)
        .arg("sh")
        .arg(std::process::id().to_string())
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_top_level_plist_and_checks_version_and_macos() {
        let xml = format!(
            "<plist version=\"1.0\"><dict>\
             <key>Nested</key><dict><key>CFBundleShortVersionString</key><string>9.9.9</string></dict>\
             <!-- <key>CFBundleShortVersionString</key><string>8.8.8</string> -->\
             <key>CFBundleIdentifier</key><string>{MACOS_BUNDLE_ID}</string>\
             <key>CFBundleShortVersionString</key><string>0.2.0</string>\
             <key>AppFullVersion</key><string>0.2.0-rc.1</string>\
             <key>LSMinimumSystemVersion</key><string>12.0</string>\
             </dict></plist>"
        );
        assert_eq!(
            plist_string(&xml, "CFBundleShortVersionString").as_deref(),
            Some("0.2.0")
        );
        assert!(check_plist(&xml, "0.2.0-rc.1").is_ok());
        assert!(check_plist(&xml, "0.2.0").is_err());
        assert!(check_system(&xml, Some("14.5")).is_ok());
        assert!(check_system(&xml, Some("11.7")).is_err());
        assert_eq!(system_at_least("14.2", "12.0"), Some(true));
        assert_eq!(system_at_least("11.9", "12.0"), Some(false));
    }
}
