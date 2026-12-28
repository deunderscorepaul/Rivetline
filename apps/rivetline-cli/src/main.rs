//! Command-line companion for Rivetline.
//!
//! Works on both macOS and Windows:
//! - `inspect <skin_dir>` — analyze `.blk` variants, `.dds`/`.tga` headers, channel stats, and validation issues.
//! - `unpack <skin_dir> -o <out_dir>` — split Dagor `_c`/`_n` textures into editable PBR PNG maps.
//! - `pack-normal` / `pack-tank-color` — re-encode edited PBR maps into War Thunder DXT5 DDS or TGA.
//! - `list-vehicles` — discover extractable tank & aircraft models inside a local War Thunder install.
//! - `pack-vehicle` — extract a vehicle from a local War Thunder install (e.g. Windows) into a portable `.wtveh` pack.
//! - `inspect-vehicle <file.wtveh>` — inspect a `.wtveh` pack and optionally test-bind it against a skin folder.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use wt_blk::{IssueSeverity, SkinFolder, SkinVehicleKind, TextureRole};
use wt_dagor_pbr::{pack_dagor_normal, pack_tank_color, unpack_dagor_normal, unpack_tank_color};
use wt_dds::{ExportFormat, ExportOptions, inspect_texture, read_texture, write_texture};
use wt_model_bridge::{
    VehiclePack, detect_war_thunder_dirs, discover_vehicles, load_external_mesh,
    pack_vehicle_from_wt,
};

#[derive(Parser)]
#[command(
    name = "rivetline-cli",
    version,
    about = "War Thunder custom skin inspector, Dagor PBR transcoder, and portable .wtveh vehicle packer"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliFormat {
    DdsBc3,
    DdsBc7,
    Tga32,
}

impl From<CliFormat> for ExportFormat {
    fn from(v: CliFormat) -> Self {
        match v {
            CliFormat::DdsBc3 => ExportFormat::DdsBc3,
            CliFormat::DdsBc7 => ExportFormat::DdsBc7,
            CliFormat::Tga32 => ExportFormat::Tga32,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect and validate a War Thunder custom skin folder (.blk + .dds/.tga)
    Inspect {
        /// Path to the skin directory
        skin_dir: PathBuf,
        /// Also decode every texture to print per-channel min/median/p90/max statistics
        #[arg(long)]
        stats: bool,
    },
    /// Unpack Dagor _c and _n textures in a skin folder into standard PBR PNG maps
    Unpack {
        /// Path to the skin directory
        skin_dir: PathBuf,
        /// Output directory for unpacked PNGs
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Pack standard PBR maps (roughness, metallic, OpenGL normal) into a Dagor _n DDS/TGA
    PackNormal {
        #[arg(long)]
        roughness: PathBuf,
        #[arg(long)]
        metallic: PathBuf,
        #[arg(long)]
        normal_gl: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long, value_enum, default_value_t = CliFormat::DdsBc3)]
        format: CliFormat,
        #[arg(long)]
        no_mipmaps: bool,
    },
    /// Pack albedo RGB + tank camo-passthrough mask into a Dagor tank _c DDS/TGA
    PackTankColor {
        #[arg(long)]
        albedo: PathBuf,
        #[arg(long)]
        camo_mask: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long, value_enum, default_value_t = CliFormat::DdsBc3)]
        format: CliFormat,
        #[arg(long)]
        no_mipmaps: bool,
    },
    /// Discover extractable vehicle models inside a local War Thunder installation
    ListVehicles {
        /// Path to War Thunder root directory (auto-detected if omitted)
        #[arg(long)]
        wt_dir: Option<PathBuf>,
        /// Optional case-insensitive substring filter (e.g. `jas39`, `leopard_2a6`)
        #[arg(long)]
        filter: Option<String>,
    },
    /// Extract a vehicle from a local War Thunder install into a portable .wtveh pack
    PackVehicle {
        /// Path to War Thunder root directory (auto-detected if omitted)
        #[arg(long)]
        wt_dir: Option<PathBuf>,
        /// Exact or unique substring vehicle model name (e.g. `saab_jas39c`, `germ_leopard_2a6`)
        vehicle: String,
        /// Output `.wtveh` file path (defaults to `<model_name>.wtveh`)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// LOD level to extract (0 = highest detail)
        #[arg(long, default_value_t = 0)]
        lod: usize,
    },
    /// Inspect a portable .wtveh pack and optionally test-bind a skin folder to its slots
    InspectVehicle {
        /// Path to `.wtveh` file
        wtveh: PathBuf,
        /// Optional skin folder to test automatic slot binding
        #[arg(long)]
        bind_skin: Option<PathBuf>,
    },
    /// Inspect an external 3D model (.glb, .gltf, or .obj) and verify TextureCraft mesh & UV validity
    InspectMesh {
        /// Path to `.glb`, `.gltf`, or `.obj` model file
        mesh: PathBuf,
    },
    /// Run the Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio for AI agents
    Mcp,
    /// Execute a headless JSON array of MCP tool calls (batch skin automation recipe)
    RunScript {
        /// Path to a JSON script file (`[{"tool": "...", "args": {...}}, ...]`)
        script: PathBuf,
    },
    /// Print all available MCP tool names and descriptions
    Tools,
    /// Check GitHub Releases for a newer Rivetline version
    CheckUpdate {
        /// Include prerelease builds (release candidates)
        #[arg(long)]
        prerelease: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Generate, sign, or verify Ed25519 release checksum signatures
    UpdateKey {
        #[command(subcommand)]
        action: UpdateKeyAction,
    },
}

#[derive(Subcommand)]
enum UpdateKeyAction {
    /// Generate a new Ed25519 signing keypair (refuses to write inside the repository)
    New {
        /// Output path for the private key file (must be outside the repo)
        #[arg(long)]
        out: PathBuf,
    },
    /// Sign `<folder>/SHA256SUMS.txt` into `<folder>/SHA256SUMS.txt.sig`
    Sign {
        /// Folder containing `SHA256SUMS.txt`
        folder: PathBuf,
        /// Optional path to private key file (defaults to `UPDATE_SIGNING_KEY` env var)
        #[arg(long)]
        key_file: Option<PathBuf>,
    },
    /// Verify `<folder>/SHA256SUMS.txt.sig` against the pinned public key(s)
    Verify {
        /// Folder containing `SHA256SUMS.txt` and `SHA256SUMS.txt.sig`
        folder: PathBuf,
    },
}

fn main() -> Result<()> {
    wt_updater::mark_command_line_tool();
    let cli = Cli::parse();
    match cli.command {
        Commands::Inspect { skin_dir, stats } => cmd_inspect(&skin_dir, stats),
        Commands::Unpack { skin_dir, out } => cmd_unpack(&skin_dir, &out),
        Commands::PackNormal {
            roughness,
            metallic,
            normal_gl,
            out,
            format,
            no_mipmaps,
        } => cmd_pack_normal(&roughness, &metallic, &normal_gl, &out, format, !no_mipmaps),
        Commands::PackTankColor {
            albedo,
            camo_mask,
            out,
            format,
            no_mipmaps,
        } => cmd_pack_tank_color(&albedo, &camo_mask, &out, format, !no_mipmaps),
        Commands::ListVehicles { wt_dir, filter } => {
            cmd_list_vehicles(wt_dir.as_deref(), filter.as_deref())
        }
        Commands::PackVehicle {
            wt_dir,
            vehicle,
            out,
            lod,
        } => cmd_pack_vehicle(wt_dir.as_deref(), &vehicle, out.as_deref(), lod),
        Commands::InspectVehicle { wtveh, bind_skin } => {
            cmd_inspect_vehicle(&wtveh, bind_skin.as_deref())
        }
        Commands::InspectMesh { mesh } => cmd_inspect_mesh(&mesh),
        Commands::Mcp => {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            wt_automation::serve_mcp_stdio(stdin.lock(), stdout.lock())
        }
        Commands::RunScript { script } => {
            let results = wt_automation::run_script_file(&script)?;
            println!("{}", serde_json::to_string_pretty(&results)?);
            Ok(())
        }
        Commands::Tools => {
            for t in wt_automation::AgentSession::tool_definitions() {
                let name = t["name"].as_str().unwrap_or("");
                let desc = t["description"].as_str().unwrap_or("");
                println!("{name:<26} {desc}");
            }
            Ok(())
        }
        Commands::CheckUpdate { prerelease, json } => cmd_check_update(prerelease, json),
        Commands::UpdateKey { action } => cmd_update_key(action),
    }
}

fn resolve_wt_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        anyhow::ensure!(
            p.is_dir(),
            "War Thunder directory does not exist: {}",
            p.display()
        );
        return Ok(p.to_path_buf());
    }
    let detected = detect_war_thunder_dirs();
    if let Some(first) = detected.into_iter().next() {
        return Ok(first);
    }
    bail!(
        "No local War Thunder installation auto-detected. Pass `--wt-dir <path>` on a machine with War Thunder installed."
    )
}

fn cmd_inspect(skin_dir: &Path, show_stats: bool) -> Result<()> {
    let folder = SkinFolder::open(skin_dir)?;
    println!("Skin folder : {}", folder.root.display());
    println!("Vehicle kind: {:?}", folder.vehicle_kind);
    println!("Variants ({}):", folder.variants.len());
    for v in &folder.variants {
        println!(
            "  - {} ({} mappings, name={:?})",
            v.variant_id,
            v.mappings.len(),
            v.skin_name
        );
        for m in &v.mappings {
            let param = m
                .param
                .as_deref()
                .map(|p| format!(" [param={p}]"))
                .unwrap_or_default();
            println!(
                "      {:?} {:<30} -> {:<30} ({:?} / {:?}){param}",
                m.kind, m.from, m.to, m.role, m.part
            );
        }
    }

    println!("\nTextures ({}):", folder.texture_files.len());
    for (name, path) in &folder.texture_files {
        match inspect_texture(path) {
            Ok(info) => {
                println!(
                    "  - {:<32} {}x{}  mips={:<2} fmt={:<12} pot={} size={:.2} MiB",
                    name,
                    info.width,
                    info.height,
                    info.mipmap_count,
                    info.format,
                    info.is_power_of_two,
                    info.file_size_bytes as f64 / (1024.0 * 1024.0)
                );
                if show_stats {
                    let tex = read_texture(path)?;
                    let st = tex.channel_stats();
                    for (ch, label) in ["R", "G", "B", "A"].into_iter().enumerate() {
                        let s = st[ch];
                        println!(
                            "      {label}: min={:<3} p10={:<3} med={:<3} p90={:<3} max={:<3} mean={:.1}",
                            s.min, s.p10, s.median, s.p90, s.max, s.mean
                        );
                    }
                }
            }
            Err(e) => println!("  - {name}: ERROR inspecting: {e}"),
        }
    }

    let issues = folder.validate();
    if issues.is_empty() {
        println!("\nValidation: OK (0 errors, 0 warnings)");
    } else {
        println!("\nValidation ({} issue(s)):", issues.len());
        for issue in &issues {
            let sev = match issue.severity {
                IssueSeverity::Error => "ERROR",
                IssueSeverity::Warning => "WARN ",
            };
            let var = issue.variant.as_deref().unwrap_or("*");
            println!("  [{sev}] ({var}) {}", issue.message);
        }
    }
    Ok(())
}

fn cmd_unpack(skin_dir: &Path, out_dir: &Path) -> Result<()> {
    let folder = SkinFolder::open(skin_dir)?;
    fs::create_dir_all(out_dir)?;

    let png_opts = ExportOptions {
        format: ExportFormat::Png32,
        generate_mipmaps: false,
        high_quality: false,
    };

    // Deduplicate target files across multi-variant .blk files
    let mut processed = std::collections::BTreeSet::new();
    for v in &folder.variants {
        for m in &v.mappings {
            if !processed.insert(m.to.clone()) {
                continue;
            }
            let src_path = folder.root.join(&m.to);
            if !src_path.exists() {
                continue;
            }
            let stem = Path::new(&m.to)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("tex");
            let tex = read_texture(&src_path)?;

            match m.role {
                TextureRole::PackedNormal | TextureRole::DamageNormal => {
                    let unpacked = unpack_dagor_normal(&tex);
                    write_texture(
                        &unpacked.roughness_rgba(),
                        &out_dir.join(format!("{stem}_roughness.png")),
                        png_opts,
                    )?;
                    write_texture(
                        &unpacked.metallic_rgba(),
                        &out_dir.join(format!("{stem}_metallic.png")),
                        png_opts,
                    )?;
                    write_texture(
                        &unpacked.normal_gl_rgba(),
                        &out_dir.join(format!("{stem}_normal_gl.png")),
                        png_opts,
                    )?;
                    println!(
                        "Unpacked Dagor _n `{}` -> {stem}_{{roughness,metallic,normal_gl}}.png",
                        m.to
                    );
                }
                TextureRole::AlbedoColor | TextureRole::DamageAlbedo
                    if folder.vehicle_kind == SkinVehicleKind::Tank =>
                {
                    let unpacked = unpack_tank_color(&tex);
                    write_texture(
                        &unpacked.albedo_rgba(),
                        &out_dir.join(format!("{stem}_albedo.png")),
                        png_opts,
                    )?;
                    write_texture(
                        &unpacked.camo_mask_rgba(),
                        &out_dir.join(format!("{stem}_camo_mask.png")),
                        png_opts,
                    )?;
                    println!(
                        "Unpacked Tank _c `{}` -> {stem}_{{albedo,camo_mask}}.png",
                        m.to
                    );
                }
                _ => {
                    write_texture(&tex, &out_dir.join(format!("{stem}.png")), png_opts)?;
                    println!("Exported `{}` -> {stem}.png ({:?})", m.to, m.role);
                }
            }
        }
    }
    Ok(())
}

fn cmd_pack_normal(
    roughness_path: &Path,
    metallic_path: &Path,
    normal_gl_path: &Path,
    out: &Path,
    format: CliFormat,
    generate_mipmaps: bool,
) -> Result<()> {
    let r_tex = read_texture(roughness_path)?;
    let m_tex = read_texture(metallic_path)?;
    let n_tex = read_texture(normal_gl_path)?;
    anyhow::ensure!(
        r_tex.width == m_tex.width
            && r_tex.height == m_tex.height
            && r_tex.width == n_tex.width
            && r_tex.height == n_tex.height,
        "Input maps must have identical dimensions"
    );

    let roughness: Vec<u8> = r_tex.data.chunks_exact(4).map(|p| p[0]).collect();
    let metallic: Vec<u8> = m_tex.data.chunks_exact(4).map(|p| p[0]).collect();
    let mut normal_rgb = Vec::with_capacity((n_tex.width as usize) * (n_tex.height as usize) * 3);
    for p in n_tex.data.chunks_exact(4) {
        normal_rgb.extend_from_slice(&[p[0], p[1], p[2]]);
    }

    let packed = pack_dagor_normal(
        r_tex.width,
        r_tex.height,
        &roughness,
        &metallic,
        &normal_rgb,
    )?;
    write_texture(
        &packed,
        out,
        ExportOptions {
            format: format.into(),
            generate_mipmaps,
            high_quality: false,
        },
    )?;
    println!(
        "Packed Dagor _n ({}x{}) -> {}",
        packed.width,
        packed.height,
        out.display()
    );
    Ok(())
}

fn cmd_pack_tank_color(
    albedo_path: &Path,
    camo_mask_path: &Path,
    out: &Path,
    format: CliFormat,
    generate_mipmaps: bool,
) -> Result<()> {
    let a_tex = read_texture(albedo_path)?;
    let m_tex = read_texture(camo_mask_path)?;
    anyhow::ensure!(
        a_tex.width == m_tex.width && a_tex.height == m_tex.height,
        "Albedo and camo mask must have identical dimensions"
    );

    let mut albedo_rgb = Vec::with_capacity((a_tex.width as usize) * (a_tex.height as usize) * 3);
    for p in a_tex.data.chunks_exact(4) {
        albedo_rgb.extend_from_slice(&[p[0], p[1], p[2]]);
    }
    let mask: Vec<u8> = m_tex.data.chunks_exact(4).map(|p| p[0]).collect();

    let packed = pack_tank_color(a_tex.width, a_tex.height, &albedo_rgb, &mask)?;
    write_texture(
        &packed,
        out,
        ExportOptions {
            format: format.into(),
            generate_mipmaps,
            high_quality: false,
        },
    )?;
    println!(
        "Packed Tank _c ({}x{}) -> {}",
        packed.width,
        packed.height,
        out.display()
    );
    Ok(())
}

fn cmd_list_vehicles(wt_dir: Option<&Path>, filter: Option<&str>) -> Result<()> {
    let game_dir = resolve_wt_dir(wt_dir)?;
    println!("Scanning War Thunder install: {}", game_dir.display());
    let vehicles = discover_vehicles(&game_dir, filter)?;
    println!("Found {} vehicle model(s):", vehicles.len());
    for v in &vehicles {
        println!(
            "  {:<36} [{:?}]  ({})",
            v.model_name,
            v.vehicle_kind,
            v.grp_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
        );
    }
    Ok(())
}

fn cmd_pack_vehicle(
    wt_dir: Option<&Path>,
    query: &str,
    out: Option<&Path>,
    lod: usize,
) -> Result<()> {
    let game_dir = resolve_wt_dir(wt_dir)?;
    let matches = discover_vehicles(&game_dir, Some(query))?;
    if matches.is_empty() {
        bail!(
            "No vehicle matching `{query}` found in {}. Try `list-vehicles --filter <partial>`.",
            game_dir.display()
        );
    }
    let chosen = matches
        .iter()
        .find(|v| v.model_name.eq_ignore_ascii_case(query))
        .unwrap_or_else(|| {
            if matches.len() > 1 {
                eprintln!(
                    "Multiple matches for `{query}` ({} found); picking `{}` (pass exact name to disambiguate):",
                    matches.len(),
                    matches[0].model_name
                );
                for m in matches.iter().take(10) {
                    eprintln!("  - {}", m.model_name);
                }
            }
            &matches[0]
        });

    let out_path = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(format!("{}.wtveh", chosen.model_name)));

    println!(
        "Extracting `{}` (LOD {lod}) from {}...",
        chosen.model_name,
        chosen.grp_path.display()
    );
    let manifest = pack_vehicle_from_wt(
        &game_dir,
        &chosen.grp_path,
        &chosen.model_name,
        lod,
        &out_path,
    )
    .with_context(|| format!("packing `{}`", chosen.model_name))?;

    println!(
        "Wrote {} ({:?}, {} verts, {} tris, {} materials, {} submeshes)",
        out_path.display(),
        manifest.vehicle_kind,
        manifest.vertex_count,
        manifest.index_count / 3,
        manifest.materials.len(),
        manifest.submeshes.len()
    );
    Ok(())
}

fn cmd_inspect_vehicle(wtveh: &Path, bind_skin: Option<&Path>) -> Result<()> {
    let pack = VehiclePack::load(wtveh)?;
    let m = &pack.manifest;
    println!("VehiclePack : {}", wtveh.display());
    println!("Model       : {} ({:?})", m.model_name, m.vehicle_kind);
    println!(
        "Geometry    : {} vertices, {} triangles, {} submeshes, {} skeleton nodes",
        m.vertex_count,
        m.index_count / 3,
        m.submeshes.len(),
        m.nodes.len()
    );
    println!("Textures    : {} embedded stock PNGs", pack.textures.len());
    println!("Materials ({}):", m.materials.len());
    for mat in &m.materials {
        println!(
            "  [{}] {:<28} part={:?} color_key={:?} pbr_key={:?} raw_c={} raw_n={}",
            mat.index,
            mat.name,
            mat.part,
            mat.color_key,
            mat.pbr_key,
            mat.raw_color_png.is_some(),
            mat.raw_normal_png.is_some()
        );
    }

    // Verify TextureCraft mesh bridge
    let tc_mesh = pack.to_texturecraft_mesh()?;
    println!(
        "TextureCraft: validated Mesh ({} tris, {} tangents, bounds={:?})",
        tc_mesh.triangle_count(),
        tc_mesh.tangents.len(),
        tc_mesh.bounds()
    );

    if let Some(skin_dir) = bind_skin {
        let skin = SkinFolder::open(skin_dir)?;
        let bindings = pack.bind_skin_folder(&skin);
        println!("\nAuto-bound skin slots from {}:", skin_dir.display());
        for b in bindings {
            if b.color_override.is_some() || b.normal_override.is_some() {
                println!(
                    "  [{}] {} ({:?}) -> color={:?}, normal={:?}",
                    b.material_index,
                    b.material_name,
                    b.part,
                    b.color_override.map(|x| x.to),
                    b.normal_override.map(|x| x.to),
                );
            }
        }
    }
    Ok(())
}

fn cmd_inspect_mesh(path: &Path) -> Result<()> {
    let model = load_external_mesh(path)?;
    println!("External 3D Model: {}", path.display());
    println!(
        "Name             : {} ({:?})",
        model.name, model.vehicle_kind
    );
    println!(
        "Geometry         : {} vertices, {} triangles, {} submeshes, {} tangents",
        model.mesh.vertex_count(),
        model.mesh.triangle_count(),
        model.mesh.submeshes.len(),
        model.mesh.tangents.len(),
    );
    println!("Bounds           : {:?}", model.mesh.bounds());
    println!("Materials ({}):", model.materials.len());
    for mat in &model.materials {
        println!(
            "  [{}] {:<28} inferred_part={:?}",
            mat.index, mat.name, mat.part
        );
    }
    Ok(())
}

fn cmd_check_update(prerelease: bool, json: bool) -> Result<()> {
    let opts = wt_updater::Options {
        prerelease,
        ..Default::default()
    };
    match wt_updater::check(&opts, None, None) {
        Ok(Some(update)) => {
            if json {
                let out = serde_json::json!({
                    "updateAvailable": true,
                    "current": update.current.to_text(),
                    "latest": update.version.to_text(),
                    "tag": update.tag,
                    "asset": update.asset.name,
                    "url": update.asset.url,
                    "size": update.asset.size,
                    "published": update.published,
                    "signedVerificationEnabled": wt_updater::UpdateKey::pinned().is_some(),
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "Update available: {} -> {} ({})",
                    update.current, update.version, update.asset.name
                );
                if let Some(date) = &update.published {
                    println!("Published: {date}");
                }
                println!("Download : {}", update.asset.url);
                println!(
                    "Page     : {}",
                    wt_updater::release_page_url(wt_updater::REPOSITORY, Some(&update.tag))
                );
            }
            Ok(())
        }
        Ok(None) => {
            if json {
                let out = serde_json::json!({
                    "updateAvailable": false,
                    "current": opts.current.to_text(),
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("Rivetline v{} is up to date.", opts.current);
            }
            Ok(())
        }
        Err(e) => bail!("{e}"),
    }
}

fn cmd_update_key(action: UpdateKeyAction) -> Result<()> {
    match action {
        UpdateKeyAction::New { out } => {
            let repo_root = std::env::current_dir().context("determining current directory")?;
            let public = wt_updater::keygen::generate_keypair(&repo_root, &out)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "Private key written to {} (keep safe; store contents in GitHub secret `{}`).",
                out.display(),
                wt_updater::keygen::KEY_ENV
            );
            println!(
                "Public key for crates/wt-updater/src/signature.rs:\n\npub const UPDATE_PUBLIC_KEYS: &[&str] = &[\"{public}\"];"
            );
            Ok(())
        }
        UpdateKeyAction::Sign { folder, key_file } => {
            let secret = match key_file {
                Some(file) => fs::read_to_string(&file)
                    .with_context(|| format!("reading key file {}", file.display()))?,
                None => std::env::var(wt_updater::keygen::KEY_ENV).map_err(|_| {
                    anyhow::anyhow!(
                        "set `{}` or pass --key-file <path>",
                        wt_updater::keygen::KEY_ENV
                    )
                })?,
            };
            let public = wt_updater::keygen::sign_folder(&folder, &secret)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "{}/{} written (public key {public})",
                folder.display(),
                wt_updater::SIG_FILE
            );
            Ok(())
        }
        UpdateKeyAction::Verify { folder } => {
            let report = wt_updater::keygen::verify_folder(&folder, wt_updater::UPDATE_PUBLIC_KEYS)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("{} verified ({report})", wt_updater::SIG_FILE);
            Ok(())
        }
    }
}
