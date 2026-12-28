//! Rivetline auto updater (L0, pure safe Rust).
//!
//! Checks GitHub Releases (`latest.json` static manifest first, Releases API fallback),
//! verifies `SHA256SUMS.txt` against a pinned Ed25519 signature (`SHA256SUMS.txt.sig`) before
//! downloading, performs resumable size- and SHA-256-checked downloads, and installs updates
//! across Windows (Inno Setup, MSI, or portable zip swap), macOS (in-process DMG swap), and
//! Linux (AppImage atomic swap).

pub mod checksum;
pub mod keygen;
pub mod signature;

mod check;
mod download;
mod error;
mod http;
mod install;
mod release;
mod session;
mod target;
mod version;

pub const REPOSITORY: &str = "deunderscorepaul/Rivetline";
pub const DISPLAY_NAME: &str = "Rivetline";
pub const APP_BINARY: &str = "rivetline";
pub const CLI_BINARY: &str = "rivetline-cli";
pub const MACOS_BUNDLE_ID: &str = "com.rivetline.app";
pub const ENV_PREFIX: &str = "RIVETLINE";

pub use check::{
    Cache, Checked, MAX_DOWNLOAD_BYTES, Options, REUSE_AFTER, Update, api_url, check, from_release,
    manifest_url, network_unreachable, release_download_prefix, release_page_url,
};
pub use download::{Downloaded, Progress, download, hash_file, part_path, recheck, stage_dir};
pub use error::{NO_KEY, UpdateError};
pub use http::user_agent;
pub use install::{
    CopyKind, Outcome, Plan, Restart, Start, clean_up_after_update, confirm_update, copy_kind,
    install, install_with, is_command_line_tool, mark_command_line_tool, on_start,
    open_release_page, plan, reveal, runs_from_appimage,
};
pub use release::{Release, newest, version_of};
pub use session::{
    Available, CheckState, DISABLE_ENV, DownloadState, InstalledOutcome, Prefs, SeenVersion,
    Staged, UpdaterSession, config_dir, default_stage_dir, disabled_by_env, disabled_by_value,
};
pub use signature::{SIG_FILE, SUMS_FILE, UPDATE_PUBLIC_KEYS, UpdateKey};
pub use target::{Asset, Kind, Os, Target};
pub use version::Version;
