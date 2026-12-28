//! Linux AppImage atomic swap helper (private 0700 folder + `O_EXCL` script).

#![cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(all(unix, not(target_os = "macos")))]
use crate::error::UpdateError;

pub(super) const WAIT_FOR_EXIT: Duration = Duration::from_secs(30);
const SCRIPT_NAME: &str = "swap.sh";

pub(super) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub(super) struct Swap<'a> {
    pub running: &'a Path,
    pub staged: &'a Path,
    pub old: &'a Path,
    pub note: &'a Path,
    pub folder: &'a Path,
    pub pid: u32,
    pub wait: Duration,
}

pub(super) fn swap_script(swap: &Swap) -> String {
    let q = |p: &Path| sh_quote(&p.to_string_lossy());
    let tenths = swap.wait.as_millis().div_ceil(100).max(1);
    let secs = swap.wait.as_secs_f64();
    format!(
        "#!/bin/sh\n\
         pid={pid}\n\
         running={running}\n\
         staged={staged}\n\
         old={old}\n\
         note={note}\n\
         folder={folder}\n\
         PATH=\"${{PATH:+$PATH:}}/usr/bin:/bin\"\n\
         export PATH\n\
         trap 'rm -f -- \"$folder\"/{script}; rmdir -- \"$folder\" 2>/dev/null' EXIT\n\
         fail() {{\n\
           rm -f -- \"$staged\"\n\
           printf '%s\\n' \"$1\" > \"$note\"\n\
           exit 1\n\
         }}\n\
         i=0\n\
         while kill -0 \"$pid\" 2>/dev/null; do\n\
           [ \"$i\" -ge {tenths} ] && fail 'Rivetline was still running after {secs:.0}s; update cancelled.'\n\
           sleep 0.1\n\
           i=$((i+1))\n\
         done\n\
         [ -f \"$staged\" ] || fail 'The staged AppImage disappeared before it could be installed.'\n\
         if [ -d \"$old\" ] && [ ! -L \"$old\" ]; then\n\
           fail 'A folder is in the way of the backup .old path.'\n\
         fi\n\
         rm -f -- \"$old\" || fail 'Could not remove the previous .old AppImage.'\n\
         ln -- \"$running\" \"$old\" 2>/dev/null || cp -p -- \"$running\" \"$old\" || fail 'Could not back up the running AppImage.'\n\
         mv -f -- \"$staged\" \"$running\" || fail 'Could not put the new AppImage in place.'\n\
         exec \"$running\" </dev/null >/dev/null 2>&1\n",
        pid = swap.pid,
        running = q(swap.running),
        staged = q(swap.staged),
        old = q(swap.old),
        note = q(swap.note),
        folder = q(swap.folder),
        script = SCRIPT_NAME,
    )
}

pub(super) fn script_base(runtime_dir: Option<OsString>, fallback: &Path) -> PathBuf {
    if let Some(dir) = runtime_dir.map(PathBuf::from)
        && dir.is_absolute()
        && dir.is_dir()
    {
        return dir;
    }
    fallback.to_path_buf()
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn start(
    base: &Path,
    make_script: impl FnOnce(&Path) -> String,
    staged: &Path,
) -> Result<(), UpdateError> {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};

    static SEQ: AtomicU32 = AtomicU32::new(0);
    let result = (|| -> Result<PathBuf, std::io::Error> {
        let mut dir_builder = fs::DirBuilder::new();
        dir_builder.mode(0o700);
        let folder = loop {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!(
                "{}-update-{}-{}",
                crate::APP_BINARY,
                std::process::id(),
                n
            ));
            match dir_builder.create(&candidate) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let script_path = folder.join(SCRIPT_NAME);
        let body = make_script(&folder);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script_path)?;
        file.write_all(body.as_bytes())?;
        drop(file);
        Command::new("/bin/sh")
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        Ok(folder)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(staged);
        return Err(UpdateError::Install(format!(
            "could not launch AppImage swap helper: {e}"
        )));
    }
    Ok(())
}

pub(super) fn remove_previous(appimage: Option<OsString>) -> std::io::Result<Option<PathBuf>> {
    let Some(path) = appimage.map(PathBuf::from).filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let old = path.with_file_name(format!("{name}.old"));
    match std::fs::symlink_metadata(&old) {
        Ok(m) if m.file_type().is_file() => std::fs::remove_file(&old).map(|()| Some(old)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_generates_swap_script() {
        assert_eq!(sh_quote("/tmp/my app's"), "'/tmp/my app'\\''s'");
        let script = swap_script(&Swap {
            running: Path::new("/home/u/Rivetline.AppImage"),
            staged: Path::new("/home/u/Rivetline.AppImage.new-1"),
            old: Path::new("/home/u/Rivetline.AppImage.old"),
            note: Path::new("/tmp/note.txt"),
            folder: Path::new("/tmp/upd"),
            pid: 777,
            wait: Duration::from_secs(10),
        });
        assert!(script.contains("pid=777"));
        assert!(script.contains("mv -f -- \"$staged\" \"$running\""));
        assert!(script.contains("exec \"$running\""));
    }
}
