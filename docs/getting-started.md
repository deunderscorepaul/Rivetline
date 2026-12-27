# Getting Started

This guide walks you through building **WT-SkinCraft**, extracting 3D vehicle models from War Thunder, opening skins, and exporting War Thunder–ready textures.

---

## Prerequisites

- **Rust** (Edition 2024 — tested with `rustc 1.99+`)
- **Operating System:**
  - **Windows** (`x86_64`, DirectX 12 / Vulkan backend via `wgpu`)
  - **macOS** (Apple Silicon or Intel, Metal backend via `wgpu`)
- *(Optional)* A local **War Thunder** installation to extract `.wtveh` 3D vehicle packs (only needed on one machine — `.wtveh` files are portable across Windows and macOS).

---

## Building from Source

```bash
git clone https://github.com/deunderscorepaul/WT-CustomSkinEditor.git
cd WT-CustomSkinEditor

# Build both the desktop studio and CLI / MCP server
cargo build --release --workspace
```

Compiled binaries:
- **GUI Studio:** `target/release/wt-skincraft` (`.exe` on Windows)
- **CLI & MCP Server:** `target/release/wt-skincraft-cli` (`.exe` on Windows)

---

## Launching the Desktop Studio

Launch directly into the starter preview:
```bash
cargo run --release -p wt-skincraft
```

Or open straight into a custom skin folder and `.wtveh` 3D model using CLI flags (loads in the background so the window appears immediately):
```bash
./target/release/wt-skincraft \
  --skin /path/to/UserSkins/MySkin \
  --vehicle /path/to/vehicle.wtveh
```

> **Tip:** Both `--skin` and `--vehicle` are optional. You can open a skin folder without a 3D model, or attach a `.wtveh` pack alone to paint directly onto the stock vehicle textures.

### Screenshot Capture Flags (Optional)
For automated previews and documentation, `wt-skincraft` also supports capturing a single PNG frame after background loading finishes:
```bash
./target/release/wt-skincraft \
  --skin /path/to/skin \
  --vehicle /path/to/vehicle.wtveh \
  --capture-screenshot ./shot.png \
  --camera-yaw 40 --camera-pitch 28 --camera-zoom 0.25 \
  --view-mode pbr --tool orbit
```
Supported `--view-mode` values: `pbr`, `albedo`, `mask`, `rough`, `metal`, `normals`, `uv`.  
Supported `--tool` values: `orbit`, `brush`, `erase`, `fill`, `pick`, `line`, `shape`, `decal`, `text`.

---

## Extracting Portable 3D Vehicle Packs (`.wtveh`)

War Thunder ships vehicle geometry and stock textures across `vromfs.bin`, `.grp`, and `.dxp` archives. The CLI wraps [`patodois/wt-unpack`](https://github.com/patodois/wt-unpack) to bundle an assembled LOD 0 vehicle (mesh, skeleton, materials, and embedded stock `_c`/`_n` textures) into a single portable `.wtveh` file.

```powershell
# List matching vehicles in your War Thunder installation
.\target\release\wt-skincraft-cli.exe list-vehicles --filter ja37

# Pass --wt-dir if War Thunder is installed on a custom drive/path
.\target\release\wt-skincraft-cli.exe list-vehicles --wt-dir "G:\Steam\steamapps\common\War Thunder" --filter maus

# Extract an aircraft and a tank into portable .wtveh packs
.\target\release\wt-skincraft-cli.exe pack-vehicle saab_ja37di -o saab_ja37di.wtveh --wt-dir "G:\Steam\steamapps\common\War Thunder"
.\target\release\wt-skincraft-cli.exe pack-vehicle pzkpfw_VIII_maus -o pzkpfw_VIII_maus.wtveh --wt-dir "G:\Steam\steamapps\common\War Thunder"
```

### Validating a `.wtveh` Pack
```bash
./target/release/wt-skincraft-cli inspect-vehicle saab_ja37di.wtveh --bind-skin /path/to/UserSkins/MySkin
```
This verifies vertex/triangle counts, bounds, MikkTSpace tangents, embedded stock textures, and which material indices bind to your custom `.blk` slots.

### Cross-Machine Workflow (Windows → macOS)
1. Extract `.wtveh` packs once on a Windows PC with War Thunder installed.
2. Copy the `.wtveh` files (and any `UserSkins/` folders) to your Mac.
3. Open them in **WT-SkinCraft** on macOS Metal — no War Thunder installation required.

---

## Importing External 3D Models (`.glb`, `.gltf`, `.obj`)

You can also attach 3D meshes exported from the War Thunder CDK AssetViewer, Blender, or `wt-asset-explorer` via **File → Import 3D Mesh (.glb/.gltf/.obj)...** (or inspect via CLI):
```bash
./target/release/wt-skincraft-cli inspect-mesh /path/to/vehicle.glb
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
./target/release/wt-skincraft-cli inspect /path/to/UserSkins/MySkin --stats

# Unpack Dagor _c / _n DDS textures into standard PBR PNGs
./target/release/wt-skincraft-cli unpack /path/to/UserSkins/MySkin -o ./unpacked_pbr

# Repack edited PBR PNGs into War Thunder DXT5 (BC3) DDS with mipmaps
./target/release/wt-skincraft-cli pack-normal \
  --roughness rough.png --metallic metal.png --normal-gl normal.png -o custom_n.dds

# List all 25 MCP automation tools
./target/release/wt-skincraft-cli tools
```
