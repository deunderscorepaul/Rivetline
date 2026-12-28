//! Platform installer planning, dispatch, and startup lifecycle hooks.

#[cfg(any(all(unix, not(target_os = "macos")), test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
mod zipswap;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::download::Downloaded;
use crate::error::UpdateError;
use crate::target::Kind;
use crate::{APP_BINARY, CLI_BINARY, DISPLAY_NAME, ENV_PREFIX};

pub use zipswap::Start;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restart {
    QuitAndRelaunch,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub summary: String,
    pub steps: Vec<String>,
    pub destination: Option<PathBuf>,
    pub restart: Restart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub message: String,
    pub exit: bool,
}

impl Outcome {
    pub fn manual(file: &Path) -> Self {
        Self {
            message: format!(
                "The update was downloaded to {}. Quit the app and unpack it over this installation.",
                file.display()
            ),
            exit: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyKind {
    /// Installed via Inno Setup (sibling `unins*.exe`) or MSI.
    Installer,
    /// Windows portable zip directory.
    Zip {
        dir: PathBuf,
        exe_name: String,
        swappable: bool,
    },
    /// macOS `.app` bundle.
    AppBundle(PathBuf),
    /// Linux `.AppImage` file.
    AppImage(PathBuf),
    /// Development build (`target/debug`), CLI tool, or unsupported install layout.
    Other,
}

impl CopyKind {
    fn swaps(&self) -> Option<(&Path, &str)> {
        match self {
            CopyKind::Zip {
                dir,
                exe_name,
                swappable: true,
            } => Some((dir, exe_name)),
            _ => None,
        }
    }

    pub fn swappable(&self) -> bool {
        self.swaps().is_some()
    }

    pub fn label(&self) -> &'static str {
        match self {
            CopyKind::Installer => "installer",
            CopyKind::Zip {
                swappable: true, ..
            } => "portable",
            CopyKind::Zip {
                swappable: false, ..
            } => "portable (read-only)",
            CopyKind::AppBundle(_) => "app bundle",
            CopyKind::AppImage(_) => "AppImage",
            CopyKind::Other => "standalone",
        }
    }
}

static COMMAND_LINE_TOOL: AtomicBool = AtomicBool::new(false);

pub fn mark_command_line_tool() {
    COMMAND_LINE_TOOL.store(true, Ordering::Relaxed);
}

pub fn is_command_line_tool() -> bool {
    COMMAND_LINE_TOOL.load(Ordering::Relaxed)
}

fn command_line_tool(exe: &Path) -> bool {
    is_command_line_tool()
        || exe
            .file_stem()
            .is_some_and(|n| n.eq_ignore_ascii_case(CLI_BINARY))
}

pub fn copy_kind() -> CopyKind {
    let Ok(exe) = std::env::current_exe() else {
        return CopyKind::Other;
    };
    if command_line_tool(&exe) {
        return CopyKind::Other;
    }
    #[cfg(windows)]
    {
        let (Some(dir), Some(name)) = (
            exe.parent(),
            exe.file_name().map(|n| n.to_string_lossy().to_string()),
        ) else {
            return CopyKind::Other;
        };
        if !name.eq_ignore_ascii_case(&format!("{APP_BINARY}.exe")) {
            return CopyKind::Other;
        }
        if is_cargo_dev_dir(dir) {
            return CopyKind::Other;
        }
        if has_inno_uninstaller(dir) && !dir.join("portable.txt").exists() {
            return CopyKind::Installer;
        }
        let swappable = !under_program_files(dir) && zipswap::writable(dir, &name);
        return CopyKind::Zip {
            dir: dir.to_path_buf(),
            exe_name: name,
            swappable,
        };
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = bundle_of(&exe) {
            return CopyKind::AppBundle(bundle);
        }
        return CopyKind::Other;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(appimage) = this_appimage() {
            return CopyKind::AppImage(appimage);
        }
        return CopyKind::Other;
    }
    #[allow(unreachable_code)]
    CopyKind::Other
}

#[cfg(any(windows, test))]
fn is_cargo_dev_dir(dir: &Path) -> bool {
    dir.join("deps").is_dir() && dir.join("build").is_dir()
}

#[cfg(any(windows, test))]
fn has_inno_uninstaller(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("unins") && name.ends_with(".exe")
    })
}

#[cfg(any(windows, test))]
fn under_program_files(dir: &Path) -> bool {
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();
    inside_any(dir, &roots)
}

#[cfg(any(windows, test))]
fn inside_any(dir: &Path, roots: &[PathBuf]) -> bool {
    let canonical = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .to_lowercase()
    };
    let dir = canonical(dir);
    roots.iter().map(|r| canonical(r)).any(|root| {
        let root = root.trim_end_matches(['\\', '/']);
        dir == root
            || dir
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with(['\\', '/']))
    })
}

pub fn plan(kind: Kind, file: &Path, version: &str, copy: &CopyKind) -> Plan {
    match kind {
        Kind::SetupExe | Kind::Msi => Plan {
            summary: format!("Run the {version} installer"),
            steps: vec![
                "The app quits so the installer can replace its files.".into(),
                "The installer runs silently and restarts the app when done.".into(),
            ],
            destination: None,
            restart: Restart::QuitAndRelaunch,
        },
        Kind::Dmg => {
            if let CopyKind::AppBundle(bundle) = copy {
                Plan {
                    summary: format!("Install {version} from the disk image"),
                    steps: vec![
                        "The disk image is mounted, checked, and copied beside this app.".into(),
                        "The new bundle swaps in atomically and restarts when this app quits."
                            .into(),
                    ],
                    destination: bundle.parent().map(Path::to_path_buf),
                    restart: Restart::QuitAndRelaunch,
                }
            } else {
                Plan {
                    summary: format!("Download {version} and install it by hand"),
                    steps: vec![
                        format!("Open the downloaded disk image ({}).", file.display()),
                        format!("Drag {DISPLAY_NAME}.app into Applications."),
                    ],
                    destination: Some(file.to_path_buf()),
                    restart: Restart::Manual,
                }
            }
        }
        Kind::AppImage => {
            if let CopyKind::AppImage(path) = copy {
                Plan {
                    summary: format!("Replace this AppImage with {version}"),
                    steps: vec![
                        "Once the app quits, the new AppImage takes its place (keeping .old)."
                            .into(),
                        "The new version starts automatically.".into(),
                    ],
                    destination: Some(path.clone()),
                    restart: Restart::QuitAndRelaunch,
                }
            } else {
                Plan {
                    summary: format!("Download {version} and replace manually"),
                    steps: vec![format!("Saved to {}.", file.display())],
                    destination: Some(file.to_path_buf()),
                    restart: Restart::Manual,
                }
            }
        }
        Kind::Archive => {
            if let Some((dir, _)) = copy.swaps() {
                Plan {
                    summary: format!("Update this portable copy to {version}"),
                    steps: vec![
                        "The new version is unpacked beside this one and checked.".into(),
                        "When the app quits, the new version starts (old files kept until confirmed)."
                            .into(),
                    ],
                    destination: Some(dir.to_path_buf()),
                    restart: Restart::QuitAndRelaunch,
                }
            } else {
                Plan {
                    summary: format!("Download {version} and install it by hand"),
                    steps: vec![
                        format!("The file is saved to {}.", file.display()),
                        "Quit the app and unpack it over this installation.".into(),
                    ],
                    destination: Some(file.to_path_buf()),
                    restart: Restart::Manual,
                }
            }
        }
        Kind::Checksums => Plan {
            summary: "Nothing to install: this is the release's checksum list".into(),
            steps: vec!["Select the file for this system instead.".into()],
            destination: None,
            restart: Restart::Manual,
        },
    }
}

pub fn install(kind: Kind, downloaded: &Downloaded, version: &str) -> Result<Outcome, UpdateError> {
    install_with(kind, downloaded, version, &copy_kind(), &mut |f| {
        reveal(f).map_err(|e| e.to_string())
    })
}

pub fn install_with(
    kind: Kind,
    downloaded: &Downloaded,
    version: &str,
    copy: &CopyKind,
    show: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<Outcome, UpdateError> {
    match kind {
        Kind::SetupExe => install_inno_setup(&downloaded.path),
        Kind::Msi => install_msi(&downloaded.path),
        Kind::Dmg => install_dmg(&downloaded.path, version),
        Kind::AppImage => install_appimage(&downloaded.path),
        Kind::Archive => match copy.swaps() {
            Some((dir, exe_name)) => install_zip(&downloaded.path, dir, exe_name, version),
            None => show(&downloaded.path)
                .map_err(UpdateError::Install)
                .map(|()| Outcome::manual(&downloaded.path)),
        },
        Kind::Checksums => Err(UpdateError::Install(
            "that file is the release's checksum list, not an update".into(),
        )),
    }
}

#[allow(dead_code)]
fn app_bundle() -> Option<PathBuf> {
    let exe = current_exe()?;
    if command_line_tool(&exe) {
        return None;
    }
    bundle_of(&exe)
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
        .map(Path::to_path_buf)
}

fn current_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(std::fs::canonicalize(&exe).unwrap_or(exe))
}

#[cfg(any(windows, test))]
pub(crate) fn ps_single_quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(any(windows, test))]
pub(crate) fn inno_update_script(
    pid: u32,
    setup_exe: &str,
    log: &str,
    note: &str,
    relaunch: Option<&str>,
) -> String {
    let args = ps_single_quoted(&format!(
        "/SILENT /NORESTART /SUPPRESSMSGBOXES /SP- /LOG=\"{log}\""
    ));
    let start = relaunch.map_or(String::new(), |exe| {
        format!(
            " if ($c -eq 0) {{ Start-Process -FilePath {} }}",
            ps_single_quoted(exe)
        )
    });
    let failed = format!(
        "('The installer stopped with code ' + $c + '; its log is ' + {}) | Out-File -FilePath {} -Encoding utf8",
        ps_single_quoted(log),
        ps_single_quoted(note)
    );
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; $c = $null; $c = (Start-Process -FilePath {} -ArgumentList {args} -Wait -PassThru).ExitCode;{start} if ($c -ne 0) {{ {failed} }}",
        ps_single_quoted(setup_exe)
    )
}

#[cfg(any(windows, test))]
pub(crate) fn msi_update_script(
    pid: u32,
    msi: &str,
    log: &str,
    note: &str,
    relaunch: Option<&str>,
) -> String {
    let args = ps_single_quoted(&format!("/i \"{msi}\" /passive /norestart /l*v \"{log}\""));
    let start = relaunch.map_or(String::new(), |exe| {
        format!(
            " if ($c -eq 0) {{ Start-Process -FilePath {} }}",
            ps_single_quoted(exe)
        )
    });
    let failed = format!(
        "('The installer stopped with code ' + $c + ' (1602: the permission prompt was declined); its log is ' + {}) | Out-File -FilePath {} -Encoding utf8",
        ps_single_quoted(log),
        ps_single_quoted(note)
    );
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; $c = $null; $c = (Start-Process -FilePath 'msiexec.exe' -ArgumentList {args} -Wait -PassThru).ExitCode;{start} if (($c -ne 0) -and ($c -ne 3010)) {{ {failed} }}"
    )
}

#[cfg(windows)]
fn spawn_powershell_helper(script: &str, artifact: &Path) -> Result<Outcome, UpdateError> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let helper = |flags: u32| {
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let mut child = helper(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| helper(CREATE_NO_WINDOW))
        .map_err(|e| {
            UpdateError::Install(format!(
                "could not start the installer ({}): {e}",
                artifact.display()
            ))
        })?;
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_millis(1200) {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Ok(Some(status)) => {
                return Err(UpdateError::Install(format!(
                    "the installer helper exited early ({status}); run {} manually",
                    artifact.display()
                )));
            }
            Err(_) => break,
        }
    }
    Ok(Outcome {
        message: "The installer will run as soon as Rivetline closes and restart it when finished."
            .into(),
        exit: true,
    })
}

#[cfg(windows)]
fn install_inno_setup(setup_exe: &Path) -> Result<Outcome, UpdateError> {
    let stage = setup_exe.parent().unwrap_or(Path::new("."));
    let relaunch = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .ok();
    let script = inno_update_script(
        std::process::id(),
        &setup_exe.to_string_lossy(),
        &stage.join("update-install.log").to_string_lossy(),
        &stage.join(FAILURE_NOTE).to_string_lossy(),
        relaunch.as_deref(),
    );
    spawn_powershell_helper(&script, setup_exe)
}

#[cfg(not(windows))]
fn install_inno_setup(setup_exe: &Path) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!(
        "{} is a Windows installer; run it on Windows",
        setup_exe.display()
    )))
}

#[cfg(windows)]
fn install_msi(msi: &Path) -> Result<Outcome, UpdateError> {
    let stage = msi.parent().unwrap_or(Path::new("."));
    let relaunch = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .ok();
    let script = msi_update_script(
        std::process::id(),
        &msi.to_string_lossy(),
        &stage.join("update-install.log").to_string_lossy(),
        &stage.join(FAILURE_NOTE).to_string_lossy(),
        relaunch.as_deref(),
    );
    spawn_powershell_helper(&script, msi)
}

#[cfg(not(windows))]
fn install_msi(msi: &Path) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!(
        "{} is a Windows MSI installer; run it on Windows",
        msi.display()
    )))
}

#[cfg(target_os = "macos")]
fn install_dmg(dmg: &Path, version: &str) -> Result<Outcome, UpdateError> {
    macos::install_dmg(dmg, version)
}

#[cfg(not(target_os = "macos"))]
fn install_dmg(dmg: &Path, _version: &str) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!(
        "{} is a macOS disk image; install it on macOS",
        dmg.display()
    )))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn install_appimage(new: &Path) -> Result<Outcome, UpdateError> {
    use std::os::unix::fs::PermissionsExt;

    if !new.is_file() {
        return Err(UpdateError::Install(format!(
            "{} is missing",
            new.display()
        )));
    }
    let running = this_appimage().ok_or_else(|| {
        UpdateError::Install(format!(
            "this copy is not running from an AppImage; downloaded to {}",
            new.display()
        ))
    })?;
    let stage = new.parent().unwrap_or_else(|| Path::new("."));
    let name = running
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| APP_BINARY.to_string());
    let staged = running.with_file_name(format!("{name}.new-{}", std::process::id()));
    std::fs::copy(new, &staged)
        .map_err(|e| UpdateError::Install(format!("could not stage {}: {e}", staged.display())))?;
    if let Err(e) = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)) {
        let _ = std::fs::remove_file(&staged);
        return Err(UpdateError::Install(format!(
            "could not make {} executable: {e}",
            staged.display()
        )));
    }
    let old = running.with_file_name(format!("{name}.old"));
    let note = stage.join(FAILURE_NOTE);
    let base = linux::script_base(std::env::var_os("XDG_RUNTIME_DIR"), stage);
    linux::start(
        &base,
        |folder| {
            linux::swap_script(&linux::Swap {
                running: &running,
                staged: &staged,
                old: &old,
                note: &note,
                folder,
                pid: std::process::id(),
                wait: linux::WAIT_FOR_EXIT,
            })
        },
        &staged,
    )?;
    Ok(Outcome {
        message: format!(
            "The new AppImage replaces {} once Rivetline closes (previous kept as {}).",
            running.display(),
            old.display()
        ),
        exit: true,
    })
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn install_appimage(new: &Path) -> Result<Outcome, UpdateError> {
    Err(UpdateError::Install(format!(
        "{} is a Linux AppImage; install it on Linux",
        new.display()
    )))
}

static PIPE_TO_NEW_VERSION: std::sync::Mutex<Option<std::process::ChildStdin>> =
    std::sync::Mutex::new(None);

fn install_zip(
    zip: &Path,
    dir: &Path,
    exe_name: &str,
    version: &str,
) -> Result<Outcome, UpdateError> {
    let current = crate::Version::current().to_text();
    zipswap::swap_in(zip, dir, exe_name, &current, version, &mut |exe| {
        let mut child = Command::new(exe)
            .env(format!("{ENV_PREFIX}_{}", zipswap::AFTER_UPDATE), "1")
            .stdin(Stdio::piped())
            .current_dir(dir)
            .spawn()
            .map_err(|e| e.to_string())?;
        *PIPE_TO_NEW_VERSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = child.stdin.take();
        Ok(())
    })?;
    Ok(Outcome {
        message: format!("{version} is in place. Rivetline will restart as soon as it closes."),
        exit: true,
    })
}

pub fn on_start() -> Start {
    let Some(exe) = zip_copy_exe() else {
        return Start::Go;
    };
    let after_update = std::env::var_os(format!("{ENV_PREFIX}_{}", zipswap::AFTER_UPDATE))
        .is_some_and(|v| !v.is_empty());
    zipswap::on_start(
        &exe,
        after_update,
        &mut || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        },
        &mut |previous| {
            Command::new(previous)
                .env_remove(format!("{ENV_PREFIX}_{}", zipswap::AFTER_UPDATE))
                .current_dir(previous.parent().unwrap_or(Path::new(".")))
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    )
}

pub fn confirm_update() {
    if let Some(exe) = zip_copy_exe() {
        zipswap::confirm(&exe);
    }
}

fn zip_copy_exe() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_string_lossy();
    (!is_command_line_tool() && name.eq_ignore_ascii_case(&format!("{APP_BINARY}.exe")))
        .then_some(exe)
}

pub fn runs_from_appimage() -> bool {
    this_appimage().is_some()
}

fn this_appimage() -> Option<PathBuf> {
    appimage_path(
        std::env::var_os("APPIMAGE"),
        std::env::var_os("APPDIR"),
        current_exe(),
    )
}

fn appimage_path(
    appimage: Option<std::ffi::OsString>,
    appdir: Option<std::ffi::OsString>,
    exe: Option<PathBuf>,
) -> Option<PathBuf> {
    let path = PathBuf::from(appimage?);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    let mount = PathBuf::from(appdir?);
    let exe = exe.filter(|e| e.is_absolute())?;
    if !mount.is_absolute() {
        return None;
    }
    let (mount, exe) = (
        std::fs::canonicalize(&mount).ok()?,
        std::fs::canonicalize(&exe).ok()?,
    );
    if !exe.starts_with(&mount) {
        return None;
    }
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

pub const FAILURE_NOTE: &str = "update-failed.txt";
const MAX_NOTE_BYTES: u64 = 4096;

/// Clean up leftovers from a previous update and return any failure note for the UI to show.
pub fn clean_up_after_update(stage: &Path) -> Option<String> {
    if let Some(exe) = zip_copy_exe()
        && let (Some(dir), Some(name)) = (exe.parent(), exe.file_name())
    {
        zipswap::clean_up(dir, &name.to_string_lossy());
    }
    #[cfg(target_os = "macos")]
    {
        let _ = macos::remove_previous(app_bundle().as_deref());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = linux::remove_previous(this_appimage().map(PathBuf::into_os_string));
    }
    take_failure_note(stage)
}

fn take_failure_note(stage: &Path) -> Option<String> {
    use std::io::Read;
    let path = stage.join(FAILURE_NOTE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    let read =
        std::fs::File::open(&path).and_then(|f| f.take(MAX_NOTE_BYTES).read_to_string(&mut text));
    let _ = std::fs::remove_file(&path);
    match read {
        Ok(_) => {
            Some(text.trim_start_matches('\u{feff}').trim().to_string()).filter(|t| !t.is_empty())
        }
        Err(e) => Some(format!("{} could not be read: {e}", path.display())),
    }
}

pub fn reveal(file: &Path) -> Result<(), UpdateError> {
    if !file.is_file() {
        return Err(UpdateError::Install(format!(
            "{} is not there any more",
            file.display()
        )));
    }
    let dir = file.parent().unwrap_or(file);
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("explorer");
        c.arg(format!("/select,{}", file.display()));
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/open");
        c.arg("-R").arg(file);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(dir);
        c
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Install(format!("could not show {}: {e}", dir.display())))
}

pub fn open_release_page(url: &str) -> Result<(), UpdateError> {
    crate::check::require_https(url, "the release page")?;
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("rundll32.exe");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/open");
        c.arg(url);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Install(format!("could not open {url}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_scripts_quote_paths_safely() {
        assert_eq!(
            ps_single_quoted(r"C:\O'Brien\a.exe"),
            r"'C:\O''Brien\a.exe'"
        );
        let inno = inno_update_script(
            42,
            r"C:\Users\O'Brien\Rivetline-v0.2.0-windows-x86_64-setup.exe",
            r"C:\Users\O'Brien\update.log",
            r"C:\Users\O'Brien\failed.txt",
            Some(r"C:\Apps\Rivetline\rivetline.exe"),
        );
        assert!(inno.contains("Wait-Process -Id 42"));
        assert!(inno.contains("/SILENT /NORESTART /SUPPRESSMSGBOXES /SP-"));
        assert!(inno.contains("O''Brien"));
        assert!(inno.contains(r"Start-Process -FilePath 'C:\Apps\Rivetline\rivetline.exe'"));

        let msi = msi_update_script(99, r"C:\a.msi", r"C:\l.log", r"C:\n.txt", None);
        assert!(msi.contains("msiexec.exe"));
        assert!(msi.contains("3010"));
    }

    #[test]
    fn detects_cargo_dev_dir_and_inno_uninstaller() {
        let dir = std::env::temp_dir().join(format!("wt-updater-inst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("deps")).unwrap();
        std::fs::create_dir_all(dir.join("build")).unwrap();
        assert!(is_cargo_dev_dir(&dir));
        assert!(!has_inno_uninstaller(&dir));

        std::fs::write(dir.join("unins000.exe"), b"stub").unwrap();
        assert!(has_inno_uninstaller(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plans_reflect_copy_kind() {
        let p_inno = plan(
            Kind::SetupExe,
            Path::new("setup.exe"),
            "0.2.0",
            &CopyKind::Installer,
        );
        assert_eq!(p_inno.restart, Restart::QuitAndRelaunch);

        let p_zip = plan(
            Kind::Archive,
            Path::new("app.zip"),
            "0.2.0",
            &CopyKind::Zip {
                dir: PathBuf::from("/tmp/app"),
                exe_name: "rivetline.exe".into(),
                swappable: true,
            },
        );
        assert_eq!(p_zip.restart, Restart::QuitAndRelaunch);

        let p_manual = plan(
            Kind::Archive,
            Path::new("app.tar.gz"),
            "0.2.0",
            &CopyKind::Other,
        );
        assert_eq!(p_manual.restart, Restart::Manual);
    }
}
