# Contributing to WT-SkinCraft

Thank you for your interest in contributing to **WT-SkinCraft**!

## Core Engineering Rules

1. **Zero `unsafe` Code:** The workspace enforces `unsafe_code = "forbid"` in `Cargo.toml`. All contributions must stay 100% safe Rust.
2. **Wrap Upstream Crates — Do Not Fork:** We depend on [`storytold/texturecraft`](https://github.com/storytold/texturecraft), [`storytold/craft-libs`](https://github.com/storytold/craft-libs), and [`patodois/wt-unpack`](https://github.com/patodois/wt-unpack) at pinned revisions. Generic improvements (such as DDS codecs) should be contributed upstream when possible.
3. **Cross-Platform Parity (macOS + Windows):** Every PR must compile and pass tests on both **macOS (Metal)** and **Windows (DX12/Vulkan)**. Do not hardcode OS-specific paths or shell commands outside `cfg(target_os = ...)` helpers.
4. **No Copyrighted Game Assets or Third-Party Skins in Git:** Never commit War Thunder game archives (`.vromfs.bin`, `.grp`, `.dxp.bin`), extracted `.wtveh` packs, or third-party WT Live skins (`.dds`/`.tga`). Keep local test skins inside `samples/` (which is gitignored).
5. **Preserve Crate Layering:**
   - L0 Domain Formats: `wt-blk`, `wt-dds`
   - L1 Engine/Bridge: `wt-dagor-pbr`, `wt-model-bridge`
   - L2 Project Model: `wt-project`
   - L3 GPU Renderer: `wt-viewport`
   - L4 Applications: `apps/wt-skincraft`, `apps/wt-skincraft-cli`
   Lower-level crates must never depend on higher-level crates.

## Local Development Workflow

```bash
# Run all unit & integration tests
cargo test --workspace

# Check lints across all crates
cargo clippy --workspace --all-targets

# Format code before committing
cargo fmt --all

# Refresh README demo screenshots (100% procedural, copyright-safe)
cargo run -p wt-skincraft -- --capture-demo docs/screenshots
```

## Pull Request Process

1. Fork the repository and create a feature branch from `main` (e.g. `feat/3d-frustum-decals`, `fix/non-square-mipmaps`).
2. Keep commits focused and descriptive (Conventional Commits style: `feat:`, `fix:`, `docs:`, `refactor:`, `test:`).
3. Ensure `cargo test --workspace`, `cargo clippy --workspace --all-targets`, and `cargo fmt --all --check` pass locally.
4. Fill out the Pull Request template, including before/after screenshots for any viewport or UI change.
5. By submitting a PR, you agree that your contribution is dual-licensed under **MIT OR Apache-2.0**.
