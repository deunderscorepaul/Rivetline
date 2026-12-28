# Rivetline Auto-Updater

Rivetline includes a built-in auto-updater (`crates/wt-updater`, L0, pure safe Rust) inspired by [emmertex/chromaforge](https://github.com/emmertex/chromaforge).

## User Flow

- **Manual check:** Open **Help → Check for Updates…** in the desktop app, or run `rivetline-cli check-update [--prerelease] [--json]`.
- **Startup check (opt-in):** Disabled by default. Enable *"Check for updates when the app starts"* inside the Software Updates dialog to check GitHub Releases 4 seconds after launch.
- **Settings file:** Stored in `<config_dir>/Rivetline/updates.json` (override with `RIVETLINE_CONFIG_DIR`).
- **Disable completely:** Set `RIVETLINE_DISABLE_UPDATES=1` (also accepts `true`, `on`, `yes`).
- **Portable vs installer (Windows):**
  - Inno Setup installs (sibling `unins*.exe`) download and run `Rivetline-v<ver>-windows-x86_64-setup.exe` silently after Rivetline closes, then relaunch.
  - Portable zip copies download `rivetline-v<ver>-windows-x86_64.zip` and swap files in-place with rollback (`zipswap`).
  - macOS `.app` bundles mount `Rivetline-v<ver>-macos-arm64.dmg` read-only, verify `Info.plist` + minimum macOS version, swap atomically with rollback, and relaunch.
  - Linux AppImages swap atomically via a private `0700` helper script and relaunch.

## Security Model

1. **HTTPS & Origin Pinning:** Feed manifests, binaries, checksum lists, and signatures must use `https://` and originate strictly from `https://github.com/deunderscorepaul/Rivetline/releases/download/` (no path traversal or foreign origins).
2. **Fail-Closed Ed25519 Verification:** Before downloading a release binary, the updater fetches `SHA256SUMS.txt` and `SHA256SUMS.txt.sig` from the same release folder and verifies the detached signature using strict Ed25519 verification against keys pinned in `crates/wt-updater/src/signature.rs` (`UPDATE_PUBLIC_KEYS`).
   - If `UPDATE_PUBLIC_KEYS` is empty or the signature is missing/invalid, the app still notifies users and links to the GitHub release page, and refuses automatic downloads/installs.
3. **Anti-Replay Check:** The asset filename must contain `-v<version>-<os>-` or `-<version>-<os>-` as a whole token matching the offered release version.
4. **Resumable & Re-checked Downloads:** Downloads resume from `.part` via HTTP `Range`, enforce size caps, verify SHA-256 before moving into place, and re-hash the staged file immediately before installation.

## Maintainer Setup: Enabling Signed Auto-Installs

1. Generate an Ed25519 keypair outside the repository:
   ```bash
   rivetline-cli update-key new --out ~/keys/rivetline-update.key
   ```
2. Paste the printed base64 public key into `crates/wt-updater/src/signature.rs`:
   ```rust
   pub const UPDATE_PUBLIC_KEYS: &[&str] = &["<base64-public-key>"];
   ```
   (Multiple keys are supported for zero-downtime key rotation.)
3. Save the full contents of `~/keys/rivetline-update.key` (including the `rivetline-update-signing-secret:` prefix) into your GitHub repository secret named **`UPDATE_SIGNING_KEY`**.
4. Commit and tag a release (`vX.Y.Z`). The `finalize` job in `.github/workflows/release.yml` automatically generates `SHA256SUMS.txt`, builds `rivetline-cli` in an isolated no-secrets step, signs and verifies `SHA256SUMS.txt.sig`, generates `latest.json`, and uploads all three to the GitHub release.
