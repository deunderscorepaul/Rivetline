# Tools & Authoring Workflow

Rivetline combines a synchronized `wgpu` 3D PBR viewport with a 2D UV canvas, a non-destructive layer stack, procedural generators, and a built-in vector text engine.

---

## Studio Tool Palette (3×3 Grid)

| Tool | Hotkey | Description |
| :--- | :---: | :--- |
| **Orbit** | `V` / `H` | Navigate the 3D viewport (left-drag orbit, middle-drag pan, scroll zoom). Right-drag orbits anytime, even while another tool is active. |
| **Brush** | `B` | Freehand PBR brush painting Albedo, Roughness, Metallic, and Tank Camo Mask channels with optional **`X = 0` Mirror Symmetry**. |
| **Erase** | `E` | Soft/hard eraser on the active paint layer. |
| **Fill** | `G` | Paint Bucket flood fill with configurable tolerance (`0–100%`). |
| **Pick** | `K` | Color picker / eyedropper from the 3D mesh or 2D UV sheet. |
| **Line** | `O` | Straight lines and racing stripes (click-to-click on 3D or drag rubber-band on 2D UV). |
| **Shape** | `S` | Vector shapes (Rectangle, Rounded Rect, Ellipse, Arrow, etc.) with `Solid`, `Image`, `Camo`, or `None` fill modes and live inspector editing. |
| **Decal** | `D` | Load PNG/WEBP/TGA/JPG images and stamp in 2D UV space or project in true **3D frustum space** across UV seams. |
| **Text** | `T` | Built-in **Vector Text Tool** (`skrifa` + `tiny-skia`) for razor-sharp outlined markings and stencils in 2D or 3D. |

---

## `2D Pixel` Editor View (Pixel-by-Pixel Painting & Mirroring)

Switch between **`3D`**, **`Split`**, and **`2D Pixel`** from the top bar right-hand view switcher:

![Rivetline 2D Pixel Editor View](screenshots/pixel-editor-2d.png)

- **Crisp 1:1 native-texel rendering:** `ensure_2d_pixel_crop_texture` uploads the visible texel sub-rect with **`NEAREST`** filtering (zero blur) and supports zooming up to **64×** around the pointer with scroll wheel (Middle-drag or `Space`+drag pans).
- **Automatic pixel grid:** Draws a crisp 1px overlay grid whenever zoomed in to ≥ 6 points per texel (toggle with **`Grid`**).
- **Exact Bresenham pixel tools:** With **`Pixel Snap`** enabled, **`Brush`** (`B`), **`Erase`** (`E`), and **`Line`** (`O`) stamp hard-edged integer pixels (`1–512 px`) with zero anti-aliasing bleed. Use the left-panel **`Size (px)`** slider, toolbar **`Px:`** input / quick pills (`1`, `4`, `16`, `64`, `128`), or **`[` / `]`** hotkeys to resize.
- **Live mirroring (`Mirror:` selector):**
  - **`Off`** — draw only on the active pixel.
  - **`3D Vehicle`** — maps your 2D pixel through the active slot's baked world-space position/normal cache to the **opposite side of the 3D vehicle**, even when left/right wings or hull sides live on completely separate UV islands (supports cross-slot undo!).
  - **`UV H`** / **`UV V`** — classic horizontal/vertical canvas mirror with a dashed cyan symmetry guide line.
- **Live cursor feedback:** Shows a crisp white pixel-aligned brush box plus a **cyan mirrored cursor box** when mirroring lands on the same slot, alongside live `(x, y) · W×H · Zoom%` coordinates and a **`Fit`** reset button.

---

## Aircraft Battle-Damage Skin Textures (`_c_dmg` / `_n_dmg`)

In War Thunder, aircraft custom skins use `*_c_dmg` and `*_n_dmg` textures when a wing or fuselage panel takes battle damage. Open the **`Aircraft Damage (_c_dmg / _n_dmg)`** card in the right sidebar (or click the **`Damaged`** pill in the top bar):

- **Factory `_dmg` mask transfer:** When a skin folder includes factory `*_c_dmg` / `*_n_dmg` files, Rivetline diffs them against the factory base and transfers bullet-hole cutouts, scorch darkening, bare-metal tears, and dent normals straight onto your custom painted skin.
- **Procedural damage synthesis:** When no factory `_dmg` exists, Rivetline deterministically generates multi-caliber bullet holes and shrapnel clusters with jagged transparent cutouts (`alpha = 0`), torn bare-aluminum rims, radial bent-metal tangent normals, and carbon-scorch halos.
- **Controls:** `Auto-Generate _c_dmg / _n_dmg on Export`, **`Intact` / `Damaged`** toggle (punches transparent cutouts in 3D and shows a dark checkerboard in 2D), `Intensity`, `Scorch`, `Hole Density`, and `Seed` + **`Randomize`**.
- **Automatic `.blk` wiring:** On export, Rivetline writes both `*_c_dmg.<ext>` and `*_n_dmg.<ext>` and appends any missing `replace_tex` entries to every variant `.blk`.

---

## External Editor Live File-Watch Round-Trip

Bridge Rivetline with Photoshop, GIMP, Krita, or Paint.NET from the **`External Editor (Live Watch)`** card below **Layer Stack** (or **`File → Watch External Texture (Live)...`**):

- **`Edit Slot in Editor`** — exports the active slot to a temporary PNG, opens it in your OS default editor, and auto-reloads every save onto a named `"External Edit (Live)"` Paint layer.
- **`Edit Active Decal`** — exports the selected `Decal` / `ProjectedDecal3D` image and swaps it live in place on every save (preserving height and matching the new aspect ratio).
- **`Watch File...`** — live-watches any existing `PNG`, `TGA`, or `DDS` on disk.
- Uses cross-platform polling with debounce so atomic temp-file-rename saves never drop watches; every reload pushes an undo snapshot and updates both 3D/2D viewports (plus aircraft `_dmg` previews when active).

---

## Built-In Vector Text Tool (`T`)

Instead of baking blurry bitmap text into decals, Rivetline rasterizes crisp TrueType/OpenType glyph outlines directly via `skrifa` + `tiny-skia`:

- **Font presets:** `impact`, `bahnschrift` (variable weight automatically set to bold `wght=700`), `arial_bold`, `agency_bold`, `segoe_bold`, `consolas_bold` — or pass a path to any `.ttf`/`.otf` file via MCP.
- **Outer outlines painted behind fills:** Rounded joins/caps keep letterforms full-weight while adding sharp high-contrast borders.
- **Controls:** Font size (`32–420 px` in GUI, up to `640 px` via MCP), outline width, outline color, letter spacing, italic slant, and alignment (`left`, `center`, `right`, multi-line supported).
- **Color & PBR:** Uses the active **Primary** color for fill; stamps straight onto the 2D UV sheet or projects cleanly in 3D via `ProjectedDecal3D`.
- **Clean alpha:** Output is un-premultiplied back to straight RGBA so white and metallic lettering never picks up dark fringes.

---

## Native-4K 3D Frustum Decal Projection

When **3D Frustum Projection (Seam-Free)** is enabled on **Decal** (`D`) or **Text** (`T`), decals project in world space using the mesh's baked position/normal cache:

- **2-pass UV-gutter dilation** prevents stair-stepped dropouts along UV island boundaries.
- **Seam-aware bilinear `sample_world`** with 3-corner affine parallelogram completion smoothly interpolates `1024×1024` baked maps to native `4096×4096` precision.
- **Premultiplied-alpha filtering + 2×2 sub-texel supersampling** keeps edges, thin stripes, and typography crisp at close range.
- **Smooth depth & angle feathering** culls projection cleanly on opposing wings, undersides, and sharp corners.
- **Bounding-sphere early-out** (`sample_world_fast`) skips ~95% of texels outside a decal's 3D bounds for fast recompositing.
- **Cross-part linking (`Span All Parts`):** Creates linked decal layers across bound parts (e.g., tank hull + turret + gun) so resizing, rotating, or toggling updates every part in lockstep.
- **`X = 0` Mirror Symmetry:** Projects symmetrically across both sides of a fuselage or turret.

---

## Procedural Camo & Smart Weathering

### Procedural Camouflage
Add non-destructive procedural layers from the left sidebar or MCP:
- *Splinter Geometric*, *3-Tone Woodland*, *Ambush Hinterhalt*, *Winter Whitewash*, *Digital Tactical*
- Toggle **Tri-Planar 3D** projection to eliminate UV seams on complex curved hulls and turrets.

### Smart Weathering (Mesh Map Driven)
Click **Bake Mesh Maps** (auto-bakes at `1024×1024` if missing) to generate Ambient Occlusion, Curvature, World Height, and Up-Normal maps powering:
- **Bare-Metal Edge Chipping** (convex curvature)
- **Crevice Grime (AO)** (panel seams & recesses)
- **Lower-Hull Mud & Dust** (world height)
- **Top Dust / Frost** (upward-facing normals)

---

## Layer Stack & PBR Channel Controls

- **Non-destructive compositing:** Toggle visibility, adjust opacity, reorder, duplicate, merge, or delete layers anytime.
- **Blend modes:** `Normal`, `Multiply`, `Screen`, `Overlay`, `Darken`, `Lighten`.
- **Preserve Factory Rivets (`_n`):** Keeps stock Dagor normal-map panel lines and rivets intact underneath your paint and decals using Reoriented Normal Mapping (RNM).
- **Live Tank Camo Compositor:** Preview War Thunder's tank `_c` alpha passthrough mask directly in the 3D viewport with interactive **Scale**, **Rotation**, and **Wear** sliders.
- **Block Tank Camo Under Decal:** Automatically writes `0` into `_c` alpha wherever decal/text alpha is opaque so in-game camouflage never bleeds over markings.

---

## Channel Inspector & Keyboard Shortcuts

| Key / Input | Action |
| :--- | :--- |
| `1` – `7` | Solo Channel Inspector (`1` Final PBR, `2` Albedo, `3` Tank Camo Mask, `4` Roughness, `5` Metallic, `6` Normals, `7` UV Grid) |
| `V` / `H` | Orbit / Hand Pan tool |
| `B` / `E` | Brush / Eraser tool |
| `G` / `K` | Paint Bucket Flood Fill / Color Picker |
| `O` / `S` | Line / Shape tool |
| `D` / `T` | Decal Stamp / Vector Text tool |
| `X` | Swap Primary & Secondary colors |
| `[` / `]` | Decrease / Increase brush size (`px` in `2D Pixel` mode, `radius_uv` otherwise) |
| `Space` (hold) | Temporary Orbit (3D) / Pan (2D) |
| `F` | Frame camera to active mesh & reset 2D UV view |
| `Cmd/Ctrl + Z` / `Shift + Z` | Undo / Redo |
| `Cmd/Ctrl + E` | Quick Re-Export `TGA32` + `.blk` to last `UserSkins` folder (`Alt+F9` reload) |
| `Right Drag` | Orbit camera anytime in 3D, or paint Secondary color in 2D |
| `Middle Drag` / `Scroll` | Pan / Zoom viewport |
