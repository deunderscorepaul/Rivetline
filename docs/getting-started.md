# Getting Started

This guide walks you through building **Rivetline**, extracting 3D vehicle models from War Thunder, opening skins, and exporting War Thunder–ready textures.

---

## Prerequisites

- **Rust** (Edition 2024 — tested with `rustc 1.99+`)
- **Operating System:**
  - **Windows** (`x86_64`, DirectX 12 / Vulkan backend via `wgpu`)
  - **macOS** (Apple Silicon or Intel, Metal backend via `wgpu`)
- *(Optional)* A local **War Thunder** installation to extract `.wtveh` 3D vehicle packs (only needed on one machine — `.wtveh` files are portable across Windows and macOS).

---

## Download Prebuilt Installers (Recommended)

Grab the latest build from **[GitHub Releases](https://github.com/deunderscorepaul/Rivetline/releases/latest)** — each release ships both native installers and portable archives:

- **Windows (`x86_64`):**
  - `Rivetline-v*-windows-x86_64-setup.exe` — Inno Setup 6 installer with Start Menu/Desktop shortcut, icon, uninstaller, and clean in-place upgrades
  - `rivetline-v*-windows-x86_64.zip` — portable archive
- **macOS (`arm64`):**
  - `Rivetline-v*-macos-arm64.dmg` — drag-to-Applications disk image containing `Rivetline.app` (`rivetline` + `rivetline-cli`)
  - `rivetline-v*-macos-arm64.tar.gz` — portable archive

---

## Building from Source

```bash
git clone https://github.com/deunderscorepaul/Rivetline.git
cd Rivetline

# Build both the desktop studio and CLI / MCP server
cargo build --release --workspace
```

Compiled binaries:
- **GUI Studio:** `target/release/rivetline` (`.exe` on Windows)
- **CLI & MCP Server:** `target/release/rivetline-cli` (`.exe` on Windows)

---

## Launching the Desktop Studio

Launch directly into the starter preview:
```bash
cargo run --release -p rivetline
```

Or open straight into a custom skin folder and `.wtveh` 3D model using CLI flags (loads in the background so the window appears immediately):
```bash
./target/release/rivetline \
  --skin /path/to/UserSkins/MySkin \
  --vehicle /path/to/vehicle.wtveh
```

> **Tip:** Both `--skin` and `--vehicle` are optional. You can open a skin folder without a 3D model, or attach a `.wtveh` pack alone to paint directly onto the stock vehicle textures.

### Screenshot Capture Flags (Optional)
For automated previews and documentation, `rivetline` also supports capturing a single PNG frame after background loading finishes:
```bash
./target/release/rivetline \
  --skin /path/to/skin \
  --vehicle /path/to/vehicle.wtveh \
  --capture-screenshot ./shot.png \
  --camera-yaw 40 --camera-pitch 28 --camera-zoom 0.25 \
  --view-mode pbr --workspace-view split --uv-zoom 1.0 --tool orbit
```
Supported `--view-mode` values: `pbr`, `albedo`, `mask`, `rough`, `metal`, `normals`, `uv`.  
Supported `--workspace-view` values: `3d`, `split`, `pixel2d`.  
Supported `--tool` values: `orbit`, `brush`, `erase`, `fill`, `pick`, `line`, `shape`, `decal`, `text`.

---

## Extracting Portable 3D Vehicle Packs (`.wtveh`)

War Thunder ships vehicle geometry and stock textures across `vromfs.bin`, `.grp`, and `.dxp` archives. The CLI wraps [`patodois/wt-unpack`](https://github.com/patodois/wt-unpack) to bundle an assembled LOD 0 vehicle (mesh, skeleton, materials, and embedded stock `_c`/`_n` textures) into a single portable `.wtveh` file.

```powershell
# List matching vehicles in your War Thunder installation
.\target\release\rivetline-cli.exe list-vehicles --filter ja37

# Pass --wt-dir if War Thunder is installed on a custom drive/path
.\target\release\rivetline-cli.exe list-vehicles --wt-dir "G:\Steam\steamapps\common\War Thunder" --filter maus

# Extract an aircraft and a tank into portable .wtveh packs
.\target\release\rivetline-cli.exe pack-vehicle saab_ja37di -o saab_ja37di.wtveh --wt-dir "G:\Steam\steamapps\common\War Thunder"
.\target\release\rivetline-cli.exe pack-vehicle pzkpfw_VIII_maus -o pzkpfw_VIII_maus.wtveh --wt-dir "G:\Steam\steamapps\common\War Thunder"
```

### Validating a `.wtveh` Pack
```bash
./target/release/rivetline-cli inspect-vehicle saab_ja37di.wtveh --bind-skin /path/to/UserSkins/MySkin
```
This verifies vertex/triangle counts, bounds, MikkTSpace tangents, embedded stock textures, and which material indices bind to your custom `.blk` slots.

### Cross-Machine Workflow (Windows → macOS)
1. Extract `.wtveh` packs once on a Windows PC with War Thunder installed.
2. Copy the `.wtveh` files (and any `UserSkins/` folders) to your Mac.
3. Open them in **Rivetline** on macOS Metal — no War Thunder installation required.

---

## Importing External 3D Models (`.glb`, `.gltf`, `.obj`)

You can also attach 3D meshes exported from the War Thunder CDK AssetViewer, Blender, or `wt-asset-explorer` via **File → Import 3D Mesh (.glb/.gltf/.obj)...** (or inspect via CLI):
```bash
./target/release/rivetline-cli inspect-mesh /path/to/vehicle.glb
```

---

## Saving & Exporting

### Editable Project Archives (`.wtskin`)
Use **File → Save Project (.wtskin)** to preserve your full non-destructive layer stack (paint layers, 2D/3D decals, vector text layers, procedural camos, smart weathering, and multi-variant `.blk` definitions) in a single ZIP-based archive.

### Exporting to War Thunder `UserSkins/`
- **Quick Export (`TGA32`) / Quick Re-Export (`Cmd/Ctrl + E`):** Fast uncompressed export into your last chosen `UserSkins/<skin>/` folder for instant in-hangar **`Alt + F9`** reload iteration.
- **Publish Export (`DXT5 / BC3` DDS + Mipmaps):** Generates game-ready mipmapped DDS files with matching `.blk` variants.
- **WT Live `.zip` Bundle:** Packages textures and multi-variant `.blk` files into a validated archive ready to upload.

> **Safety tip:** Back up your live War Thunder `UserSkins/` directory before overwriting existing custom skins.

---

## Additional CLI Utilities

```bash
# Inspect and validate a skin folder (.blk variants, DDS formats, channel stats)
./target/release/rivetline-cli inspect /path/to/UserSkins/MySkin --stats

# Unpack Dagor _c / _n DDS textures into standard PBR PNGs
./target/release/rivetline-cli unpack /path/to/UserSkins/MySkin -o ./unpacked_pbr

# Repack edited PBR PNGs into War Thunder DXT5 (BC3) DDS with mipmaps
./target/release/rivetline-cli pack-normal \
  --roughness rough.png --metallic metal.png --normal-gl normal.png -o custom_n.dds

# List all 25 MCP automation tools
./target/release/rivetline-cli tools
```
