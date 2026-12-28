# Dagor Engine PBR, `.blk` Variants & Vehicle Binding

Rivetline handles War Thunder's **Dagor Engine** packed texture conventions, multi-variant `.blk` skin descriptors, and automatic `.wtveh` material binding automatically.

---

## Dagor Engine PBR Channel Mapping

War Thunder packs multiple PBR channels into `_c` (color) and `_n` (normal/surface) textures:

| Texture | Channel | War Thunder (Dagor Engine) Semantics | Standard PBR Equivalent |
| :--- | :---: | :--- | :--- |
| **`_c`** (Tank) | `R, G, B` | Custom diffuse/albedo (sRGB) | `BaseColor` |
| **`_c`** (Tank) | `A` | **Camo Passthrough Mask**: `0` = block in-game camo (custom paint shows); `255` = allow tileable in-game camo to bleed through | `CamoPassthrough` |
| **`_c`** (Aircraft) | `R, G, B` | Airframe diffuse/albedo (sRGB) | `BaseColor` |
| **`_n`** | `R` | **Smoothness** (`0` = matte/rough, `255` = mirror glossy) | `Roughness = 255 - R` |
| **`_n`** | `G` | **DirectX Tangent Normal Y** (flipped vs OpenGL `+Y`) | `Normal.y = -G` |
| **`_n`** | `B` | **Metallic** (`0` = painted dielectric, `255` = bare metal) | `Metallic` |
| **`_n`** | `A` | **Tangent Normal X** (`Z` reconstructed via $\sqrt{\max(0, 1 - x^2 - y^2)}$) | `Normal.x` |

### Why Tank Camo Alpha Matters
When `alpha = 0` on a tank `_c.dds`, War Thunder displays **your custom RGB pixels** directly. When `alpha = 255`, the game blends its own tileable camouflage swatch (e.g., `ger_camo_bronzegruen`) over the surface. Decals and vector text automatically set `alpha = 0` by default (`block_tank_camo: true`) so markings stay crisp under any camo setting.

### Factory Rivet & Panel-Line Preservation
When repainting or applying decals, Rivetline preserves the stock `_n` normal map detail using **Reoriented Normal Mapping (RNM)** so factory rivets, weld seams, and panel lines remain visible underneath your finish.

### Aircraft Battle-Damage Textures (`_c_dmg` / `_n_dmg`)
Aircraft custom skins in War Thunder reference separate `*_c_dmg` and `*_n_dmg` textures shown when a wing or fuselage section is damaged in battle. Rivetline:
- Merges `*_c_dmg` / `*_n_dmg` `.blk` entries into their parent `AlbedoColor` slot using `mapping_pair_stem` instead of creating orphan slots.
- Supports **factory mask transfer** (diffing factory `_c_dmg` / `_n_dmg` against base maps to apply cutouts, scorch, bare-metal edges, and dent normals onto custom paint) and **procedural damage synthesis** when no factory `_dmg` is present.
- Auto-exports both `*_c_dmg.<ext>` and `*_n_dmg.<ext>` and appends missing `replace_tex` entries to every variant `.blk` when enabled.

---

## Multi-Variant `.blk` Files

A single War Thunder skin folder can contain multiple `.blk` files that share one set of textures across sibling vehicle variants (e.g., `saab_ja37di.blk` and `saab_ja37di_f21.blk`, or `saab_jas39a` / `saab_jas39c` / `saab_jas39c_hungary`).

Typical `.blk` structure:
```text
name:t="user"

replace_tex{
  from:t="saab_ja37di_c*"
  to:t="saab_ja37di_c.dds"
}

replace_tex{
  from:t="saab_ja37di_n*"
  to:t="saab_ja37di_n.dds"
}
```

### Texture Role & Part Classification (`wt-blk`)
- Matches `_c` and `_n` pairs by normalized stem (`mapping_pair_stem`) so distinct sub-parts (e.g., `saab_ja37_interior_c*` vs `saab_ja37di_c*`) never collide.
- Treats `_camo_` entries as `CamoSwatch` **only** when not ending in `_c`, `_n`, or `_a` (ensuring aircraft textures like `saab_ja37_camo_c*` are properly classified as painted `AlbedoColor` slots).
- Separates auxiliary parts cleanly: `glass` → `Auxiliary("glass")`, `interior`/`inside`/`gauge` → `Cockpit`, `addarmor` → `Auxiliary("addarmor")`.
- Automatically selects the largest exterior painted slot (e.g., `4096×4096` airframe instead of a `2048×2048` cockpit) as the active slot on open.

### Validator Checks (`rivetline-cli inspect`)
- Missing referenced texture files
- Power-of-two texture dimensions (`pot=true`)
- DDS compression format & mipmap count (`BC3_UNorm` / `DXT5`, `BC7_UNorm`, etc.)
- Channel statistics when run with `--stats`

---

## `.wtveh` Material Auto-Binding

When attaching a `.wtveh` 3D vehicle pack:
1. **Non-opaque FX & helper materials are hidden (`None`)** instead of being painted with solid skin textures:
   - `dynamic_null` helper geometry
   - `aces_weapon_fire` (afterburner flame cones, gunfire quads)
   - `propeller_` blur discs
   - Blended glass materials with no opaque color key
2. **Custom `.blk` variants bind strictly** to their matching material color/normal keys so weapon pods and pylons never inherit the main airframe texture.
3. **Unmodified vehicle accessories** (pylons, ECM pods, launchers, MG34s, tracks) render with deduplicated read-only **stock textures** embedded in the `.wtveh` pack and stay tucked out of the editable `Texture Slots` list.
4. **Rigid + skinned mesh pairs** (e.g., `matR0` + `matS0`) share the same editable slot automatically in stock-only `.wtveh` mode.
5. **Manual override:** You can inspect and rebind any material index from the left sidebar (**Mesh Material Binding**) or via MCP (`mesh_rebind_material`).
