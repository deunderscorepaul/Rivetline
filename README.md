<p align="left">
  <img src="assets/icon/rivetline-256.png" alt="Rivetline icon" width="72" />
</p>

# Rivetline — War Thunder 3D Custom Skin Editor

> [!NOTE]
> **Early Access / Active Development (AI-Assisted Project)**
>
> Rivetline works end-to-end with real extracted War Thunder 3D aircraft and tank models (`.wtveh`), 4K DDS/TGA skins, built-in vector text, a Paint.NET-style `2D Pixel` Editor with live mirroring, aircraft battle-damage texture generation (`_c_dmg` / `_n_dmg`), external editor live file-watch round-trip, and MCP automation. It is still under active development—always back up your `UserSkins/` folder before overwriting existing skins.

[![CI](https://github.com/deunderscorepaul/Rivetline/actions/workflows/ci.yml/badge.svg)](https://github.com/deunderscorepaul/Rivetline/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust Edition 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Platform: macOS & Windows](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)](#quickstart)

A native, cross-platform (**macOS Metal** & **Windows DX12/Vulkan**) 3D custom skin, decal, and camouflage designer for **War Thunder** aircraft and tanks, written in **Rust**.

Built by composing the open-source **Craft App Suite** ([`storytold/texturecraft`](https://github.com/storytold/texturecraft) & [`storytold/craft-libs`](https://github.com/storytold/craft-libs)) and the pure-Rust Dagor Engine unpacker ([`patodois/wt-unpack`](https://github.com/patodois/wt-unpack)) **without forking**, paired with a custom `wgpu` Dagor PBR + Tank Camo Compositor viewport.

![Rivetline Studio — Saab JA 37DI Viggen 3D PBR Viewport & Synchronized 4K 2D UV Canvas](docs/screenshots/aircraft-ja37di-monster-white.png)

---

## Screenshots

| Vector Text Tool (`T`) & 3D Frustum Projection | Multi-Part Tank Support (`PzKpfw VIII Maus` + Live Camo Compositor) |
| :---: | :---: |
| ![Saab JA 37DI with Vector Text Tool](docs/screenshots/aircraft-ja37di-text-tool.png) | ![PzKpfw VIII Maus in Rivetline](docs/screenshots/tank-maus-pbr.png) |

| Paint.NET-Style `2D Pixel` Editor (1:1 Grid & Mirroring) | PBR Roughness Channel Inspector (Hotkey `4`) |
| :---: | :---: |
| ![Rivetline 2D Pixel Editor View](docs/screenshots/pixel-editor-2d.png) | ![Saab JA 37DI Roughness Channel Inspector](docs/screenshots/aircraft-ja37di-roughness.png) |

---

## Documentation

- **[Getting Started](docs/getting-started.md)** — Building from source, extracting `.wtveh` 3D packs, CLI flags, importing `.glb`/`.gltf`/`.obj`, saving `.wtskin`, and exporting to `UserSkins/`.
- **[Tools & Authoring Workflow](docs/tools-and-workflow.md)** — Complete guide to all 9 tools, the built-in Vector Text Tool, native-4K 3D decal projection, procedural camo, smart weathering, layer blend modes, and shortcuts.
- **[Dagor PBR, `.blk` Variants & Vehicle Binding](docs/dagor-pbr-and-blk.md)** — Verified `_c`/`_n` channel polarities, RNM rivet preservation, `.blk` syntax & validator rules, and `.wtveh` auto-binding.
- **[MCP Server (AI Agent Automation)](docs/mcp.md)** — Setting up `rivetline-cli mcp` with Antigravity, Claude Code, Cursor, or Gemini CLI, full list of 25 tools, and batch `run-script` recipes.
- **[Architecture](docs/architecture.md)** — Workspace crate DAG, non-fork upstream policy, `BakedMeshMaps` bilinear projection design, `Arc<RgbaTexture>` undo model, and viewport mipmap pipeline.

---

## Key Features

- **Both Aircraft & Tanks (First-Class Support):**
  - Real assembled LOD 0 vehicles with multi-part tank slots (`Hull`, `Turret`, `Gun/Mantlet`, `Tracks`) and full non-square texture support (`4096×4096`, `4096×2048`, `2048×1024`).
  - Automatic material binding hides FX/helper/propeller/glass meshes (`aces_weapon_fire`, `dynamic_null`, `propeller_`) and renders unmodified pods/pylons with deduplicated stock textures.
  - **Multi-Variant `.blk` Export:** Share one texture set across sibling vehicle variants (e.g., `saab_ja37di` + `saab_ja37di_f21`, or `saab_jas39a` / `saab_jas39c`).
- **Built-In Vector Text Tool (`skrifa` + `tiny-skia`):**
  - Stamp razor-sharp, anti-aliased TrueType/OpenType text with rounded outer outlines behind full-weight fills, optional drop shadows, letter spacing, italic slant, and multi-line alignment directly in 2D UV or 3D frustum space.
  - Ships preset support for `impact`, `bahnschrift` (bold variable weight), `arial_bold`, `agency_bold`, `segoe_bold`, `consolas_bold`, and arbitrary `.ttf`/`.otf` paths via MCP.
- **Native-4K Crisp 3D Frustum Decal Projection:**
  - World-space projection across curved armor/fuselage UV seams powered by **2-pass UV-gutter dilation**, **seam-aware bilinear `sample_world`** with 3-corner affine border completion, **premultiplied-alpha filtering**, **2×2 sub-texel supersampling**, smooth depth/angle feathering, and bounding-sphere early-out acceleration.
  - Supports **`X = 0` mirroring**, **linked cross-part decals** (`Span All Parts`), and memory-efficient `Arc<RgbaTexture>` undo snapshots.
- **Full-Pyramid Viewport Mipmaps & Live Tank Camo Shader (`wgpu`):**
  - Generates full CPU box-filtered mipmap chains down to `1×1` for shimmer-free 4K previews at grazing angles.
  - Real-time preview of War Thunder's tank `_c` alpha camo-passthrough mask (`0` = custom paint blocks camo, `255` = in-game tileable camo bleeds through) with interactive **Scale**, **Rotation**, and **Wear** sliders.
- **9-Tool Studio Palette, Procedural Camos & Smart Weathering:**
  - `Orbit`, `Brush`, `Erase`, `Fill`, `Pick`, `Line`, `Shape`, `Decal`, and `Text` with Primary/Secondary colors, `X = 0` mirror symmetry, layer blend modes, and **RNM factory rivet preservation**.
  - Parallel **Mesh Map Baker** (AO, Curvature, World Height, Up-Normal) powering *Bare-Metal Edge Chipping*, *Crevice Grime (AO)*, *Lower-Hull Mud & Dust*, *Top Dust / Frost*, and **Tri-Planar 3D Camouflage**.
- **Paint.NET-Style `2D Pixel` Editor View (`3D` | `Split` | `2D Pixel`):**
  - Full-canvas 1:1 `NEAREST`-filtered pixel editor with up to **64× zoom**, automatic **1px pixel grid**, integer **`1–512 px`** Bresenham brush/eraser/line (`[`/`]` hotkeys + left-sidebar `Size (px)` slider), and live `(x, y)` coordinates.
  - **Live mirroring** across the vehicle (**`3D Vehicle`** world-space raycast mirror across separate UV islands) or canvas (**`UV H`** / **`UV V`**) with a cyan mirrored cursor box.
- **Aircraft Battle-Damage Skin Textures (`_c_dmg` / `_n_dmg`):**
  - Auto-generates damaged albedo & packed normal maps on export and auto-wires `.blk` `replace_tex` entries using **factory `_dmg` mask transfer** or **procedural bullet holes, bare-aluminum torn rims, bent normals & scorch halos**.
  - Toggle **`Intact` / `Damaged`** live in both 3D (transparent cutouts via alpha discard) and 2D (checkerboard behind cutouts).
- **External Editor Live File-Watch Round-Trip:**
  - Click **`Edit Slot in Editor`**, **`Edit Active Decal`**, or **`Watch File...`** to edit textures in Photoshop, GIMP, Krita, or Paint.NET and watch changes reload live onto the 3D viewport on every save (cross-platform polling with debounce).
- **AI Agent Ready (25 MCP Tools):**
  - Ships a headless JSON-RPC 2.0 MCP server (`rivetline-cli mcp`) with **25 tools** including `mesh_raycast`, `text_project_3d`, `text_stamp_uv`, `decal_project_3d`, `weathering_add_smart`, `slot_render_preview_png`, and `export_userskins`. See [docs/mcp.md](docs/mcp.md) and [.mcp.json](.mcp.json).
- **Cross-Machine Mac + Windows Workflow (`.wtveh`, `.glb`, `.gltf`, `.obj`):**
  - Extract any vehicle from a Windows War Thunder install into a portable `.wtveh` archive via CLI, then design skins in full 3D on macOS (or any PC without War Thunder installed).
  - Launch straight into a project via `--skin <dir> --vehicle <path>` (loaded asynchronously in the background).
- **War Thunder–Ready Exports:**
  - **Quick Export (`TGA32`)** & **`Cmd/Ctrl+E`** quick re-export for instant in-hangar `Alt+F9` hot-reload iteration.
  - **Publish Export (`DXT5` / `BC3` DDS + Mipmaps)** and one-click **WT Live `.zip` Bundle** packaging.

---

## Quickstart

### Prebuilt Installers (Recommended)
Download the latest release from **[GitHub Releases](https://github.com/deunderscorepaul/Rivetline/releases/latest)**:
- **Windows (`x86_64`):** `Rivetline-v*-windows-x86_64-setup.exe` (Inno Setup installer) or `rivetline-v*-windows-x86_64.zip` (portable)
- **macOS (`arm64`):** `Rivetline-v*-macos-arm64.dmg` (drag-to-Applications installer) or `rivetline-v*-macos-arm64.tar.gz` (portable)

### 1. Clone & Build from Source
```bash
git clone https://github.com/deunderscorepaul/Rivetline.git
cd Rivetline
cargo build --release --workspace
```

### 2. Run the Desktop Studio
```bash
# Starter studio preview
./target/release/rivetline

# Or open directly into a skin folder and extracted .wtveh 3D model
./target/release/rivetline --skin /path/to/UserSkins/MySkin --vehicle /path/to/vehicle.wtveh
```

### 3. Extract 3D Vehicle Models (Windows)
```powershell
# Search available vehicles in your War Thunder install
.\target\release\rivetline-cli.exe list-vehicles --filter ja37

# Pack an aircraft or tank into a portable .wtveh archive (pass --wt-dir if needed)
.\target\release\rivetline-cli.exe pack-vehicle saab_ja37di -o saab_ja37di.wtveh
.\target\release\rivetline-cli.exe pack-vehicle pzkpfw_VIII_maus -o pzkpfw_VIII_maus.wtveh

# Inspect and test auto-binding against a skin folder
.\target\release\rivetline-cli.exe inspect-vehicle saab_ja37di.wtveh --bind-skin /path/to/MySkin
```

---

## Keyboard Shortcuts

| Key / Input | Action |
| :--- | :--- |
| `1` – `7` | Solo Channel Inspector (`1` Final PBR, `2` Albedo, `3` Tank Camo Mask, `4` Roughness, `5` Metallic, `6` Normals, `7` UV Grid) |
| `V` / `H` | **Orbit** / Hand Pan tool |
| `B` / `E` | **Brush** / **Eraser** tool |
| `G` / `K` | **Fill** (Paint Bucket) / **Pick** (Color Picker) |
| `O` / `S` | **Line** / **Shape** tool |
| `D` / `T` | **Decal** Stamp / **Vector Text** tool |
| `X` | Swap Primary & Secondary colors |
| `[` / `]` | Decrease / Increase brush size |
| `Space` (hold) | Temporary Orbit (3D) / Pan (2D) |
| `F` | Frame camera to active mesh & reset 2D UV view |
| `Cmd/Ctrl + Z` / `Shift + Z` | Undo / Redo |
| `Cmd/Ctrl + E` | Quick Re-Export `TGA32` + `.blk` to last `UserSkins` folder (`Alt+F9` hangar reload) |
| `Right Drag` | Orbit camera anytime in 3D, or paint Secondary color in 2D |
| `Middle Drag` / `Scroll` | Pan / Zoom viewport |

---

## Roadmap

- [x] **Phase 0–1:** Lossless `.blk` AST & multi-variant validator, DXT5/BC3/TGA codec, verified Dagor PBR transcoder, `wt-unpack` bridge & portable `.wtveh` CLI packer.
- [x] **Phase 2:** Native `wgpu` 30 Dagor PBR + Live Tank Camo Compositor viewport (with full mipmap pyramid), `eframe`/`craft-libs` studio UI, 3D/2D split view, PBR brushes with `X=0` symmetry, decals, procedural camo, `.wtskin` project files, `.glb`/`.gltf`/`.obj` 3D model import, and `UserSkins` export.
- [x] **Phase 3:** Stroke-grouped Undo/Redo (`Arc<RgbaTexture>`), seam-aware native-4K 3D frustum decal projection with UV-gutter dilation & 2×2 supersampling, linked cross-part decals, and seamless tri-planar 3D camouflage.
- [x] **Phase 4:** Parallel AO, Curvature, World Height & Up-Normal mesh map baker powering automatic bare-metal edge chipping, crevice grime, lower-hull mud & dust, and top dust/frost weathering.
- [x] **Phase 5:** Built-in Vector Text Tool (`skrifa` + `tiny-skia`), 25-tool MCP server (`rivetline-cli mcp`), verified `.wtveh` auto-binding on real aircraft & tank packs, one-click `UserSkins` quick re-export (`Cmd/Ctrl+E`), and WT Live `.zip` bundles.
- [x] **Phase 6a:** Aircraft battle-damage skin textures (`_c_dmg` / `_n_dmg`) auto-generation (factory mask transfer + procedural bullet holes/scorch/bent normals), `.blk` auto-wiring, and live intact/damaged 3D & 2D viewport toggle.
- [x] **Phase 6b:** External editor live file-watch round-trip (edit active slot, decal, or any PNG/TGA/DDS in Photoshop/GIMP/Krita/Paint.NET and auto-reload on save).

---

## Credits & Upstream Projects

Rivetline stands on the shoulders of awesome open-source Rust projects:
- **[`storytold/texturecraft`](https://github.com/storytold/texturecraft)** & **[`storytold/craft-libs`](https://github.com/storytold/craft-libs)** (MIT / Apache-2.0) — Craft App Suite geometry (`texturecraft-geom`) and UI libraries (`craft`).
- **[`patodois/wt-unpack`](https://github.com/patodois/wt-unpack)** (MIT / Apache-2.0) — Clean-room Rust reader for Dagor Engine `vromfs`, `.grp`, `.dxp`, and vehicle assembly.

*War Thunder and the Dagor Engine are trademarks of Gaijin Entertainment. This is an independent, unofficial open-source community tool and is not affiliated with or endorsed by Gaijin Entertainment.*

---

## License

Dual-licensed under your choice of either:
- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

See [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
