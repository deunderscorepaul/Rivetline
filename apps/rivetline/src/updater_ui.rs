//! Auto-update modal dialog, background startup polling, and Studio Slate UI integration.

use std::time::Duration;

use eframe::egui;
use wt_updater::{
    CheckState, DownloadState, UpdaterSession, disabled_by_env, open_release_page, reveal,
};

use crate::theme;

const STARTUP_DELAY_S: f64 = 4.0;
const TICK_MS: u64 = 200;

pub enum UpdateUiAction {
    Status(String),
    QuitForInstall(String),
}

pub struct UpdaterUi {
    session: UpdaterSession,
    pub open: bool,
    startup_scheduled: bool,
    startup_at: f64,
    startup_checking: bool,
    notified_version: Option<String>,
    startup_failure_note: Option<String>,
}

impl UpdaterUi {
    pub fn new(startup_failure_note: Option<String>) -> Self {
        Self {
            session: UpdaterSession::with_default_dirs(),
            open: false,
            startup_scheduled: false,
            startup_at: 0.0,
            startup_checking: false,
            notified_version: None,
            startup_failure_note,
        }
    }

    pub fn open_dialog(&mut self, trigger_check: bool) {
        self.open = true;
        if trigger_check
            && !disabled_by_env()
            && !self.session.checking()
            && matches!(self.session.check_state(), CheckState::Never)
        {
            let _ = self.session.start_check(false);
        }
    }

    pub fn release_page_url(&self) -> String {
        self.session.release_page_url()
    }

    pub fn available_badge(&self) -> Option<&str> {
        let avail = self.session.available()?;
        if self.session.already_seen(&avail.version) {
            return None;
        }
        Some(&avail.version)
    }

    /// Poll background threads and run the opt-in startup update check after a short delay.
    pub fn poll(&mut self, ctx: &egui::Context, allow_startup_check: bool) -> Option<String> {
        if self.session.poll() {
            ctx.request_repaint();
        }
        if self.session.checking() || self.session.downloading() {
            ctx.request_repaint_after(Duration::from_millis(TICK_MS));
        }

        if allow_startup_check && !disabled_by_env() {
            let now = ctx.input(|i| i.time);
            if !self.startup_scheduled {
                self.startup_scheduled = true;
                if self.session.prefs().check_at_startup {
                    self.startup_at = now + STARTUP_DELAY_S;
                    ctx.request_repaint_after(Duration::from_secs_f64(STARTUP_DELAY_S));
                }
            }
            if self.startup_at > 0.0 && now >= self.startup_at {
                self.startup_at = 0.0;
                if self.session.prefs().check_at_startup
                    && !self.session.checking()
                    && !wt_updater::network_unreachable()
                    && self.session.start_check(false).is_ok()
                {
                    self.startup_checking = true;
                }
            }
            if self.startup_checking && !self.session.checking() {
                self.startup_checking = false;
                if let Some(avail) = self.session.available()
                    && !self.session.already_seen(&avail.version)
                    && self.notified_version.as_deref() != Some(avail.version.as_str())
                {
                    let ver = avail.version.clone();
                    self.notified_version = Some(ver.clone());
                    return Some(format!(
                        "Update available: Rivetline v{ver} (Help → Check for Updates…)"
                    ));
                }
            }
        }

        None
    }

    pub fn show_modal(
        &mut self,
        ctx: &egui::Context,
        has_unsaved_edits: bool,
    ) -> Option<UpdateUiAction> {
        if !self.open {
            return None;
        }
        let mut is_open = self.open;
        let mut close_clicked = false;
        let mut action: Option<UpdateUiAction> = None;

        egui::Window::new("Software Updates")
            .open(&mut is_open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .frame(
                egui::Frame::new()
                    .fill(theme::colors::CARD_BG)
                    .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(448.0);
                let version = self.session.current_version();
                let platform = self.session.platform_label();
                let copy_label = self.session.copy_kind().label();

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Rivetline v{version}"))
                            .size(15.0)
                            .strong()
                            .color(theme::colors::TEXT_PRIMARY),
                    );
                    theme::badge_pill(ui, &platform, theme::colors::ACCENT);
                    theme::badge_pill(ui, &copy_label.to_ascii_uppercase(), theme::colors::TEAL);
                });

                if let Some(note) = &self.startup_failure_note {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("Previous update failed: {note}"))
                            .size(11.5)
                            .color(theme::colors::WARNING),
                    );
                }

                if disabled_by_env() {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Update checks are disabled by {}_{}.",
                            wt_updater::ENV_PREFIX,
                            wt_updater::DISABLE_ENV
                        ))
                        .size(12.0)
                        .color(theme::colors::WARNING),
                    );
                }

                if self.session.target().is_none() {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(
                            "This platform build does not have automatic updates. Visit the releases page to download manually.",
                        )
                        .size(12.0)
                        .color(theme::colors::TEXT_SECONDARY),
                    );
                }

                ui.add_space(10.0);
                match self.session.check_state().clone() {
                    CheckState::Running => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                egui::RichText::new("Checking for updates…")
                                    .color(theme::colors::TEXT_SECONDARY),
                            );
                        });
                    }
                    CheckState::Found(avail) => {
                        ui.label(
                            egui::RichText::new(format!("Version {} is available.", avail.version))
                                .size(13.5)
                                .strong()
                                .color(theme::colors::TEXT_PRIMARY),
                        );
                        let mut meta = avail.file.clone();
                        if let Some(date) = &avail.published {
                            meta = format!("{meta} · {date}");
                        }
                        if avail.size > 0 {
                            meta = format!("{meta} · {}", format_megabytes(avail.size));
                        }
                        ui.label(
                            egui::RichText::new(meta)
                                .size(11.5)
                                .color(theme::colors::TEXT_SECONDARY),
                        );

                        ui.add_space(4.0);
                        let desc = if !self.session.can_verify() {
                            "This build can't verify signed updates automatically (no signing public key is configured), so open the release page to download it."
                                .to_string()
                        } else if avail.offers_install {
                            format!("Download will verify the Ed25519 signature and {}", avail.action)
                        } else {
                            "Download will verify the Ed25519 signature and open the download folder so you can install it manually."
                                .to_string()
                        };
                        ui.label(
                            egui::RichText::new(desc)
                                .size(11.5)
                                .color(theme::colors::TEXT_SECONDARY),
                        );

                        let notes = avail.notes.trim();
                        if !notes.is_empty() {
                            ui.add_space(6.0);
                            egui::Frame::new()
                                .fill(theme::colors::CANVAS_BG)
                                .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                                .corner_radius(egui::CornerRadius::same(6))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .id_salt("wt_update_notes")
                                        .max_height(180.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(notes)
                                                    .size(11.5)
                                                    .color(theme::colors::TEXT_PRIMARY),
                                            );
                                        });
                                });
                        }
                    }
                    CheckState::Current => {
                        ui.label(
                            egui::RichText::new("You're up to date — this is the newest version.")
                                .size(12.5)
                                .color(theme::colors::SUCCESS),
                        );
                        self.render_last_checked(ui);
                    }
                    CheckState::Never => {
                        if let Some(err) = self.session.error() {
                            ui.label(
                                egui::RichText::new(err)
                                    .size(11.5)
                                    .color(theme::colors::WARNING),
                            );
                        } else {
                            self.render_last_checked(ui);
                        }
                    }
                }

                // Download progress / ready / failure area
                match self.session.download_state().clone() {
                    DownloadState::Idle => {}
                    DownloadState::Running { bytes, total } => {
                        ui.add_space(8.0);
                        let frac = if total > 0 {
                            (bytes as f64 / total as f64).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        let label = if total > 0 {
                            format!(
                                "{} of {} ({}%)",
                                format_megabytes(bytes),
                                format_megabytes(total),
                                (frac * 100.0).round() as u64
                            )
                        } else {
                            format!("{} downloaded", format_megabytes(bytes))
                        };
                        ui.add(egui::ProgressBar::new(frac).text(label));
                    }
                    DownloadState::Ready(staged) => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "{} is downloaded and signature-verified.",
                                staged.file
                            ))
                            .size(12.0)
                            .color(theme::colors::SUCCESS),
                        );
                        if has_unsaved_edits {
                            ui.label(
                                egui::RichText::new(
                                    "Tip: save your open project (.wtskin) before restarting.",
                                )
                                .size(11.0)
                                .color(theme::colors::WARNING),
                            );
                        }
                    }
                    DownloadState::Failed(why) => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(format!("Download failed: {why}"))
                                .size(11.5)
                                .color(theme::colors::WARNING),
                        );
                    }
                    DownloadState::Cancelled => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Download cancelled.")
                                .size(11.5)
                                .color(theme::colors::TEXT_MUTED),
                        );
                    }
                }

                if let Some(installed) = self.session.installed() {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(&installed.message)
                            .size(11.5)
                            .color(theme::colors::TEXT_PRIMARY),
                    );
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let checking = self.session.checking();
                    let downloading = self.session.downloading();
                    let ready = self.session.staged().is_some();
                    let found = self.session.available().cloned();
                    let can_verify = self.session.can_verify();

                    if ui
                        .add_enabled(
                            !checking && !disabled_by_env(),
                            egui::Button::new("Check Again"),
                        )
                        .clicked()
                    {
                        self.startup_failure_note = None;
                        if let Err(e) = self.session.start_check(true) {
                            action = Some(UpdateUiAction::Status(e));
                        }
                    }

                    if downloading {
                        if ui.button("Cancel Download").clicked() {
                            self.session.cancel_download();
                        }
                    } else if ready {
                        let offers_install = found.as_ref().is_none_or(|a| a.offers_install);
                        let btn_label = if offers_install {
                            "Install and Relaunch"
                        } else {
                            "Open Download Folder"
                        };
                        if theme::accent_button(ui, btn_label).clicked() {
                            match self.session.install_staged() {
                                Ok(out) if out.exit => {
                                    action = Some(UpdateUiAction::QuitForInstall(out.message));
                                }
                                Ok(out) => {
                                    action = Some(UpdateUiAction::Status(out.message));
                                }
                                Err(e) => {
                                    action = Some(UpdateUiAction::Status(format!(
                                        "Update install failed: {e}"
                                    )));
                                }
                            }
                        } else if let Some(staged) = self.session.staged()
                            && ui.button("Reveal File").clicked()
                            && let Err(e) = reveal(&staged.path)
                        {
                            action = Some(UpdateUiAction::Status(e.to_string()));
                        }
                    } else if let Some(ref avail) = found {
                        if can_verify {
                            if theme::accent_button(ui, "Download").clicked()
                                && let Err(e) = self.session.start_download()
                            {
                                action = Some(UpdateUiAction::Status(e));
                            }
                        } else if theme::accent_button(ui, "Open Release Page").clicked() {
                            let url = self.session.release_page_url();
                            if let Err(e) = open_release_page(&url) {
                                action = Some(UpdateUiAction::Status(e.to_string()));
                            }
                        }
                        if ui.button("Skip This Version").clicked() {
                            self.session.skip_version(&avail.version);
                            action = Some(UpdateUiAction::Status(format!(
                                "Skipped Rivetline v{} for startup notifications.",
                                avail.version
                            )));
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                    });
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                let mut check_at_startup = self.session.prefs().check_at_startup;
                let mut prerelease = self.session.prefs().prerelease;
                ui.checkbox(&mut check_at_startup, "Check for updates when the app starts");
                ui.checkbox(
                    &mut prerelease,
                    "Include prereleases (release candidates)",
                );
                if check_at_startup != self.session.prefs().check_at_startup
                    || prerelease != self.session.prefs().prerelease
                {
                    let pre_changed = prerelease != self.session.prefs().prerelease;
                    if let Err(e) = self
                        .session
                        .set_prefs(Some(check_at_startup), Some(prerelease))
                    {
                        action = Some(UpdateUiAction::Status(format!(
                            "Could not save update settings: {e}"
                        )));
                    } else if pre_changed && !disabled_by_env() {
                        let _ = self.session.start_check(true);
                    }
                }
                if !self.session.persistent() {
                    ui.label(
                        egui::RichText::new("Update preferences are not persisted in this session.")
                            .size(10.5)
                            .color(theme::colors::TEXT_MUTED),
                    );
                }
            });

        self.open = is_open && !close_clicked;
        action
    }

    fn render_last_checked(&self, ui: &mut egui::Ui) {
        if let Some(secs) = self.session.last_checked_ago_secs() {
            ui.label(
                egui::RichText::new(ago_text(secs))
                    .size(11.5)
                    .color(theme::colors::TEXT_MUTED),
            );
            ui.ctx()
                .request_repaint_after(Duration::from_secs(next_tick_secs(secs)));
        }
    }
}

fn ago_text(seconds: i64) -> String {
    match seconds {
        ..10 => "Last checked just now".to_string(),
        10..60 => format!("Last checked {seconds} seconds ago"),
        60..120 => "Last checked 1 minute ago".to_string(),
        120..3600 => format!("Last checked {} minutes ago", seconds / 60),
        3600..7200 => "Last checked 1 hour ago".to_string(),
        _ => format!("Last checked {} hours ago", seconds / 3600),
    }
}

fn next_tick_secs(seconds: i64) -> u64 {
    let seconds = seconds.max(0);
    let unit = match seconds {
        ..60 => {
            return if seconds < 10 {
                (10 - seconds) as u64
            } else {
                1
            };
        }
        60..3600 => 60,
        _ => 3600,
    };
    (unit - seconds % unit) as u64
}

fn format_megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 10.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} MB", mb.floor())
    }
}
