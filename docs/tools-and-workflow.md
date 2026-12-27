# Tools & Authoring Workflow

WT-SkinCraft combines a synchronized `wgpu` 3D PBR viewport with a 2D UV canvas, a non-destructive layer stack, procedural generators, and a built-in vector text engine.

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
| **Shape** | `S` | Filled or outlined rectangles and ellipses on the 2D UV canvas. |
| **Decal** | `D` | Load PNG/WEBP/TGA/JPG images and stamp in 2D UV space or project in true **3D frustum space** across UV seams. |
| **Text** | `T` | Built-in **Vector Text Tool** (`skrifa` + `tiny-skia`) for razor-sharp outlined markings and stencils in 2D or 3D. |

---

## Built-In Vector Text Tool (`T`)

Instead of baking blurry bitmap text into decals, WT-SkinCraft rasterizes crisp TrueType/OpenType glyph outlines directly via `skrifa` + `tiny-skia`:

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
| `[` / `]` | Decrease / Increase brush size |
| `Space` (hold) | Temporary Orbit (3D) / Pan (2D) |
| `F` | Frame camera to active mesh & reset 2D UV view |
| `Cmd/Ctrl + Z` / `Shift + Z` | Undo / Redo |
| `Cmd/Ctrl + E` | Quick Re-Export `TGA32` + `.blk` to last `UserSkins` folder (`Alt+F9` reload) |
| `Right Drag` | Orbit camera anytime in 3D, or paint Secondary color in 2D |
| `Middle Drag` / `Scroll` | Pan / Zoom viewport |
