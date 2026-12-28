//! Platform target & release asset classification for Rivetline.
//!
//! Matches Rivetline's real GitHub Release asset naming:
//! - Windows installer: `Rivetline-v<ver>-windows-x86_64-setup.exe`
//! - Windows archive:   `rivetline-v<ver>-windows-x86_64.zip` (or `...-portable.zip`)
//! - macOS installer:   `Rivetline-v<ver>-macos-arm64.dmg`
//! - macOS archive:     `rivetline-v<ver>-macos-arm64.tar.gz`
//! - Linux AppImage:    `rivetline-v<ver>-linux-x86_64.AppImage`
//! - Plus `.msi` and `x64`/`aarch64` aliases.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Macos,
    Linux,
}

impl Os {
    pub fn slug(self) -> &'static str {
        match self {
            Os::Windows => "windows",
            Os::Macos => "macos",
            Os::Linux => "linux",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Windows Inno Setup installer (`-setup.exe`).
    SetupExe,
    /// Windows Installer package (`.msi`).
    Msi,
    /// macOS disk image (`.dmg`).
    Dmg,
    /// Linux AppImage (`.AppImage`).
    AppImage,
    /// Zip or tarball archive (portable self-update on Windows zip copies, manual elsewhere).
    Archive,
    /// `SHA256SUMS.txt` checksum list.
    Checksums,
}

impl Kind {
    pub fn rank(self) -> u8 {
        match self {
            Kind::SetupExe | Kind::Msi | Kind::Dmg | Kind::AppImage => 0,
            Kind::Archive => 1,
            Kind::Checksums => 9,
        }
    }

    pub fn of(name: &str) -> Option<Kind> {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with("sha256sums.txt") || lower.ends_with("sha256sums") {
            return Some(Kind::Checksums);
        }
        if lower.ends_with(".zsync") || lower.ends_with(".sig") {
            return None;
        }
        if lower.ends_with("-setup.exe") {
            return Some(Kind::SetupExe);
        }
        if lower.ends_with(".msi") {
            return Some(Kind::Msi);
        }
        if lower.ends_with(".dmg") {
            return Some(Kind::Dmg);
        }
        if lower.ends_with(".appimage") {
            return Some(Kind::AppImage);
        }
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".zip") {
            return Some(Kind::Archive);
        }
        None
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::SetupExe => "setup_exe",
            Kind::Msi => "msi",
            Kind::Dmg => "dmg",
            Kind::AppImage => "appimage",
            Kind::Archive => "archive",
            Kind::Checksums => "checksums",
        }
    }
}

/// Ordered longest-first so `-setup.exe` and `.tar.gz` match as whole suffixes.
const INSTALL_EXTENSIONS: &[&str] = &[
    "-setup.exe",
    ".appimage",
    ".tar.gz",
    ".msi",
    ".dmg",
    ".tgz",
    ".zip",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub kind: Kind,
}

impl Asset {
    pub fn new(
        name: impl Into<String>,
        url: impl Into<String>,
        size: u64,
        sha256: Option<String>,
    ) -> Option<Asset> {
        let name = name.into();
        let kind = Kind::of(&name)?;
        Some(Asset {
            name,
            url: url.into(),
            size,
            sha256,
            kind,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub os: Os,
    pub arch: &'static str,
}

impl Target {
    pub fn current() -> Option<Target> {
        Target::of(
            std::env::consts::OS,
            machine_arch(std::env::consts::ARCH, translated()),
        )
    }

    pub fn of(os: &str, arch: &str) -> Option<Target> {
        let (os, arch) = match (os, arch) {
            ("windows", "x86_64") => (Os::Windows, "x86_64"),
            ("windows", "aarch64") => (Os::Windows, "arm64"),
            ("macos", "aarch64") => (Os::Macos, "arm64"),
            ("macos", "x86_64") => (Os::Macos, "x86_64"),
            ("linux", "x86_64") => (Os::Linux, "x86_64"),
            ("linux", "aarch64") => (Os::Linux, "aarch64"),
            _ => return None,
        };
        Some(Target { os, arch })
    }

    pub fn slug(self) -> String {
        format!("{}-{}", self.os.slug(), self.arch)
    }

    fn arch_aliases(&self) -> &'static [&'static str] {
        match self.arch {
            "x86_64" => &["x86_64", "x64"],
            "arm64" => &["arm64", "aarch64"],
            _ => &[],
        }
    }

    /// Match a non-portable installation artifact for this platform.
    /// Excludes `-portable` archives; installers win over plain archives via [`Kind::rank`].
    pub fn matches_name(&self, name: &str) -> bool {
        matches!(self.platform_part(name), Some(false))
    }

    /// Match a portable copy's artifact for this platform.
    /// On Windows, selects `.zip` archives (with or without `-portable`) and excludes
    /// installers (`SetupExe`/`Msi`) so a portable copy never installs elsewhere.
    pub fn matches_portable(&self, name: &str) -> bool {
        match self.platform_part(name) {
            Some(true) => true,
            Some(false) => !matches!(Kind::of(name), Some(Kind::SetupExe | Kind::Msi)),
            None => false,
        }
    }

    fn platform_part(&self, name: &str) -> Option<bool> {
        let lower = name.to_ascii_lowercase();
        let stem = INSTALL_EXTENSIONS
            .iter()
            .find_map(|ext| lower.strip_suffix(ext))?;
        let (stem, portable) = match stem.strip_suffix("-portable") {
            Some(s) => (s, true),
            None => (stem, false),
        };
        let front = self
            .arch_aliases()
            .iter()
            .find_map(|alias| stem.strip_suffix(&format!("-{}-{alias}", self.os.slug())))?;
        front
            .split_once('-')
            .filter(|(binary, version)| !binary.is_empty() && !version.is_empty())?;
        Some(portable)
    }

    pub fn describe(&self) -> String {
        match self.os {
            Os::Windows => {
                format!(
                    "run the {} installer and then start the app again",
                    self.words_for_arch()
                )
            }
            Os::Macos => {
                "copy the app out of the disk image over this installation and start it again"
                    .into()
            }
            Os::Linux => "replace this program with the new one and start it again".into(),
        }
    }

    fn words_for_arch(&self) -> &'static str {
        match self.arch {
            "x86_64" => "64-bit",
            "arm64" => "ARM64",
            other => other,
        }
    }
}

fn machine_arch(build_arch: &'static str, translated: bool) -> &'static str {
    if translated && build_arch == "x86_64" {
        "aarch64"
    } else {
        build_arch
    }
}

fn translated() -> bool {
    if !(cfg!(target_os = "macos") && cfg!(target_arch = "x86_64")) {
        return false;
    }
    static TRANSLATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRANSLATED.get_or_init(|| {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "sysctl.proc_translated"])
            .output()
            .is_ok_and(|o| o.status.success() && o.stdout.trim_ascii() == b"1")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_real_rivetline_release_assets() {
        let win = Target::of("windows", "x86_64").unwrap();
        let mac = Target::of("macos", "aarch64").unwrap();
        let mac_intel = Target::of("macos", "x86_64").unwrap();
        let lin = Target::of("linux", "x86_64").unwrap();

        assert_eq!(
            Kind::of("Rivetline-v0.1.5-windows-x86_64-setup.exe"),
            Some(Kind::SetupExe)
        );
        assert_eq!(
            Kind::of("rivetline-v0.1.5-windows-x86_64.zip"),
            Some(Kind::Archive)
        );
        assert_eq!(
            Kind::of("Rivetline-v0.1.5-macos-arm64.dmg"),
            Some(Kind::Dmg)
        );
        assert_eq!(
            Kind::of("rivetline-v0.1.5-macos-arm64.tar.gz"),
            Some(Kind::Archive)
        );
        assert_eq!(Kind::of("SHA256SUMS.txt"), Some(Kind::Checksums));
        assert_eq!(Kind::of("SHA256SUMS.txt.sig"), None);
        assert_eq!(
            Kind::of("rivetline-v0.1.5-linux-x86_64.AppImage.zsync"),
            None
        );

        assert!(win.matches_name("Rivetline-v0.1.5-windows-x86_64-setup.exe"));
        assert!(win.matches_name("rivetline-0.1.5-windows-x64.msi"));
        assert!(win.matches_name("rivetline-v0.1.5-windows-x86_64.zip"));
        assert!(!win.matches_name("rivetline-v0.1.5-windows-x86_64-portable.zip"));
        assert!(!win.matches_name("Rivetline-v0.1.5-macos-arm64.dmg"));
        assert!(!win.matches_name("rivetline-v0.1.5-windows-arm64-setup.exe"));

        // Portable Windows copy takes zip and never setup.exe / msi
        assert!(win.matches_portable("rivetline-v0.1.5-windows-x86_64.zip"));
        assert!(win.matches_portable("rivetline-v0.1.5-windows-x64-portable.zip"));
        assert!(!win.matches_portable("Rivetline-v0.1.5-windows-x86_64-setup.exe"));
        assert!(!win.matches_portable("rivetline-v0.1.5-windows-x64.msi"));

        // macOS arm64 vs intel
        assert!(mac.matches_name("Rivetline-v0.1.5-macos-arm64.dmg"));
        assert!(mac.matches_name("rivetline-v0.1.5-macos-aarch64.tar.gz"));
        assert!(!mac.matches_name("Rivetline-v0.1.5-macos-x86_64.dmg"));
        assert!(mac_intel.matches_name("Rivetline-v0.1.5-macos-x64.dmg"));
        assert!(!mac_intel.matches_name("Rivetline-v0.1.5-macos-arm64.dmg"));

        // Linux
        assert!(lin.matches_name("rivetline-v0.1.5-linux-x86_64.AppImage"));
        assert!(!lin.matches_name("rivetline-v0.1.5-linux-aarch64.AppImage"));

        // Rosetta maps x86_64 macOS build to aarch64
        assert_eq!(machine_arch("x86_64", true), "aarch64");
        assert_eq!(machine_arch("x86_64", false), "x86_64");
    }
}
