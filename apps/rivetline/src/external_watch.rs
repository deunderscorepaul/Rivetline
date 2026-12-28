//! Cross-platform live file-watch round-trip for external 2D editors
//! (Photoshop, GIMP, Krita, Paint.NET).
//!
//! Uses a lightweight background polling thread with debounce rather than OS
//! notify handles so atomic temp-file-rename saves used by many image editors
//! always trigger a clean reload without stale inode watches.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use eframe::egui;
use wt_dds::{ExportFormat, ExportOptions, RgbaTexture, read_texture, write_texture};

#[derive(Debug, Clone)]
pub enum WatchTarget {
    SlotPaintLayer { slot_idx: usize, layer_name: String },
    DecalLayer { slot_idx: usize, layer_idx: usize },
}

pub enum WatchEvent {
    Reloaded {
        target: WatchTarget,
        path: PathBuf,
        texture: RgbaTexture,
    },
    Error {
        path: PathBuf,
        message: String,
    },
}

pub struct ExternalFileWatcher {
    pub path: PathBuf,
    pub target: WatchTarget,
    pub reload_count: u32,
    pub last_error: Option<String>,
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<WatchEvent>,
}

impl ExternalFileWatcher {
    pub fn start(path: PathBuf, target: WatchTarget, ctx: egui::Context) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let path_bg = path.clone();
        let target_bg = target.clone();
        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            let mut last_sig = file_signature(&path_bg);
            while !stop_bg.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(250));
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let sig = file_signature(&path_bg);
                if sig.is_some() && sig != last_sig {
                    // Debounce so editors finish writing/renaming before we decode.
                    thread::sleep(Duration::from_millis(120));
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let confirmed_sig = file_signature(&path_bg);
                    match read_texture(&path_bg) {
                        Ok(texture) => {
                            last_sig = confirmed_sig;
                            let _ = tx.send(WatchEvent::Reloaded {
                                target: target_bg.clone(),
                                path: path_bg.clone(),
                                texture,
                            });
                            ctx.request_repaint();
                        }
                        Err(e) => {
                            // Keep `last_sig` unchanged so a transient half-written file retries next poll.
                            let _ = tx.send(WatchEvent::Error {
                                path: path_bg.clone(),
                                message: format!("{e:#}"),
                            });
                            ctx.request_repaint();
                        }
                    }
                }
            }
        });

        Self {
            path,
            target,
            reload_count: 0,
            last_error: None,
            stop,
            rx,
        }
    }

    pub fn poll(&mut self) -> Vec<WatchEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            match &ev {
                WatchEvent::Reloaded { .. } => {
                    self.reload_count = self.reload_count.saturating_add(1);
                    self.last_error = None;
                }
                WatchEvent::Error { message, .. } => {
                    self.last_error = Some(message.clone());
                }
            }
            events.push(ev);
        }
        events
    }

    pub fn reload_now(&mut self) -> Result<RgbaTexture> {
        let tex =
            read_texture(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
        self.reload_count = self.reload_count.saturating_add(1);
        self.last_error = None;
        Ok(tex)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for ExternalFileWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn file_signature(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Write a staging PNG32 into a dedicated temporary directory for external editing.
pub fn stage_temp_png(stem: &str, tex: &RgbaTexture) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("rivetline_live_edit");
    fs::create_dir_all(&dir)?;
    let safe_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = if safe_stem.is_empty() {
        "rivetline_edit.png".to_string()
    } else {
        format!("{safe_stem}.png")
    };
    let path = dir.join(filename);
    write_texture(
        tex,
        &path,
        ExportOptions {
            format: ExportFormat::Png32,
            ..Default::default()
        },
    )?;
    Ok(path)
}

/// Open `path` with the operating system's default application for that file type.
pub fn open_in_default_editor(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(path).spawn()?;
        Ok(())
    }
}
