# WT-SkinCraft — War Thunder 3D Custom Skin Editor

[![CI](https://github.com/deunderscorepaul/WT-CustomSkinEditor/actions/workflows/ci.yml/badge.svg)](https://github.com/deunderscorepaul/WT-CustomSkinEditor/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust Edition 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Platform: macOS & Windows](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)](#quickstart)

A native, cross-platform (**macOS Metal** & **Windows DX12/Vulkan**) 3D custom skin, decal, and camouflage designer for **War Thunder** aircraft and tanks, written in **Rust**.

Built by composing the open-source **Craft App Suite** ([`storytold/texturecraft`](https://github.com/storytold/texturecraft) & [`storytold/craft-libs`](https://github.com/storytold/craft-libs)) and the pure-Rust Dagor Engine unpacker ([`patodois/wt-unpack`](https://github.com/patodois/wt-unpack)) **without forking**, paired with a custom `wgpu` Dagor PBR + Tank Camo Compositor viewport.

![WT-SkinCraft Studio — 3D Hangar PBR Viewport, Synchronized 2D UV Canvas, Procedural Camo & Decal Layers](docs/screenshots/studio-pbr-camo.png)

---

## Key Features

- **Both Aircraft & Tanks (First-Class Support):**
  - Multi-part tank meshes (`body`, `turret`, `gun`, `tracks`) with full non-square texture support (`4096×4096`, `4096×2048`, `2048×1024`).
  - Aircraft liveries (`_c`, `_n`) plus special auxiliary slots (`jet_flame_diamonds`, `aircraft_normal_detail_n`, tileable tank camo swatches like `ger_camo_bronzegruen`).
  - **Multi-Variant `.blk` Export:** Share one texture set across sibling vehicle variants (e.g., `saab_jas39a`, `saab_jas39c`, `saab_jas39c_hungary`, `saab_jas39c_south_africa`, `saab_jas39c_thailand`).
- **Live Tank Camo Mask & Preview Shader (`wgpu`):**
  - Real-time preview of War Thunder's tank `_c` alpha camo-passthrough mask (`0` = custom paint blocks camo, `255` = in-game tileable camo bleeds through) with interactive **Scale**, **Rotation**, and **Wear** sliders.
- **3D Decal Projection, PBR Brushes & Procedural Camos:**
  - Stamp PNG/WEBP decals onto the 3D surface or 2D UV sheet with automatic tank-camo blocking under decals.
  - Freehand 3D/2D PBR brushes (Albedo, Roughness, Metallic, Tank Camo Mask) with **`X = 0` Mirror Symmetry** for wings and turrets.
  - Built-in procedural camouflage generators (*Splinter*, *3-Tone Woodland*, *Ambush Hinterhalt*, *Winter Whitewash*, *Digital Tactical*).
  - **Factory Panel-Line & Rivet Preservation:** Keep stock Dagor `_n` rivets and seams intact while repainting color, gloss, and metallic finishes.
- **Cross-Machine Mac + Windows Workflow (`.wtveh` Portable Vehicle Packs):**
  - Extract any vehicle's assembled 3D mesh, skeleton, and stock `_c`/`_n` textures from a Windows War Thunder install into a single portable `.wtveh` pack via CLI, then design skins in full 3D on macOS (or any machine without War Thunder installed).
  - Open any WT Live skin folder immediately in 2D UV + 3D preview mode even without a `.wtveh` pack.
- **War Thunder–Ready Exports:**
  - **Quick Export (`TGA32`)** for sub-second in-hangar `Alt+F9` hot-reload iteration.
  - **Publish Export (`DXT5` / `BC3` DDS + Mipmaps)** plus validated multi-variant `.blk` files.

---

## Screenshots

| Tank Camo Passthrough Mask (`_c` Alpha — Hotkey `3`) | Dagor `_n` Panel-Line & Rivet Normal Inspector (Hotkey `6`) |
| :---: | :---: |
| ![Tank Camo Mask Inspection](docs/screenshots/tank-camo-mask.png) | ![Dagor PBR Normal Inspector](docs/screenshots/channel-normals-pbr.png) |

---

## Dagor Engine PBR Channel Mapping

WT-SkinCraft automatically transcodes between standard PBR channels and War Thunder's Dagor Engine packed textures:

| Texture | Channel | War Thunder (Dagor Engine) Semantics | Editor Channel |
| :--- | :---: | :--- | :--- |
| **`_c`** (Tank) | `R, G, B` | Custom painted diffuse/albedo (sRGB) | `BaseColor` |
| **`_c`** (Tank) | `A` | **Camo Passthrough Mask**: `0` (Black) = blocks tileable camo so custom paint shows; `255` (White) = lets in-game camo bleed through | `CamoPassthrough` |
| **`_n`** | `R` | **Smoothness** (`0` = matte/rough, `255` = glossy) | `Roughness = 255 - R` |
| **`_n`** | `G` | **DirectX Tangent Normal Y** (flipped to OpenGL `+Y` internally) | `Normal.y` |
| **`_n`** | `B` | **Metallic** (`0` = painted dielectric, `255` = bare metal) | `Metallic` |
| **`_n`** | `A` | **Tangent Normal X** (`Z` reconstructed via $\sqrt{\max(0, 1 - x^2 - y^2)}$) | `Normal.x` |

---

## Architecture

```mermaid
flowchart TD
    subgraph Inputs["Inputs"]
        WT["Local War Thunder Install\n(vromfs.bin, .grp, .dxp)"]
        WTVeh["Portable .wtveh Pack\n(Mesh + Stock _c/_n + Slots)"]
        Live["WT Live Skin Folder\n(Multi-.blk + DXT5 .dds/.tga)"]
    end

    subgraph Workspace["WT-SkinCraft Workspace"]
        Blk["wt-blk\n(.blk AST, multi-variant, validator)"]
        Dds["wt-dds\n(DXT5/BC3/BC7 + mipmaps + TGA)"]
        Pbr["wt-dagor-pbr\n(Dagor _c/_n <-> PBR + RNM)"]
        Bridge["wt-model-bridge\n(wt-unpack + .wtveh + TC Mesh)"]
        Proj["wt-project\n(Layers, Decals, 3D Paint, .wtskin)"]
        Vp["wt-viewport\n(wgpu 30 Dagor PBR + Camo Shader)"]
        Gui["wt-skincraft\n(eframe + egui + craft-libs)"]
        Cli["wt-skincraft-cli\n(inspect, unpack, pack-vehicle)"]
    end

    WT --> Bridge
    Bridge <--> WTVeh
    Live --> Blk
    Live --> Dds
    Blk --> Proj
    Dds --> Pbr
    Pbr --> Proj
    Bridge --> Proj
    Proj --> Vp
    Vp --> Gui
    Proj --> Gui
    Blk --> Cli
    Dds --> Cli
    Pbr --> Cli
    Bridge --> Cli
```

---

## Quickstart

### Prerequisites
- **Rust** (Edition 2024 — tested with `rustc 1.99+`)
- **macOS** (Apple Silicon or Intel, Metal backend) or **Windows** (x86_64, DX12/Vulkan backend)

### 1. Run the Desktop Studio
```bash
git clone https://github.com/deunderscorepaul/WT-CustomSkinEditor.git
cd WT-CustomSkinEditor
cargo run --release -p wt-skincraft
```

### 2. Extract 3D Vehicle Models on Windows (Portable `.wtveh` Packs)
On a machine with War Thunder installed, extract any aircraft or tank into a self-contained `.wtveh` file you can copy to macOS or another PC:

```powershell
# Search available vehicles in your War Thunder install
cargo run --release -p wt-skincraft-cli -- list-vehicles --filter jas39

# Pack an aircraft and a tank into portable .wtveh archives
cargo run --release -p wt-skincraft-cli -- pack-vehicle saab_jas39c -o saab_jas39c.wtveh
cargo run --release -p wt-skincraft-cli -- pack-vehicle germ_leopard_2a6 -o germ_leopard_2a6.wtveh
```
*(Pass `--wt-dir "C:\path\to\War Thunder"` if War Thunder is installed outside the default Steam/Gaijin paths.)*

Then open WT-SkinCraft and choose **File → Attach 3D Vehicle Pack (.wtveh)...** to paint directly on the assembled multi-part 3D vehicle!

### 3. CLI Utilities (`wt-skincraft-cli`)
```bash
# Inspect and validate a WT Live skin folder (.blk variants, DDS formats, channel stats)
cargo run -p wt-skincraft-cli -- inspect /path/to/UserSkins/MySkin --stats

# Unpack Dagor _c / _n DDS textures into standard PBR PNGs
cargo run -p wt-skincraft-cli -- unpack /path/to/UserSkins/MySkin -o ./unpacked_pbr

# Re-pack edited PBR PNGs into War Thunder DXT5 (BC3) DDS with mipmaps
cargo run -p wt-skincraft-cli -- pack-normal \
  --roughness rough.png --metallic metal.png --normal-gl normal.png -o custom_n.dds

# Inspect a portable .wtveh pack and test auto-binding against a skin folder
cargo run -p wt-skincraft-cli -- inspect-vehicle saab_jas39c.wtveh --bind-skin /path/to/skin
```

---

## Keyboard Shortcuts

| Key / Input | Action |
| :--- | :--- |
| `1` – `7` | Solo Channel Inspector (`1` Final PBR, `2` Albedo, `3` Tank Camo Mask, `4` Roughness, `5` Metallic, `6` Normals, `7` UV Grid) |
| `V` / `B` | Switch between **Orbit** and **3D/2D PBR Brush** tools |
| `F` | Frame camera to active vehicle mesh |
| `Left Drag` | Orbit camera (in Orbit tool) or paint 3D/2D brush stroke (in Brush tool) |
| `Right Drag` | Orbit camera anytime (even while Brush or Decal tool is active) |
| `Middle Drag` / `Scroll` | Pan / Zoom 3D viewport |

---

## Roadmap

- [x] **Phase 0–1:** Lossless `.blk` AST & multi-variant validator, DXT5/BC3/TGA codec, verified Dagor PBR transcoder, `wt-unpack` bridge & portable `.wtveh` CLI packer.
- [x] **Phase 2:** Native `wgpu` 30 Dagor PBR + Live Tank Camo Compositor viewport, `eframe`/`craft-libs` studio UI, 3D/2D split view, PBR brushes with `X=0` symmetry, decals, procedural camo, `.wtskin` project files, and `UserSkins` export.
- [ ] **Phase 3:** Full Undo/Redo history stack (`Cmd/Ctrl+Z`), true 3D frustum decal projection across multi-part UV seams (hull → turret), and `texturecraft-paint` stroke projection integration.
- [ ] **Phase 4:** `texturecraft-bake` AO & Curvature mesh bakers for automatic edge-wear bare-metal chipping, panel-line grime, and lower-hull mud/dust masks.
- [ ] **Phase 5:** Damage state (`_c_dmg` / `_n_dmg`) auto-generation, one-click `UserSkins` hot-reload sync, and WT Live `.zip` publish bundles.

---

## Credits & Upstream Projects

WT-SkinCraft stands on the shoulders of awesome open-source Rust projects:
- **[`storytold/texturecraft`](https://github.com/storytold/texturecraft)** & **[`storytold/craft-libs`](https://github.com/storytold/craft-libs)** (MIT / Apache-2.0) — Craft App Suite geometry (`texturecraft-geom`) and UI libraries (`craft`).
- **[`patodois/wt-unpack`](https://github.com/patodois/wt-unpack)** (MIT / Apache-2.0) — Clean-room Rust reader for Dagor Engine `vromfs`, `.grp`, `.dxp`, and vehicle assembly.

*War Thunder and the Dagor Engine are trademarks of Gaijin Entertainment. This is an independent, unofficial open-source community tool and is not affiliated with or endorsed by Gaijin Entertainment.*

---

## License

Dual-licensed under your choice of either:
- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

See [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
