use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

mod abi_guard;
mod app_catalog;
mod artifact;
mod build_cache;
mod build_plan;
mod bundle_build;
mod cache_inputs;
mod cargo_output;
mod check_only;
mod cli;
mod codex_artifact;
mod codex_native_archive_overlay;
mod codex_native_c_overlay;
mod codex_native_data_overlay;
mod codex_native_executable_overlay;
mod codex_native_socket_overlay;
mod codex_native_sync_http_overlay;
mod codex_native_terminal_overlay;
mod codex_native_webrtc_overlay;
mod codex_workload;
mod legacy_axum_overlay;
mod legacy_reqwest_overlay;
mod legacy_tonic_overlay;
mod lock_overlay_batch;
mod native_c_dependency_overlays;
mod native_file_overlays;
mod native_fold;
mod native_identity_overlay;
mod native_odin;
mod native_openssl_overlay;
mod native_sqlite_dependency_overlay;
#[cfg(test)]
mod native_staging_order_tests;
mod native_tokio_features;
mod openssl_overlay;
mod publish;
mod rama_tcp_overlay;
mod relocatable_common;
mod stack_capture;
mod staging;
mod std_backend;
mod toolchain;
mod xerj_fs_err_overlay;
mod xerj_native_dependency_overlays;

#[cfg(test)]
mod test;

use app_catalog::{
    RustcTier, example_required_features, example_specs, manifest_declared_features,
    manifest_has_dependency, package_app_spec, package_app_specs, package_bin_name,
    package_blueprint_argv_entry_v1, package_blueprint_build_env,
    package_blueprint_build_env_paths, package_blueprint_filesystem_independent,
    package_blueprint_prefer_performance_core, package_blueprint_profile,
    package_blueprint_replicatable, package_blueprint_rustc_embed_sysroot,
    package_blueprint_rustc_payload_dependencies, package_blueprint_rustc_tier,
    package_blueprint_stack_capture, package_blueprint_trueosfs_scope,
    package_blueprint_universe_ram, package_name, push_app_or_trueos_feature,
};
use artifact::{
    AssetBundleEntry, BLUEPRINT_CAP_ARGV_ENTRY_V1, BLUEPRINT_CAP_FILESYSTEM_INDEPENDENT,
    BLUEPRINT_CAP_PREFER_PERFORMANCE_CORE, BLUEPRINT_CAP_REPLICATABLE,
    BLUEPRINT_CAP_TRUEOSFS_SCOPE, BLUEPRINT_CAP_UNIVERSE_RAM, attach_trueos_asset_bundle,
    cargo_artifact_stem, collect_rlibs_for_rlink, entry_hint_hex, entry_symbol_name,
    latest_cargo_root_artifacts, tool_command, verify_selected_panic_runtime, write_blueprint,
    write_linker_response_file,
};
use build_plan::{BuildFlavor, BuildSettings, BuildTarget, resolve_build_settings};
use cargo_output::{
    print_cargo_output_notes, run_cargo_command, run_cargo_rustc_command,
    write_filtered_cargo_output,
};
use cli::{CargoProfile, PackageCatalog, parse_cli_args};
use publish::{publish_blueprint_file, publish_blueprint_files};

struct CratePatch {
    key: String,
    name: String,
    path: PathBuf,
}

impl CratePatch {
    fn new(name: impl Into<String>, path: PathBuf) -> Self {
        let name = name.into();
        Self {
            key: name.clone(),
            name,
            path,
        }
    }

    fn alias(key: impl Into<String>, name: impl Into<String>, path: PathBuf) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            path,
        }
    }
}

const CARGO_CACHE_DIR_ENV: &str = "TRUEOS_BLUEPRINT_CARGO_CACHE_DIR";
const BLUEPRINT_CATALOG_ROOT_ENV: &str = "TRUEOS_BLUEPRINT_CATALOG_ROOT";
// `rustc-min` packages an archived Rust compiler. Keep it available as an
// explicit named build, but never bootstrap it as part of ordinary `cargo bp`.
const BULK_EXCLUDED_APP_NAMES: &[&str] = &["rustc-min"];
const TARGET_SPEC_ENV: &str = "TRUEOS_BLUEPRINT_TARGET_SPEC";
const TRUEOS_LIBC_VENDOR_DIR: &str = "libc-0.2.186";
const TRUEOS_OPENSSL_SRC_VERSION: &str = "300.6.1+3.6.3";
const RUSTFLAGS_ENCODED_SEPARATOR: char = '\u{1f}';
const TRUEOS_CHECK_CFG_FLAG: &str = "--check-cfg=cfg(target_os,values(\"trueos\",\"zkvm\"))";
const BLUEPRINT_RUSTFLAGS: &[&str] = &[
    TRUEOS_CHECK_CFG_FLAG,
    "-A",
    "warnings",
    "-C",
    "panic=abort",
    "-Z",
    "threads=8",
];
const BLUEPRINT_RELEASE_PROFILE_ENV: &[(&str, &str)] = &[
    ("CARGO_PROFILE_RELEASE_OPT_LEVEL", "3"),
    ("CARGO_PROFILE_RELEASE_LTO", "thin"),
    ("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "16"),
    ("CARGO_PROFILE_RELEASE_DEBUG", "false"),
    ("CARGO_PROFILE_RELEASE_PANIC", "abort"),
    ("CARGO_PROFILE_RELEASE_STRIP", "none"),
];
const PUMPKIN_DEV_RUSTFLAGS: &[&str] = &["-Z", "threads=16"];
const REL_COALESCE_LINKER_SCRIPT: &str = r#"SECTIONS
{
  .text : { *(.text) *(.text.*) }
  .rodata : { *(.rodata) *(.rodata.*) }
  .data.rel.ro : { *(.data.rel.ro) *(.data.rel.ro.*) }
  .data : { *(.data) *(.data.*) }
  .bss : { *(.bss) *(.bss.*) *(COMMON) }
  .tdata : { *(.tdata) *(.tdata.*) }
  .tbss : { *(.tbss) *(.tbss.*) }
  .eh_frame : { *(.eh_frame) *(.eh_frame.*) }
  .gcc_except_table : { *(.gcc_except_table) *(.gcc_except_table.*) }
  .init_array : { *(.init_array) *(.init_array.*) }
  .fini_array : { *(.fini_array) *(.fini_array.*) }
}
"#;
const BLUEPRINT_VENDOR_PATCHES: &[(&str, &str)] = &[
    ("axum", "axum-0.8.9"),
    ("axum-core", "axum-core-0.5.6"),
    ("base64", "base64-0.22.1"),
    ("bytes", "bytes-1.11.1"),
    ("crc32fast", "crc32fast-1.5.0"),
    ("crossbeam-utils", "crossbeam-utils-0.8.21"),
    ("crossterm", "crossterm-0.29.0-trueos"),
    ("directories-next", "directories-next-2.0.0"),
    ("futures-core", "futures-core-0.3.32"),
    ("futures-task", "futures-task-0.3.32"),
    ("futures-util", "futures-util-0.3.32"),
    ("h2", "h2-0.4.14"),
    ("hickory-net", "hickory-net-0.26.3"),
    ("hickory-proto", "hickory-proto-0.26.3"),
    ("hickory-resolver", "hickory-resolver-0.26.3"),
    ("if-watch", "if-watch-3.2.2"),
    ("libloading", "libloading-0.8.9"),
    ("http", "http-1.4.0"),
    ("http-body", "http-body-1.0.1"),
    ("http-body-util", "http-body-util-0.1.3"),
    ("httpdate", "httpdate-1.0.3"),
    ("hyper", "hyper-1.10.0"),
    ("hyper-rustls", "hyper-rustls-0.27.9"),
    ("hyper-util", "hyper-util-0.1.20"),
    ("log", "log-0.4.32"),
    ("matchit", "matchit-0.8.4"),
    ("memchr", "memchr-2.8.2"),
    ("mime", "mime-0.3.17"),
    ("mio", "mio-1.2.0"),
    ("once_cell", "once_cell-1.21.4"),
    ("parking_lot_core", "parking_lot_core-0.9.12"),
    ("quinn", "quinn-0.11.9"),
    ("quinn-proto", "quinn-proto-0.11.14"),
    ("quinn-udp", "quinn-udp-0.5.14"),
    ("rama-dns", "rama-dns-0.3.0-alpha.4-trueos"),
    (
        "rama-tls-rustls",
        "rama-tls-rustls-0.3.0-alpha.4-rustcrypto",
    ),
    // Keep the facade, widgets and optional backends on one source identity.
    // A patch selects the source without enabling an app's unused backends.
    ("ratatui", "ratatui/ratatui"),
    ("ratatui-core", "ratatui/ratatui-core"),
    ("ratatui-crossterm", "ratatui/ratatui-crossterm"),
    ("ratatui-macros", "ratatui/ratatui-macros"),
    ("ratatui-termina", "ratatui/ratatui-termina"),
    ("ratatui-termion", "ratatui/ratatui-termion"),
    ("ratatui-termwiz", "ratatui/ratatui-termwiz"),
    ("ratatui-widgets", "ratatui/ratatui-widgets"),
    ("rayon", "rayon"),
    ("rayon-core", "rayon/rayon-core"),
    ("rustix", "rustix-1.1.4-trueos"),
    ("reqwest", "reqwest-0.13.3"),
    ("ring", "ring-0.17.14"),
    ("russh-cryptovec", "russh-cryptovec-0.62.0"),
    ("rustls-rustcrypto", "rustls-rustcrypto-0.0.2-alpha"),
    ("signal-hook-mio", "signal-hook-mio-0.2.5-trueos"),
    ("socket2", "socket2-0.6.3"),
    ("sqlx-sqlite", "sqlx-sqlite-0.9.0"),
    ("starlark", "starlark-0.14.2-trueos"),
    ("tokio", "tokio-1.54.1"),
    ("tokio-rustls", "tokio-rustls-0.26.4"),
    ("tokio-tungstenite", "tokio-tungstenite-0.29.0"),
    ("tower", "tower-0.5.3"),
    ("tower-http", "tower-http-0.6.9"),
    ("tower-layer", "tower-layer-0.3.3"),
    ("tower-service", "tower-service-0.3.3"),
    ("want", "want-0.3.1"),
];
const TRUEOS_IMAGE_CODEC_VENDOR_PATCHES: &[(&str, &str)] = &[
    ("crc32fast", "crc32fast-1.5.0"),
    ("fdeflate", "fdeflate-0.3.7"),
    ("png", "png-0.18.1"),
    ("simd-adler32", "simd-adler32-0.3.8"),
    ("zune-core", "zune-core-0.5.1"),
    ("zune-jpeg", "zune-jpeg-0.5.15"),
];

// Resident logging is selected for every materialized Blueprint, including
// packages whose own manifests provide tracing source patches.
const TRACING_VENDOR_PATCHES: &[(&str, &str)] = &[
    ("tracing", "tracing-0.1.44"),
    ("tracing-core", "tracing-core-0.1.36"),
    ("tracing-attributes", "tracing-attributes-0.1.31"),
    ("tracing-subscriber", "tracing-subscriber-0.3.23"),
    ("tracing-appender", "tracing-appender-0.2.5"),
    ("tracing-log", "tracing-log-0.2.0"),
];

enum BulkBuildTask {
    Example {
        name: String,
        required_features: Vec<String>,
    },
    Package(app_catalog::PackageAppSpec),
}

fn main() {
    if let Err(err) = run() {
        eprintln!("trueos-blueprint: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    toolchain::verify_rustc_identity()?;
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let check_only = check_only::take_flag(&mut args)?;
    let (app_dir, requested_apps, cargo_profile, package_catalog) = parse_cli_args(&args)?;
    let app_dir = fs::canonicalize(&app_dir)
        .map_err(|err| format!("failed to resolve app dir {}: {err}", app_dir.display()))?;
    let manifest_path = app_dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(format!("missing Cargo.toml in {}", app_dir.display()));
    }

    if check_only {
        let (dir, manifest) = if package_name(&manifest_path)? == "trueos-blueprint" {
            if requested_apps.len() != 1 {
                return Err("--check requires exactly one named package app".into());
            }
            let app = package_app_spec(&app_dir, &requested_apps[0], package_catalog)?
                .ok_or("--check requires a Rust package app in the selected catalog")?;
            (app.dir, app.manifest_path)
        } else {
            if !requested_apps.is_empty() {
                return Err("--check directory mode does not accept app names".into());
            }
            (app_dir.clone(), manifest_path.clone())
        };
        build_one_target_to_mode(
            &dir,
            &manifest,
            BuildTarget::Package,
            &[],
            &app_dir.join("dist"),
            cargo_profile,
            true,
        )?;
        return Ok(());
    }

    if package_name(&manifest_path)? == "trueos-blueprint" {
        if requested_apps.is_empty() {
            let examples = if package_catalog == PackageCatalog::Apps {
                example_specs(&manifest_path)?
            } else {
                Vec::new()
            };
            let package_apps = package_app_specs(&app_dir, package_catalog)?
                .into_iter()
                .filter(|app| {
                    package_catalog != PackageCatalog::Apps
                        || !BULK_EXCLUDED_APP_NAMES.contains(&app.name.as_str())
                })
                .collect::<Vec<_>>();
            if package_catalog == PackageCatalog::Apps {
                println!(
                    "trueos-blueprint: excluding compiler app(s) {} from bulk app build; build them by name",
                    BULK_EXCLUDED_APP_NAMES.join(", ")
                );
            }
            if examples.is_empty() && package_apps.is_empty() {
                if package_catalog == PackageCatalog::Apps {
                    println!("trueos-blueprint: no apps to build");
                    return Ok(());
                }
                build_one_target(
                    &app_dir,
                    &manifest_path,
                    BuildTarget::Package,
                    &[],
                    cargo_profile,
                )?;
                return Ok(());
            }

            let tasks = examples
                .into_iter()
                .map(|example| BulkBuildTask::Example {
                    name: example.name,
                    required_features: example.required_features,
                })
                .chain(package_apps.into_iter().map(BulkBuildTask::Package))
                .collect::<Vec<_>>();
            // Walk the catalog through the ordinary single-target build path.
            // Finish each app before starting the next, sharing the normal cache.
            let mut built_blueprints = Vec::with_capacity(tasks.len());
            let task_count = tasks.len();
            for (index, task) in tasks.into_iter().enumerate() {
                println!("trueos-blueprint: building item {}/{task_count}", index + 1);
                built_blueprints.push(build_bulk_task(
                    &app_dir,
                    &manifest_path,
                    task,
                    cargo_profile,
                )?);
            }

            publish_blueprint_files(&built_blueprints, package_catalog)?;
            return Ok(());
        }

        for example_name in requested_apps {
            if package_catalog == PackageCatalog::Apps && example_name == "odin-son" {
                let bp_file = native_odin::build(&app_dir)?;
                publish_blueprint_file(&bp_file, package_catalog)?;
                continue;
            }
            if package_catalog == PackageCatalog::Apps && example_name == "odinc" {
                let bp_file = native_odin::build_odinc(&app_dir)?;
                publish_blueprint_file(&bp_file, package_catalog)?;
                continue;
            }
            if package_catalog == PackageCatalog::Apps
                && let Ok(required_features) =
                    example_required_features(&manifest_path, &example_name)
            {
                let bp_file = build_one_target(
                    &app_dir,
                    &manifest_path,
                    BuildTarget::Example(example_name),
                    &required_features,
                    cargo_profile,
                )?;
                publish_blueprint_file(&bp_file, package_catalog)?;
                continue;
            }

            if let Some(package_app) = package_app_spec(&app_dir, &example_name, package_catalog)? {
                let packages = bundle_build::resolve(&app_dir, package_app, package_catalog)?;
                let mut built_blueprints = Vec::with_capacity(packages.len());
                for package_app in packages {
                    println!("trueos-blueprint: package app: {}", package_app.name);
                    built_blueprints.push(build_one_target_to(
                        &package_app.dir,
                        &package_app.manifest_path,
                        BuildTarget::Package,
                        &[],
                        &app_dir.join("dist"),
                        cargo_profile,
                    )?);
                }
                // A named bundle adds its members to the published catalog. The bulk
                // publisher clears that catalog and belongs only to full builds.
                for bp_file in built_blueprints {
                    publish_blueprint_file(&bp_file, package_catalog)?;
                }
                continue;
            }

            return Err(match package_catalog {
                PackageCatalog::Apps => format!("unknown example or package `{example_name}`"),
                PackageCatalog::Probes => format!("unknown probe `{example_name}`"),
            });
        }
        return Ok(());
    }

    if !requested_apps.is_empty() {
        return Err("named apps are only supported from the trueos-blueprint root".to_string());
    }

    let build_target = BuildTarget::Package;
    let required_features = Vec::new();
    if let Some(root) = current_blueprint_root() {
        let bp_file = build_one_target_to(
            &app_dir,
            &manifest_path,
            build_target,
            &required_features,
            &root.join("dist"),
            cargo_profile,
        )?;
        publish_blueprint_file(&bp_file, package_catalog)
    } else {
        build_one_target(
            &app_dir,
            &manifest_path,
            build_target,
            &required_features,
            cargo_profile,
        )?;
        Ok(())
    }
}

fn build_bulk_task(
    app_dir: &Path,
    manifest_path: &Path,
    task: BulkBuildTask,
    cargo_profile: CargoProfile,
) -> Result<PathBuf, String> {
    match task {
        BulkBuildTask::Example {
            name,
            required_features,
        } => build_one_target_to(
            app_dir,
            manifest_path,
            BuildTarget::Example(name),
            &required_features,
            &app_dir.join("dist"),
            cargo_profile,
        ),
        BulkBuildTask::Package(package_app) => {
            println!("trueos-blueprint: package app: {}", package_app.name);
            build_one_target_to(
                &package_app.dir,
                &package_app.manifest_path,
                BuildTarget::Package,
                &[],
                &app_dir.join("dist"),
                cargo_profile,
            )
        }
    }
}

fn build_one_target(
    app_dir: &Path,
    manifest_path: &Path,
    build_target: BuildTarget,
    required_features: &[String],
    cargo_profile: CargoProfile,
) -> Result<PathBuf, String> {
    build_one_target_to(
        app_dir,
        manifest_path,
        build_target,
        required_features,
        &app_dir.join("dist"),
        cargo_profile,
    )
}

fn build_one_target_to(
    app_dir: &Path,
    manifest_path: &Path,
    build_target: BuildTarget,
    required_features: &[String],
    output_dir: &Path,
    cargo_profile: CargoProfile,
) -> Result<PathBuf, String> {
    build_one_target_to_mode(
        app_dir,
        manifest_path,
        build_target,
        required_features,
        output_dir,
        cargo_profile,
        false,
    )
}

fn build_one_target_to_mode(
    app_dir: &Path,
    manifest_path: &Path,
    build_target: BuildTarget,
    required_features: &[String],
    output_dir: &Path,
    cargo_profile: CargoProfile,
    check_only: bool,
) -> Result<PathBuf, String> {
    let mut capability_flags = if matches!(build_target, BuildTarget::Package)
        && package_blueprint_replicatable(manifest_path)?
    {
        BLUEPRINT_CAP_REPLICATABLE
    } else {
        0
    };
    let rustc_tier = if matches!(build_target, BuildTarget::Package) {
        package_blueprint_rustc_tier(manifest_path)?
    } else {
        None
    };
    let rustc_embed_sysroot = package_blueprint_rustc_embed_sysroot(manifest_path)?;
    if rustc_tier.is_some() || package_blueprint_argv_entry_v1(manifest_path)? {
        capability_flags |= BLUEPRINT_CAP_ARGV_ENTRY_V1;
    }
    if matches!(build_target, BuildTarget::Package)
        && package_blueprint_filesystem_independent(manifest_path)?
    {
        capability_flags |= BLUEPRINT_CAP_FILESYSTEM_INDEPENDENT;
    }
    if matches!(build_target, BuildTarget::Package)
        && package_blueprint_trueosfs_scope(manifest_path)?
    {
        capability_flags |= BLUEPRINT_CAP_TRUEOSFS_SCOPE;
    }
    if matches!(build_target, BuildTarget::Package)
        && package_blueprint_prefer_performance_core(manifest_path)?
    {
        capability_flags |= BLUEPRINT_CAP_PREFER_PERFORMANCE_CORE;
    }
    if matches!(build_target, BuildTarget::Package)
        && package_blueprint_universe_ram(manifest_path)?
    {
        capability_flags |= BLUEPRINT_CAP_UNIVERSE_RAM;
    }
    let cargo_profile = if matches!(build_target, BuildTarget::Package) {
        package_blueprint_profile(manifest_path)?.unwrap_or(cargo_profile)
    } else {
        cargo_profile
    };
    let stack_capture = matches!(build_target, BuildTarget::Package)
        && package_blueprint_stack_capture(manifest_path)?;
    let build_settings = resolve_build_settings(&app_dir, &manifest_path, &build_target)?;

    let output_name = match &build_target {
        BuildTarget::Package => {
            package_bin_name(&manifest_path)?.unwrap_or(package_name(&manifest_path)?)
        }
        BuildTarget::Example(name) => name.clone(),
    };

    let out = output_dir.join(format!("{output_name}.bp"));
    let codex_workload_sdk = if matches!(build_target, BuildTarget::Package)
        && package_name(manifest_path)? == "codex-cli"
    {
        Some(
            blueprint_root(app_dir)
                .ok_or("Codex workload guard requires a Blueprint SDK checkout")?,
        )
    } else {
        None
    };
    let target_input = default_target_spec(app_dir)?;
    let packer_target_dir = app_dir.join("target").join("trueos-blueprint");
    let cache_key = serde_json::json!({
        "manifest": manifest_path,
        "output": out,
        "profile": cargo_profile.label(),
        "example": match &build_target { BuildTarget::Example(name) => Some(name), _ => None },
        "features": required_features,
        "target": target_input,
    })
    .to_string();
    fs::create_dir_all(&packer_target_dir).map_err(io_string)?;
    let build_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(packer_target_dir.join(format!(
            "{}.build.lock",
            sanitize_path_component(&output_name)
        )))
        .map_err(io_string)?;
    build_lock.lock().map_err(io_string)?;
    let work_dir = workdir(app_dir, &packer_target_dir, &output_name)?;
    if check_only {
        let receipt = work_dir.join("native-check.json");
        if receipt.exists() {
            fs::remove_file(receipt).map_err(io_string)?;
        }
    }
    let mut build_cache = if check_only {
        None
    } else {
        cache_inputs::base(app_dir, manifest_path, &target_input)
            .and_then(|roots| {
                build_cache::BuildCache::new(
                    packer_target_dir
                        .join("build-cache")
                        .join(format!("{}.json", sanitize_path_component(&output_name))),
                    cache_key,
                    roots,
                    cache_inputs::environment(),
                )
            })
            .map_err(|error| eprintln!("trueos-blueprint: cache unavailable: {error}"))
            .ok()
    };
    if cache_action(&mut build_cache, |cache| cache.is_fresh()).unwrap_or(false) {
        let workload = codex_workload_sdk
            .as_ref()
            .map(|sdk| codex_workload::verify_cached(&out, app_dir, sdk));
        if let Some(Err(error)) = workload {
            println!("trueos-blueprint: Codex workload receipt requires rebuild: {error}");
        } else {
            println!("trueos-blueprint: up to date: {}", out.display());
            return Ok(out);
        }
    }
    cache_action(&mut build_cache, |cache| {
        cache.invalidate()?;
        cache.watch(Vec::new())
    });

    ensure_app_lockfile(app_dir, manifest_path)?;

    let std_sysroot = if matches!(build_settings.flavor, BuildFlavor::TokioStd) {
        let sdk =
            blueprint_root(app_dir).ok_or("cannot locate Blueprint SDK for TRUEOS std backend")?;
        Some(std_backend::prepare(&sdk)?)
    } else {
        None
    };

    let target_spec = cargo_target_spec_path(&target_input, &packer_target_dir)?;
    let target_name = target_spec
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("bad target spec path: {}", target_spec.display()))?
        .to_string();
    let cargo_cache_root = cargo_cache_root(&app_dir, &packer_target_dir);
    let cache_label = match build_settings.flavor {
        BuildFlavor::TokioStd => format!(
            "{}-{}",
            build_settings.flavor.cache_label(),
            std_sysroot
                .as_ref()
                .ok_or("missing private std sysroot")?
                .cache_revision(&target_spec)?,
        ),
        BuildFlavor::ThinNoStd => build_settings.flavor.cache_label().to_string(),
    };
    let cargo_target_dir = cargo_cache_root.join(&target_name).join(cache_label);
    let cargo_target_dir = if stack_capture {
        cargo_target_dir.join("stack-capture")
    } else {
        cargo_target_dir
    };
    fs::create_dir_all(&cargo_target_dir).map_err(io_string)?;
    let target_dir = cargo_target_dir
        .join(&target_name)
        .join(cargo_profile.target_subdir());
    let deps_dir = target_dir.join("deps");

    let staging = staging::StagingGuard::new(&work_dir)?;

    let source_overlay =
        source_overlay_patches(app_dir, manifest_path, &work_dir, &build_settings)?;
    if let Some(sysroot) = &std_sysroot {
        ensure_rust_src_libc_lock_matches_overlay(
            &sysroot.sysroot,
            &source_overlay,
            &cargo_target_dir,
        )?;
    }
    let lock_mismatches = source_overlay_lock_mismatches(app_dir, &source_overlay)?;
    preflight_source_overlay_version_alignment(
        app_dir,
        manifest_path,
        &lock_mismatches,
        &source_overlay,
    )?;
    let codex_cli_before_staging = codex_workload_sdk
        .as_ref()
        .map(|_| codex_workload::snapshot_cli(app_dir))
        .transpose()?;
    let cargo_manifest_path = staged_manifest_for_overlay(
        app_dir,
        manifest_path,
        &work_dir,
        &build_settings,
        &source_overlay,
        &lock_mismatches,
    )?
    .unwrap_or_else(|| manifest_path.to_path_buf());
    let metadata = enforce_source_overlay_lock(&cargo_manifest_path, &source_overlay)?;
    let codex_workload_sources = if let (Some(sdk), Some(cli_before_staging)) = (
        codex_workload_sdk.as_ref(),
        codex_cli_before_staging.as_ref(),
    ) {
        Some(codex_workload::from_metadata(
            app_dir,
            sdk,
            &cargo_manifest_path,
            &metadata,
            cli_before_staging,
        )?)
    } else {
        None
    };
    staging.finish()?;
    let dependencies = cache_inputs::Dependencies::from_metadata(
        &metadata,
        &cargo_manifest_path,
        app_dir,
        &work_dir,
    )
    .map_err(|error| eprintln!("trueos-blueprint: cache unavailable: {error}"))
    .ok();
    if let Some(dependencies) = dependencies.as_ref() {
        let mut roots = dependencies.roots();
        if let Some(sysroot) = &std_sysroot {
            roots.push(sysroot.sysroot.join("lib/rustlib/src/rust/library"));
        }
        cache_action(&mut build_cache, |cache| cache.watch(roots));
    } else {
        build_cache = None;
    }

    let mut cargo = toolchain::cargo_command();
    if let Some(sysroot) = &std_sysroot {
        sysroot.configure_cargo(&mut cargo);
    }
    if let Some(manifest_dir) = cargo_manifest_path.parent() {
        cargo.current_dir(manifest_dir);
    }
    cargo
        .arg("rustc")
        .arg("--message-format=json-render-diagnostics")
        .arg("-Z")
        .arg(match build_settings.flavor {
            BuildFlavor::TokioStd => "build-std=core,compiler_builtins,alloc,std,panic_abort",
            BuildFlavor::ThinNoStd => "build-std=core,compiler_builtins,alloc",
        })
        .arg("-Z")
        .arg("json-target-spec")
        .arg("--target")
        .arg(&target_spec)
        .arg("--manifest-path")
        .arg(&cargo_manifest_path);
    if !source_overlay.is_empty() {
        println!(
            "trueos-blueprint: source overlay crates: {}",
            source_overlay
                .iter()
                .map(|patch| format!("{}={}", patch.key, patch.path.display()))
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    push_source_overlay_configs(&mut cargo, &source_overlay);
    push_extra_rustflags(&mut cargo, BLUEPRINT_RUSTFLAGS);
    if output_name == "pumpkin" && matches!(cargo_profile, CargoProfile::Dev) {
        // Keep Cargo from oversubscribing the host while rustc parallelizes
        // Pumpkin's unusually large crate frontend.
        cargo.arg("--jobs").arg("2");
        push_extra_rustflags(&mut cargo, PUMPKIN_DEV_RUSTFLAGS);
    }
    push_bindgen_clang_args(&mut cargo);
    push_trueos_cc_flags(&mut cargo);
    if matches!(cargo_profile, CargoProfile::Release) {
        cargo.envs(BLUEPRINT_RELEASE_PROFILE_ENV.iter().copied());
    }
    if stack_capture {
        stack_capture::configure_cargo(&mut cargo, cargo_profile);
        println!(
            "trueos-blueprint: diagnostic stack capture enabled (full DWARF, frame pointers, retained sidecars)"
        );
    }
    cargo.env("RUSTC_BOOTSTRAP_SYNTHETIC_TARGET", "1");
    cargo.env("CARGO_TARGET_DIR", &cargo_target_dir);
    if let Some(root) = blueprint_root(app_dir) {
        // Source-overlay builds compile from a staged app directory. Preserve
        // the canonical catalog root for Blueprint sources intentionally
        // embedded with `include_str!`, such as rustc-min's runtime demo.
        cargo.env(BLUEPRINT_CATALOG_ROOT_ENV, root);
    }
    push_package_build_env(&mut cargo, manifest_path, env::var_os("LIBSQLITE3_FLAGS"))?;
    if rustc_tier.is_some() {
        toolchain::configure_rustc_bootstrap_env(&mut cargo, &target_name)?;
    }
    let declared_features = manifest_declared_features(&cargo_manifest_path)?;
    let has_trueos_dependency = manifest_has_dependency(&cargo_manifest_path, "trueos")?;
    let mut extra_features = required_features.to_vec();
    native_tokio_features::add(
        &cargo_manifest_path,
        build_settings.flavor,
        &mut extra_features,
    )?;
    for feature in &build_settings.features {
        push_app_or_trueos_feature(
            &mut extra_features,
            feature,
            &declared_features,
            has_trueos_dependency,
        );
    }
    if source_tree_mentions(app_dir, "trueos::ui3")? {
        push_app_or_trueos_feature(
            &mut extra_features,
            "ui3",
            &declared_features,
            has_trueos_dependency,
        );
    }
    if source_tree_mentions(app_dir, "trueos::platform::spawn_blocking")?
        || source_tree_mentions(app_dir, "trueos::worker")?
        || source_tree_mentions(app_dir, "t::worker")?
    {
        push_app_or_trueos_feature(
            &mut extra_features,
            "tokio-runtime",
            &declared_features,
            has_trueos_dependency,
        );
    }
    if !build_settings.source.declares_global_allocator && has_trueos_dependency {
        push_feature(&mut extra_features, "trueos/default-global-allocator");
    }
    let mut no_default_features = false;
    if declared_features
        .iter()
        .any(|feature| feature == "trueos-blueprint")
    {
        no_default_features = true;
        push_feature(&mut extra_features, "trueos-blueprint");
    }
    if matches!(build_settings.flavor, BuildFlavor::ThinNoStd)
        && !build_settings.source.declares_panic_handler
        && has_trueos_dependency
    {
        push_feature(&mut extra_features, "trueos/default-panic-handler");
    }
    if matches!(build_settings.flavor, BuildFlavor::ThinNoStd) || is_helix_app_dir(app_dir) {
        no_default_features = true;
    } else if build_settings.source.uses_tokio_net {
        push_app_or_trueos_feature(
            &mut extra_features,
            "tokio-net-probe",
            &declared_features,
            has_trueos_dependency,
        );
    }
    if no_default_features {
        cargo.arg("--no-default-features");
    }
    if !extra_features.is_empty() {
        cargo.arg("--features").arg(extra_features.join(","));
    }
    match cargo_profile {
        CargoProfile::Dev => {}
        CargoProfile::Release => {
            cargo.arg("--release");
        }
        CargoProfile::Bringup => {
            cargo.arg("--profile").arg("bringup");
        }
    }

    match &build_target {
        BuildTarget::Package => {
            let has_explicit_bin = package_bin_name(manifest_path)?.is_some();
            let has_auto_main_bin = build_settings
                .source_path
                .file_name()
                .and_then(|name| name.to_str())
                == Some("main.rs");
            if has_explicit_bin || has_auto_main_bin {
                cargo.arg("--bin").arg(&output_name);
            }
        }
        BuildTarget::Example(name) => {
            cargo.arg("--example").arg(name);
        }
    };
    if check_only {
        let receipt = work_dir.join("native-check.json");
        if receipt.exists() {
            fs::remove_file(&receipt).map_err(io_string)?;
        }
        let mut check = check_only::command(&cargo)?;
        run_cargo_rustc_command(&mut check, "cargo check", &deps_dir)?;
        return check_only::receipt(&receipt, &check);
    }

    // Derive ownership from this staged invocation, including its profile,
    // features, patches and build-std graph. Plan once; cached artifact names
    // cannot establish a dependency's current package/source identity.
    let native_fold_plan = if output_name == "codex" {
        Some(native_fold::capture_plan(
            &cargo,
            &work_dir,
            "codex_network_proxy",
        )?)
    } else {
        if stack_capture {
            native_fold::capture_unit_graph(&cargo, &work_dir)?;
        }
        None
    };
    cargo.arg("--").arg("-Zno-link").arg("--emit=obj");

    println!(
        "trueos-blueprint: cargo artifact profile: {}",
        cargo_profile.label()
    );
    println!(
        "trueos-blueprint: cargo artifact cache: {}",
        cargo_target_dir.display()
    );
    let mut cargo_artifacts = run_cargo_rustc_command(&mut cargo, "cargo rustc", &deps_dir)?;
    if let Some(sources) = &codex_workload_sources {
        sources.verify_compiled(&cargo_artifacts)?;
    }

    if !deps_dir.is_dir() {
        return Err(format!("missing deps dir: {}", deps_dir.display()));
    }
    let (rustc_payload, rustc_sysroot_metadata) = if rustc_tier.is_some() && rustc_embed_sysroot {
        let requested = package_blueprint_rustc_payload_dependencies(&cargo_manifest_path)?;
        if requested.is_empty() {
            (
                RustcPayloadSelection::default(),
                cargo_artifacts.sysroot_metadata.clone(),
            )
        } else {
            let metadata = cargo_metadata_for_rustc_payload(
                &cargo_manifest_path,
                &target_spec,
                &source_overlay,
                no_default_features,
                &extra_features,
            )?;
            let isolated = build_isolated_rustc_payload(
                &metadata,
                &requested,
                &work_dir,
                &cargo_target_dir,
                &target_spec,
                &target_name,
                cargo_profile,
                &source_overlay,
            )?;
            cargo_artifacts
                .input_files
                .extend(isolated.artifacts.input_files.iter().cloned());
            cargo_artifacts
                .build_script_outputs
                .extend(isolated.artifacts.build_script_outputs.iter().cloned());
            cargo_artifacts
                .package_manifests
                .extend(isolated.artifacts.package_manifests.clone());
            let isolated_metadata = cargo_metadata_for_rustc_payload(
                &isolated.manifest_path,
                &target_spec,
                &source_overlay,
                false,
                &[],
            )?;
            (
                select_rustc_payload(
                    &isolated_metadata,
                    &requested,
                    &isolated.artifacts.target_metadata,
                )?,
                isolated.artifacts.sysroot_metadata,
            )
        }
    } else {
        (RustcPayloadSelection::default(), Vec::new())
    };

    let root_artifacts = match &build_target {
        BuildTarget::Package => {
            latest_cargo_root_artifacts(&deps_dir, &cargo_artifact_stem(&output_name))?
        }
        BuildTarget::Example(name) => {
            latest_cargo_root_artifacts(&target_dir.join("examples"), &cargo_artifact_stem(name))?
        }
    };
    // Cargo's JSON stream describes every artifact produced or reused during
    // this invocation, including mutually exclusive build-std panic runtimes.
    // The root crate's `.rlink` is rustc's selected native link closure.
    let rlibs = collect_rlibs_for_rlink(&root_artifacts.rlink, &deps_dir)?;
    verify_selected_panic_runtime(&rlibs)?;
    if stack_capture {
        stack_capture::retain_native_inventory(
            &root_artifacts,
            &rlibs,
            &cargo_artifacts.target_archives,
            &work_dir,
        )?;
    }

    let app_obj = if root_artifacts.objects.len() == 1 {
        root_artifacts.objects[0].clone()
    } else {
        println!(
            "trueos-blueprint: combining {} root codegen objects",
            root_artifacts.objects.len()
        );
        let combined = work_dir.join("app.codegen.o");
        let response_file = work_dir.join("root-codegen-objects.rsp");
        write_linker_response_file(&response_file, &root_artifacts.objects)?;
        let mut ld = tool_command(&["ld.lld", "rust-lld", "ld"])?;
        ld.arg("-r")
            .arg("-o")
            .arg(&combined)
            .arg(format!("@{}", response_file.display()));
        run_command(&mut ld, "root codegen-unit link")?;
        combined
    };

    let linked = work_dir.join("module.o");
    let stripped = work_dir.join("module.stripped.o");
    let entry_symbol = entry_symbol_name(&app_obj);
    let link_app_obj = if let Some(symbol) = &entry_symbol {
        let rooted = work_dir.join("app.rooted.o");
        let mut objcopy = tool_command(&["llvm-objcopy", "rust-objcopy", "objcopy"])?;
        objcopy
            .arg("--globalize-symbol")
            .arg(symbol)
            .arg(&app_obj)
            .arg(&rooted);
        run_command(&mut objcopy, "objcopy globalize")?;
        rooted
    } else {
        app_obj.clone()
    };

    let mut ld = tool_command(&["ld.lld", "rust-lld", "ld"])?;
    ld.arg("-r").arg("--gc-sections");
    // Large applications otherwise retain hundreds of thousands of individual
    // code/data sections and their ELF directory entries and names.
    if stack_capture
        || rustc_tier.is_some()
        || output_name == "voxy"
        || output_name == "codex"
        || (output_name == "pumpkin" && matches!(cargo_profile, CargoProfile::Dev))
    {
        let linker_script = work_dir.join("rel-coalesce.ld");
        fs::write(&linker_script, REL_COALESCE_LINKER_SCRIPT).map_err(io_string)?;
        ld.arg("-T").arg(&linker_script);
    }
    if !stack_capture && (rustc_tier.is_some() || output_name == "codex") {
        // Large compiler and CLI packs emit hundreds of thousands of local
        // section and symbol names.
        // They are neither Blueprint imports nor entrypoints, and retaining
        // them makes the outer archive substantially less compressible.
        ld.arg("--discard-all");
    }
    ld.arg("-o").arg(&linked);
    if let Some(symbol) = &entry_symbol {
        ld.arg("--undefined").arg(symbol);
    }
    ld.arg(&link_app_obj);
    if !rlibs.is_empty() {
        ld.arg("--start-group");
        if let Some(plan) = &native_fold_plan {
            let inputs = native_fold::write_link_inputs(
                plan,
                &rlibs,
                &cargo_artifacts.target_archives,
                &root_artifacts.rlink,
                &work_dir,
            )?;
            ld.args(inputs);
        } else {
            ld.args(&rlibs);
        }
        ld.arg("--end-group");
    }

    run_command(&mut ld, "ld")?;
    relocatable_common::materialize(&linked)?;

    // A relocatable ELF import records only a symbol name, not its C function
    // type. Compare the source contracts while that information is still
    // available and refuse to package a register-layout mismatch.
    abi_guard::verify_before_pack(blueprint_root(app_dir).as_deref(), &linked)?;

    let mut objcopy = tool_command(&["llvm-objcopy", "rust-objcopy", "objcopy"])?;
    objcopy
        .arg("--strip-debug")
        // LTO can retain compiler-only inputs in relocatable objects, including
        // compiler_builtins. Match builtin packaging and keep native relocations.
        .arg("--remove-section=.llvmbc")
        .arg("--remove-section=.llvmcmd")
        .arg("--set-section-flags")
        .arg(".trueos.shaders=readonly")
        .arg(&linked)
        .arg(&stripped);
    run_command(&mut objcopy, "objcopy")?;

    let packaged_elf = match rustc_tier {
        Some(tier) if rustc_embed_sysroot => {
            let asset_elf = work_dir.join("module.assets.o");
            let assets = rustc_sysroot_asset_entries(
                tier,
                &target_spec,
                &target_name,
                &rustc_sysroot_metadata,
                &rustc_payload,
            )?;
            println!(
                "trueos-blueprint: embedding native rustc sysroot tier={} files={}",
                rustc_tier_label(tier),
                assets.len()
            );
            attach_trueos_asset_bundle(&stripped, &asset_elf, &assets)?
        }
        _ => stripped.clone(),
    };

    fs::create_dir_all(out.parent().ok_or("bad output path")?).map_err(io_string)?;
    let codex_verification = codex_workload_sources
        .as_ref()
        .map(|_| codex_artifact::verify(&packaged_elf))
        .transpose()?;
    let entry_hint_hex = entry_hint_hex(&packaged_elf);
    write_blueprint(&out, &packaged_elf, &entry_hint_hex, capability_flags)?;
    let codex_receipt = if let (Some(sdk), Some(sources), Some(verification)) = (
        codex_workload_sdk.as_ref(),
        codex_workload_sources,
        codex_verification,
    ) {
        Some(codex_workload::write_receipt(
            &out,
            app_dir,
            sdk,
            sources,
            verification,
        )?)
    } else {
        None
    };
    if stack_capture {
        stack_capture::retain_sidecars(&out, &linked, &packaged_elf, cargo_profile)?;
    }
    if let (Some(cache), Some(dependencies)) = (build_cache.as_mut(), dependencies.as_ref()) {
        let mut outputs = vec![out.clone()];
        outputs.extend(codex_receipt);
        if stack_capture {
            outputs.extend([
                out.with_extension("debug.o"),
                out.with_extension("packed.o"),
                out.with_extension("debug.json"),
            ]);
        }
        match dependencies
            .extra_inputs(&cargo_artifacts, &cargo_target_dir)
            .and_then(|inputs| cache.record(outputs, inputs))
        {
            Ok(true) => {}
            Ok(false) => println!(
                "trueos-blueprint: inputs changed during build; next invocation will recheck"
            ),
            Err(error) => eprintln!("trueos-blueprint: cache not recorded: {error}"),
        }
    }
    println!("packed {} -> {}", app_obj.display(), out.display());
    Ok(out)
}

fn push_package_build_env(
    cargo: &mut Command,
    manifest_path: &Path,
    inherited_sqlite_flags: Option<std::ffi::OsString>,
) -> Result<(), String> {
    for (key, value) in package_blueprint_build_env(manifest_path)? {
        cargo.env(key, value);
    }
    for (key, path) in package_blueprint_build_env_paths(manifest_path)? {
        cargo.env(key, path);
    }
    let mut sqlite_flags = inherited_sqlite_flags.unwrap_or_default();
    if let Some((_, Some(app_flags))) = cargo.get_envs().find(|(key, _)| *key == "LIBSQLITE3_FLAGS")
    {
        sqlite_flags.push(" ");
        sqlite_flags.push(app_flags);
    }
    // SQLite's optional sort workers create POSIX pthreads directly, which
    // Blueprint loaders reject. Keep mutex/thread safety enabled and execute
    // SQL on the caller's carrier. This must follow inherited and app flags.
    sqlite_flags.push(" -USQLITE_MAX_WORKER_THREADS -DSQLITE_MAX_WORKER_THREADS=0");
    cargo.env("LIBSQLITE3_FLAGS", sqlite_flags);
    Ok(())
}

// Caching is optional; an unreadable stamp/input must fall back to the build.
fn cache_action<T>(
    cache: &mut Option<build_cache::BuildCache>,
    action: impl FnOnce(&mut build_cache::BuildCache) -> Result<T, String>,
) -> Option<T> {
    match cache.as_mut().map(action)? {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!("trueos-blueprint: cache unavailable: {error}");
            *cache = None;
            None
        }
    }
}

fn rustc_tier_label(tier: RustcTier) -> &'static str {
    match tier {
        RustcTier::Min => "min",
    }
}

fn rustc_sysroot_asset_entries(
    tier: RustcTier,
    target_spec: &Path,
    target_name: &str,
    metadata: &[cargo_output::CargoTargetMetadataArtifact],
    payload: &RustcPayloadSelection,
) -> Result<Vec<AssetBundleEntry>, String> {
    let selected_metadata = match tier {
        RustcTier::Min => {
            let mut selected = Vec::with_capacity(3);
            for crate_name in ["core", "compiler_builtins", "alloc"] {
                let mut matches = metadata
                    .iter()
                    .filter(|artifact| artifact.crate_name == crate_name);
                let Some(artifact) = matches.next() else {
                    return Err(format!(
                        "native rustc min build produced no authenticated build-std \
                         {crate_name} metadata; refusing to package an unusable core sysroot"
                    ));
                };
                if matches.next().is_some() {
                    return Err(format!(
                        "native rustc min build produced ambiguous authenticated build-std \
                         {crate_name} metadata; refusing to guess"
                    ));
                }
                selected.push(artifact);
            }
            selected
        }
    };
    let target_file = target_spec
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "bad native rustc target spec path: {}",
                target_spec.display()
            )
        })?;
    let identity = toolchain::rustc_identity()?;
    let mut manifest = format!(
        "format=trueos-rustc-sysroot-v1\n\
         tier={}\n\
         toolchain={}\n\
         rustc={}\n\
         commit={}\n\
         commit-date={}\n\
         build-host={}\n\
         target={}\n\
         metadata-count={}\n\
         payload-metadata-count={}\n\
         payload-extern-count={}\n",
        rustc_tier_label(tier),
        toolchain::RUST_TOOLCHAIN,
        identity.version,
        identity.commit_hash,
        identity.commit_date,
        identity.host,
        target_name,
        selected_metadata.len(),
        payload.artifacts.len(),
        payload.direct_externs.len()
    );

    let target_bytes = fs::read(target_spec).map_err(io_string)?;
    let mut entries = Vec::with_capacity(selected_metadata.len() + payload.artifacts.len() + 3);
    entries.push(AssetBundleEntry::new(
        format!("rustc-sysroot/{target_file}"),
        target_bytes.clone(),
    ));
    // `--target rustc-sysroot/<triple>.json` supplies the requested target,
    // while rustc independently resolves its compiled host tuple when it
    // creates the session. Make the same authenticated specification
    // available at rustc's standard sysroot host-target fallback.
    entries.push(AssetBundleEntry::new(
        format!("rustc-sysroot/lib/rustlib/{target_name}/target.json"),
        target_bytes,
    ));
    for artifact in selected_metadata {
        let file_name = artifact
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "bad native rustc sysroot metadata path: {}",
                    artifact.path.display()
                )
            })?;
        if artifact
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            != Some("rmeta")
        {
            return Err(format!(
                "native rustc sysroot artifact is not metadata: {}",
                artifact.path.display()
            ));
        }
        manifest.push_str(&format!("metadata={} {}\n", artifact.crate_name, file_name));
        entries.push(AssetBundleEntry::new(
            format!("rustc-sysroot/lib/rustlib/{target_name}/lib/{file_name}"),
            fs::read(&artifact.path).map_err(io_string)?,
        ));
    }
    for artifact in &payload.artifacts {
        let file_name = artifact
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "bad rustc payload metadata path: {}",
                    artifact.path.display()
                )
            })?;
        if artifact
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            != Some("rmeta")
        {
            return Err(format!(
                "rustc payload artifact is not metadata: {}",
                artifact.path.display()
            ));
        }
        manifest.push_str(&format!("payload={} {}\n", artifact.crate_name, file_name));
        entries.push(AssetBundleEntry::new(
            format!("rustc-payload/lib/{file_name}"),
            fs::read(&artifact.path).map_err(io_string)?,
        ));
    }
    for direct in &payload.direct_externs {
        let file_name = direct
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                format!(
                    "bad direct rustc payload metadata path: {}",
                    direct.path.display()
                )
            })?;
        manifest.push_str(&format!(
            "extern={} {} {}\n",
            direct.alias, direct.crate_name, file_name
        ));
    }
    entries.push(AssetBundleEntry::new(
        "rustc-sysroot/TRUEOS_SYSROOT_MANIFEST",
        manifest.into_bytes(),
    ));
    Ok(entries)
}

fn push_feature(features: &mut Vec<String>, feature: &str) {
    if !features.iter().any(|existing| existing == feature) {
        features.push(feature.to_string());
    }
}

fn run_command(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|err| format!("{label} failed to start: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} failed with status {status}"))
    }
}

fn source_tree_mentions(app_dir: &Path, needle: &str) -> Result<bool, String> {
    let source_dir = app_dir.join("src");
    if !source_dir.is_dir() {
        return Ok(false);
    }
    source_tree_mentions_in_dir(&source_dir, needle)
}

fn source_tree_mentions_in_dir(dir: &Path, needle: &str) -> Result<bool, String> {
    for entry in fs::read_dir(dir).map_err(io_string)? {
        let entry = entry.map_err(io_string)?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_string)?;
        if file_type.is_dir() {
            if source_tree_mentions_in_dir(&path, needle)? {
                return Ok(true);
            }
            continue;
        }
        if !file_type.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        if fs::read_to_string(&path)
            .map_err(io_string)?
            .contains(needle)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn run_staged_lock_overlay_update(
    staged_manifest: &Path,
    staged_source_overlay: &[CratePatch],
    mismatch: &LockMismatch,
) -> Result<(), String> {
    if staged_lock_overlay_aligned(staged_manifest, mismatch)? {
        return Ok(());
    }

    // The futures facade, executor, and utilities publish in lockstep.
    // Downgrading only the patched futures-util package can be impossible when
    // a freshly resolved facade or executor requires its own newer patch
    // release. Align those dependants first so Cargo can then select TRUEOS's
    // vendored futures-util implementation.
    if mismatch.name == "futures-util" {
        let lock_path = generated_lock_path(staged_manifest)?;
        for dependant_name in ["futures", "futures-executor"] {
            if let Some(dependant) = lock_packages(&lock_path)?.into_iter().find(|package| {
                package.name == dependant_name
                    && package.version != mismatch.overlay_version
                    && cargo_semver_same_line(&package.version, &mismatch.overlay_version)
            }) {
                let dependant_mismatch = LockMismatch {
                    name: dependant.name,
                    locked_version: dependant.version,
                    overlay_version: mismatch.overlay_version.clone(),
                };
                run_staged_lock_overlay_update(
                    staged_manifest,
                    staged_source_overlay,
                    &dependant_mismatch,
                )?;
            }
        }
    }

    let package_specs = [
        format!("{}@{}", mismatch.name, mismatch.locked_version),
        mismatch.name.clone(),
    ];

    for (index, package_spec) in package_specs.iter().enumerate() {
        if staged_lock_overlay_aligned(staged_manifest, mismatch)? {
            return Ok(());
        }

        let mut update = toolchain::cargo_command();
        update
            .arg("update")
            .arg("--manifest-path")
            .arg(staged_manifest)
            .arg("-p")
            .arg(package_spec)
            .arg("--precise")
            .arg(&mismatch.overlay_version);
        push_source_overlay_configs(&mut update, staged_source_overlay);

        match update.output() {
            Ok(output) if output.status.success() => {
                let notes =
                    write_filtered_cargo_output("cargo update", &output.stdout, &output.stderr)?;
                print_cargo_output_notes("cargo update", &notes);
                return Ok(());
            }
            Ok(output) if index + 1 == package_specs.len() => {
                let notes =
                    write_filtered_cargo_output("cargo update", &output.stdout, &output.stderr)?;
                print_cargo_output_notes("cargo update", &notes);
                if staged_lock_overlay_aligned(staged_manifest, mismatch)? {
                    return Ok(());
                }
                return Err(format!("cargo update failed with status {}", output.status));
            }
            Ok(output) => {
                let notes =
                    write_filtered_cargo_output("cargo update", &output.stdout, &output.stderr)?;
                print_cargo_output_notes("cargo update", &notes);
                println!(
                    "trueos-blueprint: retrying staged lock overlay for {} without version-qualified package id",
                    mismatch.name
                );
            }
            Err(err) => {
                return Err(format!("cargo update failed to start: {err}"));
            }
        }
    }

    Err("cargo update failed unexpectedly".to_string())
}

fn staged_lock_overlay_aligned(
    staged_manifest: &Path,
    mismatch: &LockMismatch,
) -> Result<bool, String> {
    let lock_path = generated_lock_path(staged_manifest)?;
    let locked = lock_packages(&lock_path)?;
    let mut has_overlay_version = false;
    let mut has_same_semver_line = false;
    for package in locked
        .iter()
        .filter(|package| package.name == mismatch.name)
    {
        if cargo_semver_same_line(&package.version, &mismatch.overlay_version) {
            has_same_semver_line = true;
        }
        if package.version == mismatch.overlay_version {
            has_overlay_version = true;
        } else if cargo_semver_same_line(&package.version, &mismatch.overlay_version) {
            return Ok(false);
        }
    }
    // Earlier overlay updates can remove an optional or host-only dependency
    // from the staged graph entirely. In that case there is no remaining unit
    // on this semver line to repin.
    Ok(has_overlay_version || !has_same_semver_line)
}

fn enforce_source_overlay_lock(
    staged_manifest: &Path,
    staged_source_overlay: &[CratePatch],
) -> Result<CargoMetadata, String> {
    let mut resolve = toolchain::cargo_command();
    resolve
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--manifest-path")
        .arg(staged_manifest);
    push_source_overlay_configs(&mut resolve, staged_source_overlay);
    let mut output = resolve
        .output()
        .map_err(|err| format!("cargo metadata failed to start: {err}"))?;
    let notes = write_filtered_cargo_output("cargo metadata", &[], &output.stderr)?;
    print_cargo_output_notes("cargo metadata", &notes);
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed with status {}",
            output.status
        ));
    }
    let lock_path = generated_lock_path(staged_manifest)?;

    let root_name = package_name(staged_manifest)?;
    let mut locked = lock_packages(&lock_path)?;
    let mut reachable = reachable_package_names(&locked, &root_name);
    let mut forced = Vec::new();
    for patch in staged_source_overlay {
        let Some(overlay_version) = package_version(&patch.path.join("Cargo.toml"))? else {
            continue;
        };
        if locked.iter().any(|package| {
            package.name == patch.name
                && package.version == overlay_version
                && package.source.is_none()
        }) {
            continue;
        };
        let Some(current) = locked.iter().find(|package| {
            package.name == patch.name && cargo_semver_same_line(&package.version, &overlay_version)
        }) else {
            continue;
        };
        if !reachable.contains(&patch.name) {
            continue;
        }

        let mismatch = LockMismatch {
            name: patch.name.clone(),
            locked_version: current.version.clone(),
            overlay_version,
        };
        run_staged_lock_overlay_update(staged_manifest, staged_source_overlay, &mismatch)?;
        forced.push(format!(
            "{} {}->{}",
            mismatch.name, mismatch.locked_version, mismatch.overlay_version
        ));
        locked = lock_packages(&lock_path)?;
        reachable = reachable_package_names(&locked, &root_name);
    }

    if !forced.is_empty() {
        println!(
            "trueos-blueprint: source overlay lock forced: {}",
            forced.join(",")
        );
    }

    let mut violations = Vec::new();
    for patch in staged_source_overlay {
        let Some(overlay_version) = package_version(&patch.path.join("Cargo.toml"))? else {
            continue;
        };
        if !reachable.contains(&patch.name) {
            continue;
        }
        for package in locked
            .iter()
            .filter(|package| package.name == patch.name && package.version == overlay_version)
        {
            if let Some(source) = &package.source {
                violations.push(format!(
                    "{} {} resolved from {} instead of overlay path {}",
                    patch.name,
                    package.version,
                    source,
                    patch.path.display()
                ));
            }
        }
    }

    if violations.is_empty() {
        if !forced.is_empty() {
            output = resolve.output().map_err(io_string)?;
            let notes = write_filtered_cargo_output("cargo metadata", &[], &output.stderr)?;
            print_cargo_output_notes("cargo metadata", &notes);
            if !output.status.success() {
                return Err(format!(
                    "cargo metadata failed with status {}",
                    output.status
                ));
            }
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("invalid resolved Cargo metadata: {error}"))
    } else {
        Err(format!(
            "source overlay lock guard failed; refusing to build with bypassed pins: {}",
            violations.join("; ")
        ))
    }
}

fn generated_lock_path(manifest_path: &Path) -> Result<PathBuf, String> {
    let manifest_dir = manifest_path
        .parent()
        .ok_or_else(|| format!("bad manifest path: {}", manifest_path.display()))?;
    for ancestor in manifest_dir.ancestors() {
        let candidate = ancestor.join("Cargo.lock");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "cargo generate-lockfile did not create a Cargo.lock near {}",
        manifest_path.display()
    ))
}

fn reachable_package_names(locked: &[LockedPackage], root_name: &str) -> BTreeSet<String> {
    let mut reachable = BTreeSet::new();
    let mut stack = vec![root_name.to_string()];

    while let Some(name) = stack.pop() {
        if !reachable.insert(name.clone()) {
            continue;
        }
        for package in locked.iter().filter(|package| package.name == name) {
            for dep in &package.dependencies {
                if !reachable.contains(dep) {
                    stack.push(dep.clone());
                }
            }
        }
    }

    reachable
}

fn cargo_semver_same_line(version: &str, overlay: &str) -> bool {
    let Some((version_major, version_minor)) = semver_major_minor(version) else {
        return false;
    };
    let Some((overlay_major, overlay_minor)) = semver_major_minor(overlay) else {
        return false;
    };

    if overlay_major == 0 {
        version_major == 0 && version_minor == overlay_minor
    } else {
        version_major == overlay_major
    }
}

fn semver_major_minor(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

fn io_string(err: io::Error) -> String {
    err.to_string()
}

fn default_target_spec(app_dir: &Path) -> Result<PathBuf, String> {
    if let Some(target_spec) = env_path(TARGET_SPEC_ENV) {
        if target_spec.is_file() {
            return Ok(target_spec);
        }
        return Err(format!(
            "{TARGET_SPEC_ENV} points to missing target spec {}",
            target_spec.display()
        ));
    }

    for candidate in [
        app_dir.join("target.json"),
        app_dir.join("trueos.json"),
        app_dir.join("trueos-app.json"),
    ] {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    for ancestor in app_dir.ancestors().skip(1) {
        for candidate in [
            ancestor.join("target.json"),
            ancestor.join("trueos.json"),
            ancestor.join("trueos-app.json"),
        ] {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    if let Some(root) = current_blueprint_root() {
        for candidate in [
            root.join("target.json"),
            root.join("trueos.json"),
            root.join("trueos-app.json"),
            root.join("apps").join("target.json"),
        ] {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(format!(
        "cannot infer target spec from {}; expected target.json near the blueprint Cargo.toml",
        app_dir.display()
    ))
}

fn cargo_target_spec_path(target_spec: &Path, packer_target_dir: &Path) -> Result<PathBuf, String> {
    if target_spec.file_stem().and_then(|stem| stem.to_str()) != Some("target") {
        return Ok(target_spec.to_path_buf());
    }

    let staged = packer_target_dir.join("x86_64-unknown-trueos.json");
    fs::create_dir_all(packer_target_dir).map_err(io_string)?;
    if fs::read(&staged).ok() != Some(fs::read(target_spec).map_err(io_string)?) {
        fs::copy(target_spec, &staged).map_err(io_string)?;
    }
    Ok(staged)
}

fn cargo_cache_root(app_dir: &Path, default_packer_target_dir: &Path) -> PathBuf {
    if let Some(path) = env_path(CARGO_CACHE_DIR_ENV) {
        return path;
    }

    blueprint_root(app_dir)
        .map(|root| {
            root.join("target")
                .join("trueos-blueprint")
                .join("cargo-cache")
        })
        .unwrap_or_else(|| default_packer_target_dir.join("cargo-cache"))
}

fn blueprint_root(app_dir: &Path) -> Option<PathBuf> {
    blueprint_root_from_ancestors(app_dir).or_else(current_blueprint_root)
}

fn current_blueprint_root() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    blueprint_root_from_ancestors(&cwd)
}

fn blueprint_root_from_ancestors(app_dir: &Path) -> Option<PathBuf> {
    for ancestor in app_dir.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if manifest.is_file()
            && ancestor.join("apps.json").is_file()
            && package_name(&manifest).ok().as_deref() == Some("trueos-blueprint")
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn env_path(name: &str) -> Option<PathBuf> {
    let value = env::var_os(name)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Some(path)
    } else {
        env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

fn pinned_rust_src_path(sysroot: &Path, relative: &str) -> Result<PathBuf, String> {
    Ok(sysroot.join("lib/rustlib/src/rust/library").join(relative))
}

const TRUEOS_STD_RANDOM_BACKEND: &str = r#"//! TRUEOS kernel random source.

unsafe extern "C" {
    fn sys_rand(recv_buf: *mut u32, words: usize);
}

pub fn fill_bytes(bytes: &mut [u8]) {
    let (pre, words, post) = unsafe { bytes.align_to_mut::<u32>() };
    if !words.is_empty() {
        unsafe {
            sys_rand(words.as_mut_ptr(), words.len());
        }
    }

    let mut buf = [0u32; 2];
    let len = (pre.len() + post.len() + size_of::<u32>() - 1) / size_of::<u32>();
    if len != 0 {
        unsafe { sys_rand(buf.as_mut_ptr(), len) };
    }

    let buf = buf.map(u32::to_ne_bytes);
    let buf = buf.as_flattened();
    pre.copy_from_slice(&buf[..pre.len()]);
    post.copy_from_slice(&buf[pre.len()..pre.len() + post.len()]);
}
"#;

const TRUEOS_STD_IO_ERRNO_BACKEND: &str = r#"#[cfg(target_os = "trueos")]
#[thread_local]
static mut TRUEOS_ERRNO: i32 = 0;

#[cfg(target_os = "trueos")]
pub fn errno_location() -> *mut i32 {
    &raw mut TRUEOS_ERRNO
}

#[cfg(target_os = "trueos")]
pub fn set_errno(error: i32) {
    unsafe {
        *errno_location() = error;
    }
}

pub fn errno() -> i32 {
    #[cfg(target_os = "trueos")]
    {
        return unsafe { *errno_location() };
    }
    #[cfg(not(target_os = "trueos"))]
    {
        0
    }
}
"#;

fn ensure_rust_src_file(
    sysroot: &Path,
    relative: &str,
    contents: &str,
    label: &str,
) -> Result<(), String> {
    let path = pinned_rust_src_path(sysroot, relative)?;
    match fs::read_to_string(&path) {
        Ok(source) if source == contents => return Ok(()),
        Ok(_) => {
            return Err(format!(
                "failed to restore {}; existing {label} source differs from the pinned contents",
                path.display()
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "failed to read Rust std source {}: {err}",
                path.display()
            ));
        }
    }

    fs::write(&path, contents)
        .map_err(|err| format!("failed to create Rust std source {}: {err}", path.display()))?;
    println!(
        "trueos-blueprint: restored rust-src TRUEOS {label}: {}",
        path.display()
    );
    Ok(())
}

fn ensure_rust_src_replacement(
    sysroot: &Path,
    relative: &str,
    needle: &str,
    replacement: &str,
    label: &str,
) -> Result<(), String> {
    let path = pinned_rust_src_path(sysroot, relative)?;
    let source = fs::read_to_string(&path).map_err(|err| {
        format!(
            "failed to read Rust std source {}; install rust-src or check permissions: {err}",
            path.display()
        )
    })?;
    if source.contains(replacement) {
        return Ok(());
    }
    if !source.contains(needle) {
        return Err(format!(
            "failed to patch {}; missing {label} marker after nightly update",
            path.display()
        ));
    }

    let patched = source.replacen(needle, replacement, 1);
    fs::write(&path, patched)
        .map_err(|err| format!("failed to patch Rust std source {}: {err}", path.display()))?;
    println!(
        "trueos-blueprint: restored rust-src TRUEOS {label} hook: {}",
        path.display()
    );
    Ok(())
}

fn ensure_rust_std_trueos_cfg_hooks(sysroot: &Path) -> Result<(), String> {
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/io/error/mod.rs",
        "cfg_select! {\n    target_os = \"hermit\" => {",
        "cfg_select! {\n    target_os = \"trueos\" => {\n        mod generic;\n        pub use generic::*;\n    }\n    target_os = \"hermit\" => {",
        "errno-free TRUEOS I/O error backend",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/io/error/generic.rs",
        "pub fn errno() -> i32 {\n    0\n}",
        TRUEOS_STD_IO_ERRNO_BACKEND,
        "thread-local TRUEOS I/O errno backend",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/fs/unix.rs",
        r#"    let mut entries = Vec::new();
    for name in listing.split(|byte| *byte == b'\n') {
        if name.is_empty() || name == b"." || name == b".." {
            continue;
        }
        let name = crate::ffi::CString::new(name).map_err(|_| {
            io::const_error!(
                io::ErrorKind::InvalidData,
                "TRUEOSFS directory entry contains a NUL byte",
            )
        })?;
        entries.push(name);
    }
"#,
        &format!(
            "{}\n    let entries = trueos_directory_names(&listing)?;\n",
            include_str!("rust_std_trueos_dir_listing.rs"),
        ),
        "typed directory listing decoder",
    )?;
    ensure_rust_std_trueos_file_lock_methods(sysroot)?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/fs/unix.rs",
        r#"#[cfg(target_os = "trueos")]
pub fn rename(old: &CStr, new: &CStr) -> io::Result<()> {
    // There is deliberately no process-wide atomic-rename contract yet.
    // A compiler Blueprint is a single writer, so copy-then-remove provides
    // the required metadata/object publication semantics without inventing a
    // process or IPC subsystem.
    let old = Path::new(OsStr::from_bytes(old.to_bytes()));
    let new = Path::new(OsStr::from_bytes(new.to_bytes()));
    crate::fs::copy(old, new)?;
    crate::fs::remove_file(old)
}"#,
        r#"#[cfg(target_os = "trueos")]
pub fn rename(old: &CStr, new: &CStr) -> io::Result<()> {
    cvt(unsafe { libc::rename(old.as_ptr(), new.as_ptr()) }).map(|_| ())
}"#,
        "metadata-only POSIX rename",
    )?;
    ensure_rust_src_file(
        sysroot,
        "std/src/sys/random/trueos.rs",
        TRUEOS_STD_RANDOM_BACKEND,
        "random backend",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/os/mod.rs",
        "        #[cfg(target_os = \"linux\")]\n        pub mod linux;",
        "        #[cfg(any(target_os = \"linux\", target_os = \"trueos\"))]\n        pub mod linux;",
        "os::linux module",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/os/mod.rs",
        "#[cfg(any(target_os = \"linux\", target_os = \"android\", target_os = \"cygwin\", doc))]\nmod net;",
        "#[cfg(any(target_os = \"linux\", target_os = \"trueos\", target_os = \"android\", target_os = \"cygwin\", doc))]\nmod net;",
        "os::net module",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/os/unix/mod.rs",
        "    #[cfg(target_os = \"linux\")]\n    pub use crate::os::linux::*;",
        "    #[cfg(any(target_os = \"linux\", target_os = \"trueos\"))]\n    pub use crate::os::linux::*;",
        "Unix platform alias",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/os/linux/mod.rs",
        "pub mod fs;\npub mod net;\npub mod process;\npub mod raw;",
        "pub mod fs;\n#[cfg(not(target_os = \"trueos\"))]\npub mod net;\n#[cfg(not(target_os = \"trueos\"))]\npub mod process;\npub mod raw;",
        "Linux compatibility modules",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/random/mod.rs",
        "    target_os = \"trusty\" => {\n        mod trusty;\n        pub use trusty::fill_bytes;\n    }",
        "    target_os = \"trueos\" => {\n        mod trueos;\n        pub use trueos::fill_bytes;\n    }\n    target_os = \"trusty\" => {\n        mod trusty;\n        pub use trusty::fill_bytes;\n    }",
        "random backend selection",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/random/mod.rs",
        "        all(target_family = \"wasm\", target_os = \"unknown\"),\n        target_os = \"trueos\",\n        target_os = \"xous\",",
        "        all(target_family = \"wasm\", target_os = \"unknown\"),\n        target_os = \"xous\",",
        "unsupported random fallback exclusion",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/random/mod.rs",
        "#[cfg(not(any(\n    target_os = \"linux\",\n    target_os = \"trueos\",\n    target_os = \"android\",",
        "#[cfg(not(any(\n    target_os = \"linux\",\n    target_os = \"android\",",
        "generic HashMap random keys",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/args/unix.rs",
        "#[cfg(any(\n    target_os = \"linux\",\n    target_os = \"android\",",
        "#[cfg(any(\n    target_os = \"linux\",\n    target_os = \"trueos\",\n    target_os = \"android\",",
        "process arguments",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/paths/unix.rs",
        "#[cfg(any(\n    target_os = \"linux\",\n    target_os = \"cygwin\",",
        "#[cfg(any(\n    target_os = \"linux\",\n    target_os = \"trueos\",\n    target_os = \"cygwin\",",
        "current executable path",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/fs/unix.rs",
        "        target_os = \"l4re\",\n        target_os = \"linux\",\n        target_os = \"nto\",\n        target_os = \"qnx\",\n        target_os = \"redox\",",
        "        target_os = \"l4re\",\n        target_os = \"linux\",\n        target_os = \"trueos\",\n        target_os = \"nto\",\n        target_os = \"qnx\",\n        target_os = \"redox\",",
        "directory metadata",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/pal/unix/time.rs",
        "    pub fn now(clock: libc::clockid_t) -> Timespec {\n        use crate::mem::MaybeUninit;",
        r#"    pub fn now(clock: libc::clockid_t) -> Timespec {
        #[cfg(target_os = "trueos")]
        {
            unsafe extern "Rust" {
                fn trueos_platform_monotonic_nanos() -> u64;
                fn trueos_platform_unix_seconds() -> u64;
            }

            let nanos = if clock == libc::CLOCK_MONOTONIC {
                unsafe { trueos_platform_monotonic_nanos() }
            } else {
                unsafe { trueos_platform_unix_seconds() }.saturating_mul(NSEC_PER_SEC)
            };
            let secs = (nanos / NSEC_PER_SEC).min(i64::MAX as u64) as i64;
            let nsec = (nanos % NSEC_PER_SEC) as i64;
            return Timespec::new(secs, nsec).unwrap_or_else(|_| Timespec::zero());
        }

        use crate::mem::MaybeUninit;"#,
        "platform clock",
    )?;
    Ok(())
}

fn patch_trueos_file_lock_methods(source: &str) -> Result<String, String> {
    const METHODS: [&str; 6] = [
        "lock",
        "lock_shared",
        "try_lock",
        "try_lock_shared",
        "unlock",
        "truncate",
    ];
    let mut patched = source.to_owned();
    for pair in METHODS.windows(2) {
        let start_marker = format!("    pub fn {}(&self)", pair[0]);
        let end_marker = format!("    pub fn {}(&self", pair[1]);
        let start = patched
            .find(&start_marker)
            .ok_or_else(|| format!("missing std File::{} method", pair[0]))?;
        let end = patched[start..]
            .find(&end_marker)
            .map(|offset| start + offset)
            .ok_or_else(|| format!("missing std File::{} boundary", pair[1]))?;
        let method = &patched[start..end];
        let linux = "target_os = \"linux\",";
        if method.matches(linux).count() != 1 {
            return Err(format!("unexpected std File::{} platform cfg", pair[0]));
        }
        if method.contains("target_os = \"trueos\",") {
            continue;
        }
        let linux_start = start + method.find(linux).unwrap();
        let line_start = patched[..linux_start].rfind('\n').map_or(0, |i| i + 1);
        let indent = &patched[line_start..linux_start];
        if !indent.chars().all(|ch| ch == ' ') {
            return Err(format!("unexpected std File::{} cfg indentation", pair[0]));
        }
        let insert_at = linux_start + linux.len();
        patched.insert_str(insert_at, &format!("\n{indent}target_os = \"trueos\","));
    }
    Ok(patched)
}

fn ensure_rust_std_trueos_file_lock_methods(sysroot: &Path) -> Result<(), String> {
    let path = pinned_rust_src_path(sysroot, "std/src/sys/fs/unix.rs")?;
    let source = fs::read_to_string(&path)
        .map_err(|err| format!("failed to read Rust std source {}: {err}", path.display()))?;
    let patched = patch_trueos_file_lock_methods(&source)?;
    if patched != source {
        fs::write(&path, patched)
            .map_err(|err| format!("failed to patch Rust std source {}: {err}", path.display()))?;
        println!(
            "trueos-blueprint: restored rust-src TRUEOS file locks: {}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod trueos_file_lock_tests {
    use super::patch_trueos_file_lock_methods;

    fn fixture() -> String {
        let mut source = String::from("target_os = \"linux\",\n");
        for method in [
            "lock",
            "lock_shared",
            "try_lock",
            "try_lock_shared",
            "unlock",
        ] {
            source.push_str(&format!(
                "    pub fn {method}(&self) {{\n        cfg_select! {{\n            any(\n                target_os = \"linux\",\n            ) => {{}}\n        }}\n    }}\n"
            ));
        }
        source.push_str("    pub fn truncate(&self, size: u64) {}\n");
        source
    }

    #[test]
    fn enables_all_five_file_lock_methods_without_changing_other_cfgs() {
        let source = fixture();
        let patched = patch_trueos_file_lock_methods(&source).unwrap();
        assert_eq!(patched.matches("target_os = \"trueos\",").count(), 5);
        assert!(patched.starts_with("target_os = \"linux\",\n"));
        assert_eq!(patch_trueos_file_lock_methods(&patched).unwrap(), patched);
    }

    #[test]
    fn rejects_changed_std_lock_layout() {
        let source = fixture().replace(
            "target_os = \"linux\",\n            ) => {}",
            "target_os = \"freebsd\",\n            ) => {}",
        );
        assert!(patch_trueos_file_lock_methods(&source).is_err());
    }
}

fn ensure_rust_src_libc_lock_matches_overlay(
    sysroot: &Path,
    source_overlay: &[CratePatch],
    cargo_target_dir: &Path,
) -> Result<(), String> {
    let Some(libc_patch) = source_overlay.iter().find(|patch| patch.name == "libc") else {
        return Ok(());
    };
    let Some(overlay_version) = package_version(&libc_patch.path.join("Cargo.toml"))? else {
        return Err(format!(
            "failed to read patched libc version from {}",
            libc_patch.path.display()
        ));
    };

    let rust_src_lock = pinned_rust_src_path(sysroot, "Cargo.lock")?;
    let locked = lock_packages(&rust_src_lock)?;
    let locked_version = locked
        .iter()
        .find(|package| package.name == "libc")
        .map(|package| package.version.as_str());
    if locked_version == Some(overlay_version.as_str()) {
        return Ok(());
    }

    let rust_src_library = rust_src_lock.parent().ok_or_else(|| {
        format!(
            "bad nightly rust-src Cargo.lock path: {}",
            rust_src_lock.display()
        )
    })?;
    println!(
        "trueos-blueprint: rust-src libc lock {} -> {} for TRUEOS build-std",
        locked_version.unwrap_or("missing"),
        overlay_version
    );

    let mut update = toolchain::cargo_command();
    update
        .current_dir(rust_src_library)
        .arg("update")
        .arg("-p")
        .arg(match locked_version {
            Some(version) => format!("libc@{version}"),
            None => String::from("libc"),
        })
        .arg("--precise")
        .arg(&overlay_version)
        // Rust's Cargo.lock must resolve to the exact libc source that the
        // subsequent build-std invocation patches in.  Without this, a fresh
        // registry index can select a newer libc release despite --precise,
        // leaving the lockfile and the TRUEOS overlay out of sync.
        .arg("--config")
        .arg(format!(
            "patch.crates-io.libc.path={}",
            toml_string(&libc_patch.path.to_string_lossy())
        ));
    run_cargo_command(&mut update, "rust-src libc lock update")?;

    let updated = lock_packages(&rust_src_lock)?;
    if !updated
        .iter()
        .any(|package| package.name == "libc" && package.version == overlay_version)
    {
        return Err(format!(
            "rust-src libc lock update did not select patched version {} in {}",
            overlay_version,
            rust_src_lock.display()
        ));
    }

    if cargo_target_dir.exists() {
        fs::remove_dir_all(cargo_target_dir).map_err(|err| {
            format!(
                "failed to invalidate TRUEOS build-std cache {}: {err}",
                cargo_target_dir.display()
            )
        })?;
    }
    fs::create_dir_all(cargo_target_dir).map_err(io_string)?;
    println!(
        "trueos-blueprint: invalidated TRUEOS build-std cache after libc repin: {}",
        cargo_target_dir.display()
    );
    Ok(())
}

fn ensure_rust_std_trueos_hash_random(sysroot: &Path) -> Result<(), String> {
    let random_rs = pinned_rust_src_path(sysroot, "std/src/hash/random.rs")?;
    let source = fs::read_to_string(&random_rs).map_err(|err| {
        format!(
            "failed to read Rust std hash random source {}; install rust-src or check permissions: {err}",
            random_rs.display()
        )
    })?;
    if source.contains("TRUEOS_HASH_RANDOM_COUNTER") {
        return Ok(());
    }

    let needle = r#"        thread_local!(static KEYS: Cell<(u64, u64)> = {
            Cell::new(hashmap_random_keys())
        });

        KEYS.with(|keys| {
            let (k0, k1) = keys.get();
            keys.set((k0.wrapping_add(1), k1));
            RandomState { k0, k1 }
        })"#;
    let replacement = r#"        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        {
            use crate::sync::atomic::{AtomicU64, Ordering};

            static TRUEOS_HASH_RANDOM_COUNTER: AtomicU64 = AtomicU64::new(0);

            let seed = TRUEOS_HASH_RANDOM_COUNTER.fetch_add(1, Ordering::Relaxed);
            let (mut k0, mut k1) = hashmap_random_keys();
            k0 = k0.wrapping_add(seed);
            k1 = k1.wrapping_add(seed.rotate_left(32));
            RandomState { k0, k1 }
        }

        #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
        {
            thread_local!(static KEYS: Cell<(u64, u64)> = {
                Cell::new(hashmap_random_keys())
            });

            KEYS.with(|keys| {
                let (k0, k1) = keys.get();
                keys.set((k0.wrapping_add(1), k1));
                RandomState { k0, k1 }
            })
        }"#;
    if !source.contains(needle) {
        return Err(format!(
            "failed to patch {}; missing std hash RandomState thread-local marker",
            random_rs.display()
        ));
    }
    let patched = source.replace(needle, replacement);
    fs::write(&random_rs, patched).map_err(|err| {
        format!(
            "failed to patch Rust std hash random source {}: {err}",
            random_rs.display()
        )
    })?;
    println!(
        "trueos-blueprint: patched rust-src std HashMap RandomState for trueos: {}",
        random_rs.display()
    );
    Ok(())
}

fn ensure_rust_std_trueos_no_backtrace(sysroot: &Path) -> Result<(), String> {
    // The native target has no stack-symbolization provider. Reporting that
    // capability here also avoids reading RUST_BACKTRACE through Unix getenv.
    ensure_rust_src_replacement(
        sysroot,
        "std/src/panic.rs",
        "pub fn get_backtrace_style() -> Option<BacktraceStyle> {\n    if !cfg!(feature = \"backtrace\") {",
        "pub fn get_backtrace_style() -> Option<BacktraceStyle> {\n    if cfg!(any(target_os = \"trueos\", target_os = \"zkvm\")) || !cfg!(feature = \"backtrace\") {",
        "native backtrace capability",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/backtrace.rs",
        r#"    pub(crate) fn print(&mut self, w: &mut dyn Write, format: PrintFmt) -> io::Result<()> {
        // There are issues currently linking libbacktrace into tests, and in"#,
        r#"    pub(crate) fn print(&mut self, w: &mut dyn Write, format: PrintFmt) -> io::Result<()> {
        #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
        {
            let _ = (w, format);
            return Ok(());
        }

        #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
        {
        // There are issues currently linking libbacktrace into tests, and in"#,
        "panic backtrace exclusion start",
    )?;
    ensure_rust_src_replacement(
        sysroot,
        "std/src/sys/backtrace.rs",
        r#"        write!(w, "{}", DisplayBacktrace { format })
    }
}

/// # Safety"#,
        r#"        write!(w, "{}", DisplayBacktrace { format })
        }
    }
}

/// # Safety"#,
        "panic backtrace exclusion end",
    )
}

fn find_vendor_dir(app_dir: &Path, name: &str) -> Option<PathBuf> {
    find_blueprint_vendor_dir(app_dir, name)
}

fn find_trueos_kernel_vendor_dir(app_dir: &Path, name: &str) -> Option<PathBuf> {
    let kernel_manifest = trueos_kernel_manifest(app_dir)?;
    let candidate = kernel_manifest.parent()?.join("vendor").join(name);
    candidate.is_dir().then_some(candidate)
}

// These crates are owned by the sibling repositories. Missing sources are an
// error; do not substitute a Blueprint-local or registry copy.
const SHARED_VENDOR_PATHS: &[(&str, &str)] = &[
    (
        "crossbeam-utils-0.8.21",
        "../TRUEOS/vendor/crossbeam-utils-0.8.21",
    ),
    (
        "crossterm-0.29.0-trueos",
        "../TRUEOS-Buildins/vendor/crossterm-0.29.0-trueos",
    ),
    ("getrandom-0.4.3", "../TRUEOS/vendor/getrandom-0.4.3"),
    ("http-1.4.0", "../TRUEOS/vendor/http-1.4.0"),
    ("http-body-1.0.1", "../TRUEOS/vendor/http-body-1.0.1"),
    (
        "http-body-util-0.1.3",
        "../TRUEOS-Buildins/vendor/http-body-util-0.1.3",
    ),
    ("httpdate-1.0.3", "../TRUEOS/vendor/httpdate-1.0.3"),
    ("hyper-1.10.0", "../TRUEOS/vendor/hyper-1.10.0"),
    (
        "hyper-rustls-0.27.9",
        "../TRUEOS-Buildins/vendor/hyper-rustls-0.27.9",
    ),
    (
        "hyper-util-0.1.20",
        "../TRUEOS-Buildins/vendor/hyper-util-0.1.20",
    ),
    ("lazy_static-1.5.0", "../TRUEOS/vendor/lazy_static-1.5.0"),
    ("libc-0.2.186", "../TRUEOS-Buildins/vendor/libc-0.2.186"),
    ("mio-1.2.0", "../TRUEOS/vendor/mio-1.2.0"),
    (
        "parking_lot_core-0.9.12",
        "../TRUEOS-Buildins/vendor/parking_lot_core-0.9.12",
    ),
    (
        "raw-window-handle",
        "../TRUEOS-Buildins/vendor/raw-window-handle",
    ),
    ("reqwest-0.13.3", "../TRUEOS-Buildins/vendor/reqwest-0.13.3"),
    ("ring-0.17.14", "../TRUEOS/vendor/ring-0.17.14"),
    (
        "russh-cryptovec-0.62.0",
        "../TRUEOS-Buildins/vendor/russh-cryptovec-0.62.0",
    ),
    (
        "rustix-1.1.4-trueos",
        "../TRUEOS-Buildins/vendor/rustix-1.1.4-trueos",
    ),
    (
        "rustls-rustcrypto-0.0.2-alpha",
        "../TRUEOS/vendor/rustls-rustcrypto-0.0.2-alpha",
    ),
    (
        "signal-hook-mio-0.2.5-trueos",
        "../TRUEOS-Buildins/vendor/signal-hook-mio-0.2.5-trueos",
    ),
    ("socket2-0.6.3", "../TRUEOS-Buildins/vendor/socket2-0.6.3"),
    (
        "symphonia-codec-aac-0.5.5-trueos",
        "../TRUEOS/vendor/symphonia-codec-aac-0.5.5-trueos",
    ),
    (
        "symphonia-core-0.5.5-trueos",
        "../TRUEOS/vendor/symphonia-core-0.5.5-trueos",
    ),
    (
        "taffy-0.15.0-trueos",
        "../TRUEOS-Buildins/vendor/taffy-0.15.0-trueos",
    ),
    ("tokio-1.54.1", "../TRUEOS-Buildins/vendor/tokio-1.54.1"),
    (
        "tokio-rustls-0.26.4",
        "../TRUEOS-Buildins/vendor/tokio-rustls-0.26.4",
    ),
    ("tower-0.5.3", "../TRUEOS-Buildins/vendor/tower-0.5.3"),
    (
        "tower-http-0.6.9",
        "../TRUEOS-Buildins/vendor/tower-http-0.6.9",
    ),
    ("tracing-0.1.44", "../TRUEOS-Buildins/vendor/tracing-0.1.44"),
    (
        "tracing-attributes-0.1.31",
        "../TRUEOS-Buildins/vendor/tracing-attributes-0.1.31",
    ),
    (
        "tracing-core-0.1.36",
        "../TRUEOS-Buildins/vendor/tracing-core-0.1.36",
    ),
    ("want-0.3.1", "../TRUEOS/vendor/want-0.3.1"),
    ("winit", "../TRUEOS-Buildins/vendor/winit"),
];

fn blueprint_vendor_path(root: &Path, name: &str) -> PathBuf {
    match SHARED_VENDOR_PATHS
        .iter()
        .find(|(vendor, _)| *vendor == name)
    {
        Some((_, relative)) => root.join(relative),
        None => root.join("vendor").join(name),
    }
}

fn find_blueprint_vendor_dir(app_dir: &Path, name: &str) -> Option<PathBuf> {
    if SHARED_VENDOR_PATHS
        .iter()
        .any(|(vendor, _)| *vendor == name)
    {
        let root = blueprint_root(app_dir)
            .or_else(current_blueprint_root)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        // Return the pinned path even when absent so Cargo/staging fails on
        // that path instead of silently selecting another source.
        return Some(blueprint_vendor_path(&root, name));
    }
    for ancestor in app_dir.ancestors() {
        let candidate = ancestor.join("vendor").join(name);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    if let Some(root) = current_blueprint_root() {
        let candidate = root.join("vendor").join(name);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn source_overlay_patches(
    app_dir: &Path,
    manifest_path: &Path,
    work_dir: &Path,
    build_settings: &BuildSettings,
) -> Result<Vec<CratePatch>, String> {
    let mut out = Vec::new();

    if is_helix_app_dir(app_dir) {
        add_tracing_vendor_patches(app_dir, &mut out)?;
        return Ok(out);
    }

    ensure_overlay_registry_sources(app_dir, manifest_path, work_dir, build_settings.flavor)?;

    // Crossterm 0.28 consumers share the native 0.29 backend through a
    // compatibility overlay. Rustix 0.38 still uses its own staged overlay.
    let uses_crossterm = manifest_or_lock_requires_crossterm_overlays(app_dir, manifest_path)?;
    let uses_crossterm_0_28 =
        uses_crossterm && manifest_or_lock_requires_crossterm_0_28_overlay(app_dir, manifest_path)?;
    let uses_rustix =
        uses_crossterm || manifest_or_lock_mentions_crate(app_dir, manifest_path, "rustix")?;
    let uses_rustix_0_38 =
        uses_rustix && manifest_or_lock_requires_rustix_0_38_overlay(app_dir, manifest_path)?;
    // Tonic's `channel` transport feature pulls hyper-timeout transitively.
    // Select both overlays from the direct Tonic declaration so packages
    // without a local Cargo.lock still materialize the TRUEOS I/O types.
    let uses_tonic = manifest_or_lock_mentions_crate(app_dir, manifest_path, "tonic")?;
    let uses_png = manifest_or_lock_mentions_crate(app_dir, manifest_path, "png")?;
    let uses_zune_jpeg = manifest_or_lock_mentions_crate(app_dir, manifest_path, "zune-jpeg")?;

    add_blueprint_vendor_patches(app_dir, &mut out)?;
    if matches!(build_settings.flavor, BuildFlavor::TokioStd)
        && manifest_or_lock_mentions_crate(app_dir, manifest_path, "rtc")?
    {
        // The upstream RTC stack requires bytes 1.12 or newer. Resolve it
        // from the application's lockfile instead of pinning it to 1.11.
        out.retain(|patch| patch.name != "bytes");
        out.push(CratePatch::new(
            "rtc-shared",
            codex_native_webrtc_overlay::stage_rtc_shared(work_dir)?,
        ));
        if manifest_or_lock_mentions_crate(app_dir, manifest_path, "webrtc")? {
            out.push(CratePatch::alias(
                "quinn_udp_0_6",
                "quinn-udp",
                codex_native_webrtc_overlay::stage_quinn_udp(work_dir)?,
            ));
            out.push(CratePatch::new(
                "webrtc",
                codex_native_webrtc_overlay::stage_webrtc(work_dir)?,
            ));
        }
        if manifest_or_lock_mentions_crate(app_dir, manifest_path, "opusic-sys")? {
            out.push(CratePatch::new(
                "opusic-sys",
                codex_native_webrtc_overlay::stage_opus(work_dir)?,
            ));
        }
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        if !packages
            .iter()
            .any(|package| package.name == "terminal_size" && package.version == "0.4.3")
        {
            return Err("Codex native terminal geometry requires terminal_size 0.4.3".into());
        }
        let source = find_cargo_registry_crate("terminal_size-0.4.3")
            .ok_or("missing pinned terminal_size 0.4.3 source for native geometry")?;
        out.retain(|patch| patch.name != "terminal_size");
        out.push(CratePatch::new(
            "terminal_size",
            codex_native_terminal_overlay::stage(work_dir, &source)?,
        ));
        if !packages
            .iter()
            .any(|package| package.name == "which" && package.version == "8.0.0")
        {
            return Err("Codex native executable provider requires which 8.0.0".into());
        }
        let source = find_cargo_registry_crate("which-8.0.0")
            .ok_or("missing pinned which 8.0.0 source for native executable discovery")?;
        out.retain(|patch| patch.name != "which");
        out.push(CratePatch::new(
            "which",
            codex_native_executable_overlay::stage(work_dir, &source)?,
        ));
        for (name, version) in [
            ("tempfile", "3.27.0"),
            ("fd-lock", "4.0.4"),
            ("same-file", "1.0.6"),
        ] {
            let selected: Vec<_> = packages
                .iter()
                .filter(|package| package.name == name)
                .collect();
            if selected.len() != 1 || selected[0].version != version {
                return Err(format!(
                    "Codex native file overlay requires exactly {name} {version} in Cargo.lock"
                ));
            }
            let source =
                find_cargo_registry_crate(&format!("{name}-{version}")).ok_or_else(|| {
                    format!("missing pinned {name} {version} source for Codex native files")
                })?;
            let staged = match name {
                "tempfile" => native_file_overlays::stage_tempfile(work_dir, &source)?,
                "fd-lock" => native_file_overlays::stage_fd_lock(work_dir, &source)?,
                "same-file" => native_file_overlays::stage_same_file(work_dir, &source)?,
                _ => unreachable!(),
            };
            out.retain(|patch| patch.name != name);
            out.push(CratePatch::new(name, staged));
        }
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        for (name, version) in [("dirs-sys", "0.5.0"), ("gix-config-value", "0.21.0")] {
            let selected: Vec<_> = packages
                .iter()
                .filter(|package| package.name == name)
                .collect();
            if selected.len() != 1 || selected[0].version != version {
                return Err(format!(
                    "Codex native home provider requires exactly {name} {version} in Cargo.lock"
                ));
            }
            let source =
                find_cargo_registry_crate(&format!("{name}-{version}")).ok_or_else(|| {
                    format!("missing pinned {name} {version} source for native home provider")
                })?;
            let staged = match name {
                "dirs-sys" => native_identity_overlay::stage_dirs_sys(work_dir, &source)?,
                "gix-config-value" => {
                    native_identity_overlay::stage_gix_config_value(work_dir, &source)?
                }
                _ => unreachable!(),
            };
            out.retain(|patch| patch.name != name);
            out.push(CratePatch::new(name, staged));
        }
    }
    if package_name(manifest_path)? == "codex-cli"
        && manifest_or_lock_mentions_crate(app_dir, manifest_path, "rama-tcp")?
    {
        let source = find_cargo_registry_crate("rama-tcp-0.3.0-alpha.4")
            .ok_or("missing pinned rama-tcp 0.3.0-alpha.4 source for Codex native networking")?;
        out.retain(|patch| patch.name != "rama-tcp");
        out.push(CratePatch::new(
            "rama-tcp",
            rama_tcp_overlay::stage(work_dir, &source)?,
        ));
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        let ignore_packages: Vec<_> = packages
            .iter()
            .filter(|package| package.name == "ignore")
            .collect();
        let [ignore] = ignore_packages.as_slice() else {
            return Err(
                "Codex native file search requires exactly one ignore package in Cargo.lock".into(),
            );
        };
        let ignore_version = ignore.version.as_str();
        if !matches!(ignore_version, "0.4.25" | "0.4.30") {
            return Err(format!(
                "Codex native file search requires ignore 0.4.25 or 0.4.30, found {ignore_version}"
            ));
        }
        for (name, version, alias) in [
            ("rand", "0.8.6", "rand_0_8"),
            ("memmap2", "0.9.11", "memmap2"),
            ("walkdir", "2.5.0", "walkdir"),
            ("gix-sec", "0.16.0", "gix-sec"),
            ("gix-fs", "0.24.0", "gix-fs"),
            ("ignore", ignore_version, "ignore"),
            ("file-id", "0.2.3", "file-id"),
            ("gix-discover", "0.57.0", "gix-discover"),
            ("supports-color", "2.1.0", "supports-color"),
        ] {
            if !packages
                .iter()
                .any(|package| package.name == name && package.version == version)
            {
                return Err(format!(
                    "Codex native data provider requires {name} {version} in Cargo.lock"
                ));
            }
            let source = find_cargo_registry_crate(&format!("{name}-{version}"))
                .ok_or_else(|| format!("missing pinned native data source {name}-{version}"))?;
            let staged = match name {
                "rand" => codex_native_data_overlay::stage_rand(work_dir, &source)?,
                "memmap2" => codex_native_data_overlay::stage_memmap(work_dir, &source)?,
                "walkdir" => codex_native_data_overlay::stage_walkdir(work_dir, &source)?,
                "gix-sec" => codex_native_data_overlay::stage_gix_sec(
                    work_dir,
                    &source,
                    &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("api"),
                )?,
                "gix-fs" => codex_native_data_overlay::stage_gix_fs(work_dir, &source)?,
                "ignore" => {
                    codex_native_data_overlay::stage_ignore_version(work_dir, &source, version)?
                }
                "file-id" => codex_native_data_overlay::stage_file_id(work_dir, &source)?,
                "gix-discover" => codex_native_data_overlay::stage_gix_discover(work_dir, &source)?,
                "supports-color" => {
                    codex_native_data_overlay::stage_supports_color(work_dir, &source)?
                }
                _ => unreachable!(),
            };
            out.retain(|patch| patch.name != name);
            out.push(CratePatch::alias(alias, name, staged));
        }
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        for &(name, version) in codex_native_c_overlay::PROVIDERS {
            if !packages
                .iter()
                .any(|package| package.name == name && package.version == version)
            {
                return Err(format!(
                    "Codex native C provider requires {name} {version} in Cargo.lock"
                ));
            }
            let source = find_cargo_registry_crate(&format!("{name}-{version}"))
                .ok_or_else(|| format!("missing pinned native C source {name}-{version}"))?;
            let staged = codex_native_c_overlay::stage(work_dir, &source, name, version)?;
            out.retain(|patch| patch.name != name);
            out.push(CratePatch::new(name, staged));
        }
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        for &(name, version) in codex_native_archive_overlay::PROVIDERS {
            if !packages
                .iter()
                .any(|package| package.name == name && package.version == version)
            {
                return Err(format!(
                    "Codex native archive provider requires {name} {version} in Cargo.lock"
                ));
            }
            let source = find_cargo_registry_crate(&format!("{name}-{version}"))
                .ok_or_else(|| format!("missing pinned native archive source {name}-{version}"))?;
            let staged = codex_native_archive_overlay::stage(work_dir, &source, name, version)?;
            out.retain(|patch| patch.name != name);
            out.push(CratePatch::new(name, staged));
        }
    }
    if package_name(manifest_path)? == "codex-cli" {
        let packages = lock_packages(&app_lockfile(app_dir))?;
        if !packages
            .iter()
            .any(|package| package.name == "tiny_http" && package.version == "0.12.0")
        {
            return Err("Codex native synchronous HTTP requires tiny_http 0.12.0".into());
        }
        let source = find_cargo_registry_crate("tiny_http-0.12.0")
            .ok_or("missing pinned tiny_http 0.12.0 source")?;
        out.retain(|patch| patch.name != "tiny_http");
        out.push(CratePatch::new(
            "tiny_http",
            codex_native_sync_http_overlay::stage(work_dir, &source)?,
        ));
    }
    if matches!(build_settings.flavor, BuildFlavor::TokioStd) {
        add_shared_native_file_overlays(app_dir, work_dir, &mut out)?;
        if matches!(
            package_name(manifest_path)?.as_str(),
            "xerj-server" | "xerj-mcp"
        ) {
            for patch in xerj_native_dependency_overlays::patches(app_dir, work_dir, &out)? {
                out.retain(|existing| existing.name != patch.name);
                out.push(patch);
            }
            for patch in native_c_dependency_overlays::patches(app_dir, work_dir, &out)? {
                out.retain(|existing| existing.name != patch.name);
                out.push(patch);
            }
            for patch in native_sqlite_dependency_overlay::patches(app_dir, work_dir, &out)? {
                out.retain(|existing| existing.name != patch.name);
                out.push(patch);
            }
        }
    }
    // The full std runtime can compile older HTTP stacks directly. Keep an
    // external workspace's existing API versions consistent across its root
    // package and path dependencies instead of upgrading only the root.
    let legacy_http = legacy_std_http_versions(app_dir)?;
    for (name, version) in &legacy_http {
        let source_name = format!("{name}-{version}");
        let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
            format!("missing Cargo registry source for {source_name}; run `cargo fetch` for the app once")
        })?;
        let path = match name.as_str() {
            "axum" | "axum-core" => legacy_axum_overlay::stage(work_dir, &source)?,
            "tonic" => legacy_tonic_overlay::stage(work_dir, &source)?,
            "reqwest" => legacy_reqwest_overlay::stage(work_dir, &source)?,
            _ => unreachable!(),
        };
        out.retain(|patch| patch.name != *name);
        out.push(CratePatch::new(name, path));
    }
    if let Some(version) = std_openssl_registry_overlay_version(app_dir, build_settings.flavor)? {
        let source_name = format!("openssl-src-{version}");
        let source = find_crates_io_registry_crate(&source_name).ok_or_else(|| {
            format!(
                "missing crates.io source for {source_name}; run `cargo fetch` for the app once"
            )
        })?;
        let path = openssl_overlay::stage(work_dir, &source)?;
        out.retain(|patch| patch.name != "openssl-src");
        out.push(CratePatch::new("openssl-src", path));
    }
    if matches!(build_settings.flavor, BuildFlavor::TokioStd)
        && matches!(
            package_name(manifest_path)?.as_str(),
            "xerj-server" | "xerj-mcp" | "xerj-smoke"
        )
    {
        // Extend the legacy source stage last: it resets the same directory.
        for patch in native_openssl_overlay::patches(app_dir, work_dir, &out)? {
            out.retain(|existing| existing.name != patch.name);
            out.push(patch);
        }
    }
    // Keep the resident/Codex pin unless an app already locks a newer h2.
    // Compile that release against std instead of forcing a downgrade across
    // its dependers' declared requirements.
    let h2_versions = h2_registry_overlay_versions(app_dir)?;
    if !h2_versions.is_empty() {
        out.retain(|patch| patch.name != "h2");
        for (index, version) in h2_versions.iter().enumerate() {
            let path = stage_h2_trueos_overlay(work_dir, version)?;
            out.push(if index == 0 {
                CratePatch::new("h2", path)
            } else {
                CratePatch::alias(format!("h2_{}", version.replace('.', "_")), "h2", path)
            });
        }
    }
    if matches!(build_settings.flavor, BuildFlavor::ThinNoStd) {
        add_trueos_image_codec_vendor_patches(app_dir, &mut out, uses_png, uses_zune_jpeg);
    }

    let libc_path = find_blueprint_vendor_dir(app_dir, TRUEOS_LIBC_VENDOR_DIR).ok_or_else(|| {
        format!(
            "missing required TRUEOS libc source {TRUEOS_LIBC_VENDOR_DIR}; check TRUEOS-Buildins/vendor"
        )
    })?;
    out.retain(|patch| patch.name != "libc");
    out.push(CratePatch::new("libc", libc_path));

    if matches!(build_settings.flavor, BuildFlavor::TokioStd)
        && manifest_or_lock_mentions_crate(app_dir, manifest_path, "rama-http")?
    {
        out.retain(|patch| patch.name != "rama-http");
        out.push(CratePatch::new(
            "rama-http",
            stage_rama_http_trueos_overlay(work_dir)?,
        ));
    }

    if matches!(build_settings.flavor, BuildFlavor::TokioStd)
        && manifest_or_lock_mentions_crate(app_dir, manifest_path, "futures-timer")?
    {
        out.retain(|patch| patch.name != "futures-timer");
        out.push(CratePatch::new(
            "futures-timer",
            stage_futures_timer_trueos_overlay(work_dir)?,
        ));
    }

    if manifest_or_lock_mentions_crate(app_dir, manifest_path, "tokio-stream")? {
        out.retain(|patch| patch.name != "tokio-stream");
        out.push(CratePatch::new(
            "tokio-stream",
            stage_tokio_stream_trueos_overlay(work_dir)?,
        ));
    }

    if uses_tonic || manifest_or_lock_mentions_crate(app_dir, manifest_path, "hyper-timeout")? {
        out.retain(|patch| patch.name != "hyper-timeout");
        out.push(CratePatch::new(
            "hyper-timeout",
            stage_hyper_timeout_trueos_overlay(work_dir)?,
        ));
    }

    if uses_tonic && !legacy_http.contains_key("tonic") {
        out.retain(|patch| patch.name != "tonic");
        out.push(CratePatch::new(
            "tonic",
            stage_tonic_trueos_overlay(work_dir)?,
        ));
    }

    // The shared Hyper-util and Tower forks already carry the std/Tokio
    // adaptations. Use their pinned sources without staging a second patch.

    add_getrandom_source_overlays(app_dir, &mut out)?;

    if build_settings.source.uses_tokio_net
        || manifest_or_lock_mentions_crate(app_dir, manifest_path, "socket2")?
    {
        if matches!(build_settings.flavor, BuildFlavor::TokioStd) {
            let codex = package_name(manifest_path)? == "codex-cli";
            let packages = if codex {
                lock_packages(&app_lockfile(app_dir))?
            } else {
                Vec::new()
            };
            for version in ["0.5.10", "0.6.3"] {
                if codex
                    && !packages
                        .iter()
                        .any(|package| package.name == "socket2" && package.version == version)
                {
                    return Err(format!("Codex native Socket2 requires pinned {version}"));
                }
                let source = if version == "0.6.3" {
                    blueprint_vendor_path(
                        &current_blueprint_root().ok_or("missing Blueprint SDK root")?,
                        "socket2-0.6.3",
                    )
                } else {
                    find_cargo_registry_crate("socket2-0.5.10")
                        .ok_or("missing pinned socket2 0.5.10")?
                };
                let staged = codex_native_socket_overlay::stage_socket2(work_dir, &source)?;
                if version == "0.6.3" {
                    out.retain(|patch| patch.key != "socket2");
                    out.push(CratePatch::new("socket2", staged));
                } else {
                    out.retain(|patch| patch.key != "socket2_0_5");
                    out.push(CratePatch::alias("socket2_0_5", "socket2", staged));
                }
            }
            if codex {
                let source = find_cargo_registry_crate("rama-udp-0.3.0-alpha.4")
                    .ok_or("missing pinned rama-udp 0.3.0-alpha.4")?;
                out.retain(|patch| patch.name != "rama-udp");
                out.push(CratePatch::new(
                    "rama-udp",
                    codex_native_socket_overlay::stage_rama_udp(work_dir, &source)?,
                ));
                let source = find_cargo_registry_crate("rama-unix-0.3.0-alpha.4")
                    .ok_or("missing pinned rama-unix 0.3.0-alpha.4")?;
                out.retain(|patch| patch.name != "rama-unix");
                out.push(CratePatch::new(
                    "rama-unix",
                    codex_native_socket_overlay::stage_rama_unix(work_dir, &source)?,
                ));
            }
        } else {
            let socket2_0_5 = stage_socket2_trueos_overlay(work_dir, "0.5.10")?;
            out.push(CratePatch::alias("socket2_0_5", "socket2", socket2_0_5));
            let source = blueprint_vendor_path(
                &current_blueprint_root().ok_or("missing Blueprint SDK root")?,
                "socket2-0.6.3",
            );
            if source.is_dir() {
                let staged = codex_native_socket_overlay::stage_socket2(work_dir, &source)?;
                out.retain(|patch| patch.key != "socket2");
                out.push(CratePatch::new("socket2", staged));
            }
        }
    }

    if manifest_or_lock_mentions_crate(app_dir, manifest_path, "ctrlc")? {
        let path = stage_ctrlc_trueos_overlay(work_dir)?;
        out.retain(|patch| patch.name != "ctrlc");
        out.push(CratePatch::new("ctrlc", path));
    }

    if manifest_or_lock_mentions_crate(app_dir, manifest_path, "argmax")? {
        let path = stage_argmax_trueos_overlay(work_dir)?;
        out.retain(|patch| patch.name != "argmax");
        out.push(CratePatch::new("argmax", path));
    }

    if uses_rustix_0_38 {
        let rustix_0_38 = stage_rustix_trueos_overlay(work_dir, "0.38.44")?;
        out.retain(|patch| patch.key != "rustix_0_38");
        out.push(CratePatch::alias("rustix_0_38", "rustix", rustix_0_38));
    }

    if uses_crossterm_0_28 {
        let crossterm_0_28 = stage_crossterm_0_28_overlay(work_dir)?;
        out.retain(|patch| patch.key != "crossterm_0_28");
        out.push(CratePatch::alias(
            "crossterm_0_28",
            "crossterm",
            crossterm_0_28,
        ));
    }

    add_manifest_source_patches(manifest_path, &mut out)?;
    add_tracing_vendor_patches(app_dir, &mut out)?;

    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

/// Preserve explicit source patches while still routing them through
/// the Blueprint packer's audited `--config patch.crates-io` mechanism.
///
/// Staged manifests deliberately have their patch section stripped. Without
/// materializing path patches here, an external engine workspace can compile
/// against one patched crate while a transitive dependency resolves a second,
/// nominally equal crates.io copy. Rust then treats their public types as
/// unrelated. Pinned Git patches are resolved from the original locked graph
/// and materialized as paths to Cargo's checkout of that exact commit.
/// Select the audited native File providers for any std Blueprint that uses
/// their pinned dependency versions. These providers are shared platform
/// support; restricting them to Codex leaves other native apps on Unix FDs.
fn add_shared_native_file_overlays(
    app_dir: &Path,
    work_dir: &Path,
    patches: &mut Vec<CratePatch>,
) -> Result<(), String> {
    type Stage = fn(&Path, &Path) -> Result<PathBuf, String>;
    let providers: &[(&str, &str, Stage)] = &[
        ("tempfile", "3.27.0", native_file_overlays::stage_tempfile),
        ("same-file", "1.0.6", native_file_overlays::stage_same_file),
        ("memmap2", "0.9.11", codex_native_data_overlay::stage_memmap),
        ("walkdir", "2.5.0", codex_native_data_overlay::stage_walkdir),
        ("dirs-sys", "0.5.0", native_identity_overlay::stage_dirs_sys),
        ("zip", "9.1.3", xerj_native_dependency_overlays::stage_zip),
    ];
    let packages = lock_packages(&app_lockfile(app_dir))?;
    for &(name, version, stage) in providers {
        if patches.iter().any(|patch| patch.name == name)
            || !packages.iter().any(|package| {
                package.name == name
                    && package.version == version
                    && package
                        .source
                        .as_deref()
                        .is_some_and(|source| source.starts_with("registry+"))
            })
        {
            continue;
        }
        let source = find_cargo_registry_crate(&format!("{name}-{version}"))
            .ok_or_else(|| format!("missing pinned native File source {name}-{version}"))?;
        patches.push(CratePatch::new(name, stage(work_dir, &source)?));
    }
    Ok(())
}

fn add_manifest_source_patches(
    manifest_path: &Path,
    patches: &mut Vec<CratePatch>,
) -> Result<(), String> {
    let manifest_dir = manifest_path.parent().unwrap_or(manifest_path);
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_patch = false;
    let mut metadata = None;
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_patch = trimmed == "[patch.crates-io]";
            continue;
        }
        if !in_patch || trimmed.is_empty() {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        let resolved = if let Some(dependency_path) = inline_table_path(value) {
            let dependency_path = PathBuf::from(dependency_path);
            if dependency_path.is_absolute() {
                dependency_path
            } else {
                manifest_dir.join(dependency_path)
            }
        } else if let Some(git) = inline_table_string(value, "git") {
            let rev = pinned_git_patch_revision(key, value)?;
            if metadata.is_none() {
                metadata = Some(cargo_metadata(manifest_dir, manifest_path)?);
            }
            let package = inline_table_string(value, "package").unwrap_or_else(|| key.to_owned());
            pinned_git_patch_path(metadata.as_ref().unwrap(), &package, &git, &rev)?
        } else {
            continue;
        };
        let canonical = fs::canonicalize(&resolved).map_err(|error| {
            format!(
                "failed to resolve source patch `{key}` at {}: {error}",
                resolved.display()
            )
        })?;
        let package = package_name(&canonical.join("Cargo.toml"))?;
        // Cargo permits differently keyed patches for distinct versions of
        // one package. Replacing by package name silently discards the first
        // version when a later alias is materialized.
        patches.retain(|patch| patch.key != key);
        patches.push(if package == key {
            CratePatch::new(key, canonical)
        } else {
            CratePatch::alias(key, package, canonical)
        });
    }
    Ok(())
}

#[cfg(test)]
mod manifest_patch_alias_tests {
    use super::*;

    #[test]
    fn resident_tracing_pins_replace_application_aliases() {
        let app = PathBuf::from("/tmp/nonexistent-tracing-app");
        let mut patches = vec![CratePatch::alias("app_core", "tracing-core", app.clone())];
        add_tracing_vendor_patches(&app, &mut patches).unwrap();
        add_tracing_vendor_patches(&app, &mut patches).unwrap();
        assert_eq!(patches.len(), TRACING_VENDOR_PATCHES.len());
        for (name, directory) in TRACING_VENDOR_PATCHES {
            let patch = patches.iter().find(|patch| patch.name == *name).unwrap();
            assert_eq!(patch.key, *name);
            assert!(patch.path.ends_with(directory));
            assert!(patch.path.join("Cargo.toml").is_file());
        }
    }

    #[test]
    fn different_versions_of_one_package_keep_both_patch_aliases() {
        let dir = env::temp_dir().join(format!(
            "trueos-patch-aliases-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (name, version) in [("older", "0.1.0"), ("newer", "0.2.0")] {
            fs::create_dir_all(dir.join(name)).unwrap();
            fs::write(
                dir.join(name).join("Cargo.toml"),
                format!("[package]\nname=\"example\"\nversion=\"{version}\"\n"),
            )
            .unwrap();
        }
        let manifest = dir.join("Cargo.toml");
        fs::write(
            &manifest,
            "[patch.crates-io]\nexample_old = { package = \"example\", path = \"older\" }\nexample = { path = \"newer\" }\n",
        )
        .unwrap();
        let mut patches = Vec::new();
        add_manifest_source_patches(&manifest, &mut patches).unwrap();
        assert_eq!(patches.len(), 2);
        assert_eq!(patches[0].key, "example_old");
        assert_eq!(patches[1].key, "example");
        // Reapplying a manifest replaces the same keys without multiplying them.
        add_manifest_source_patches(&manifest, &mut patches).unwrap();
        assert_eq!(patches.len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}

fn pinned_git_patch_revision(key: &str, value: &str) -> Result<String, String> {
    let rev = inline_table_string(value, "rev").unwrap_or_default();
    if rev.len() != 40
        || !rev.bytes().all(|byte| byte.is_ascii_hexdigit())
        || inline_table_string(value, "branch").is_some()
        || inline_table_string(value, "tag").is_some()
    {
        return Err(format!(
            "Git patch `{key}` must use a full 40-digit commit rev, without branch or tag"
        ));
    }
    Ok(rev.to_ascii_lowercase())
}

fn pinned_git_patch_path(
    metadata: &CargoMetadata,
    package: &str,
    git: &str,
    rev: &str,
) -> Result<PathBuf, String> {
    let expected = format!("git+{git}?rev={rev}#{rev}");
    let mut matches = metadata.packages.iter().filter(|candidate| {
        candidate.name == package && candidate.source.as_deref() == Some(expected.as_str())
    });
    let candidate = matches.next().ok_or_else(|| {
        format!("Git patch `{package}` is absent from the locked graph at {expected}")
    })?;
    if matches.next().is_some() {
        return Err(format!(
            "Git patch `{package}` has multiple packages at {expected}"
        ));
    }
    candidate
        .manifest_path
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("Git patch `{package}` has no checkout directory in cargo metadata"))
}

fn add_blueprint_vendor_patches(
    app_dir: &Path,
    patches: &mut Vec<CratePatch>,
) -> Result<(), String> {
    for (name, vendor_dir) in BLUEPRINT_VENDOR_PATCHES {
        let Some(path) = find_blueprint_vendor_dir(app_dir, vendor_dir) else {
            continue;
        };
        if !path.join("Cargo.toml").is_file() {
            return Err(format!(
                "missing required vendor crate {name}: {}",
                path.display()
            ));
        }
        patches.retain(|patch| patch.name != *name && patch.key != *name);
        patches.push(CratePatch::new(*name, path));
    }
    Ok(())
}

fn add_tracing_vendor_patches(
    _app_dir: &Path,
    patches: &mut Vec<CratePatch>,
) -> Result<(), String> {
    for (name, vendor_dir) in TRACING_VENDOR_PATCHES {
        let path = current_blueprint_root()
            .or_else(|| blueprint_root_from_ancestors(Path::new(env!("CARGO_MANIFEST_DIR"))))
            .map(|root| blueprint_vendor_path(&root, vendor_dir))
            .filter(|path| path.is_dir())
            .ok_or_else(|| {
            format!("missing required resident logging crate {vendor_dir}; check its pinned vendor source")
        })?;
        patches.retain(|patch| patch.name != *name && patch.key != *name);
        patches.push(CratePatch::new(*name, path));
    }
    Ok(())
}

fn add_trueos_image_codec_vendor_patches(
    app_dir: &Path,
    patches: &mut Vec<CratePatch>,
    uses_png: bool,
    uses_zune_jpeg: bool,
) {
    for (name, vendor_dir) in TRUEOS_IMAGE_CODEC_VENDOR_PATCHES {
        let selected = match *name {
            "crc32fast" | "fdeflate" | "png" | "simd-adler32" => uses_png,
            "zune-core" | "zune-jpeg" => uses_zune_jpeg,
            _ => false,
        };
        if !selected {
            continue;
        }
        let Some(path) = find_trueos_kernel_vendor_dir(app_dir, vendor_dir) else {
            continue;
        };
        patches.retain(|patch| patch.name != *name && patch.key != *name);
        patches.push(CratePatch::new(*name, path));
    }
}

fn add_getrandom_source_overlays(
    app_dir: &Path,
    patches: &mut Vec<CratePatch>,
) -> Result<(), String> {
    patches.retain(|patch| patch.name != "getrandom");
    for (key, vendor_dir) in [
        ("getrandom", "getrandom-0.2.17"),
        ("getrandom_03", "getrandom-0.3.4"),
        ("getrandom_04", "getrandom-0.4.3"),
    ] {
        let Some(path) = find_vendor_dir(app_dir, vendor_dir) else {
            continue;
        };
        if !path.join("Cargo.toml").is_file() {
            return Err(format!(
                "missing required getrandom source: {}",
                path.display()
            ));
        }
        patches.push(if key == "getrandom" {
            CratePatch::new("getrandom", path)
        } else {
            CratePatch::alias(key, "getrandom", path)
        });
    }
    Ok(())
}

fn manifest_or_lock_mentions_crate(
    app_dir: &Path,
    manifest_path: &Path,
    crate_name: &str,
) -> Result<bool, String> {
    let needle = format!("{crate_name}");
    let manifest = fs::read_to_string(manifest_path).map_err(io_string)?;
    if manifest.lines().any(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with(&needle)
    }) {
        return Ok(true);
    }

    // Workspace members share the nearest ancestor lockfile. Looking only in
    // the member directory misses transitive platform overlays (e.g. Codex CLI).
    let Some(lock_path) = app_dir
        .ancestors()
        .map(|ancestor| ancestor.join("Cargo.lock"))
        .find(|path| path.is_file())
    else {
        return Ok(false);
    };
    let lock = fs::read_to_string(lock_path).map_err(io_string)?;
    Ok(lock
        .lines()
        .any(|line| line.trim() == format!("name = \"{crate_name}\"")))
}

fn manifest_or_lock_requires_crossterm_overlays(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<bool, String> {
    if manifest_or_lock_mentions_crate(app_dir, manifest_path, "crossterm")? {
        return Ok(true);
    }

    let manifest = fs::read_to_string(manifest_path).map_err(io_string)?;
    Ok(manifest.lines().any(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .split(['\'', '"'])
            .any(|value| value == "crossterm" || value.ends_with("/crossterm"))
    }))
}

fn manifest_or_lock_requires_crossterm_0_28_overlay(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<bool, String> {
    let lock_path = app_dir.join("Cargo.lock");
    if lock_path.is_file() {
        let packages = lock_packages(&lock_path)?;
        let crossterm_versions = packages
            .iter()
            .filter(|package| package.name == "crossterm")
            .map(|package| package.version.as_str())
            .collect::<Vec<_>>();
        if !crossterm_versions.is_empty() {
            return Ok(crossterm_versions
                .iter()
                .any(|version| version.starts_with("0.28.")));
        }
    }

    let manifest = fs::read_to_string(manifest_path).map_err(io_string)?;
    let direct_crossterm = manifest.lines().find(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with("crossterm")
    });
    Ok(!direct_crossterm.is_some_and(|line| line.contains("0.29")))
}

fn manifest_or_lock_requires_rustix_0_38_overlay(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<bool, String> {
    let lock_path = app_dir.join("Cargo.lock");
    if lock_path.is_file() {
        let packages = lock_packages(&lock_path)?;
        let rustix_versions = packages
            .iter()
            .filter(|package| package.name == "rustix")
            .map(|package| package.version.as_str())
            .collect::<Vec<_>>();
        if !rustix_versions.is_empty() {
            return Ok(rustix_versions
                .iter()
                .any(|version| version.starts_with("0.38.")));
        }
    }

    let manifest = fs::read_to_string(manifest_path).map_err(io_string)?;
    let direct_rustix = manifest.lines().find(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with("rustix")
    });
    Ok(!direct_rustix.is_some_and(|line| line.contains("1.")))
}

fn h2_registry_overlay_versions(app_dir: &Path) -> Result<Vec<String>, String> {
    let lock_path = app_lockfile(app_dir);
    if !lock_path.is_file() {
        return Ok(Vec::new());
    }
    let mut versions = BTreeSet::new();
    for package in lock_packages(&lock_path)? {
        if package.name == "h2"
            && package.source.as_deref()
                == Some("registry+https://github.com/rust-lang/crates.io-index")
        {
            let version = SimpleVersion::parse(&package.version)?;
            if version.major == 0 && version.minor == 4 && version.patch > 14 {
                versions.insert(package.version);
            }
        }
    }
    Ok(versions.into_iter().collect())
}

/// Adapt only the audited upstream OpenSSL release selected by this app.
/// Multiple versions or sources remain the caller's graph, never a guessed
/// crates.io replacement of a private, Git, or path fork.
fn std_openssl_registry_overlay_version(
    app_dir: &Path,
    flavor: BuildFlavor,
) -> Result<Option<&'static str>, String> {
    if !matches!(flavor, BuildFlavor::TokioStd) {
        return Ok(None);
    }
    let lock_path = app_lockfile(app_dir);
    if !lock_path.is_file() {
        return Ok(None);
    }
    let packages = lock_packages(&lock_path)?;
    let candidates: Vec<_> = packages
        .iter()
        .filter(|package| package.name == "openssl-src")
        .collect();
    Ok(match candidates.as_slice() {
        [package]
            if package.version == TRUEOS_OPENSSL_SRC_VERSION
                && package.source.as_deref()
                    == Some("registry+https://github.com/rust-lang/crates.io-index") =>
        {
            Some(TRUEOS_OPENSSL_SRC_VERSION)
        }
        _ => None,
    })
}

fn legacy_std_http_versions(app_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let lock_path = app_lockfile(app_dir);
    if !lock_path.is_file() {
        return Ok(BTreeMap::new());
    }
    let packages = lock_packages(&lock_path)?;
    let mut selected = BTreeMap::new();
    for (name, supported) in [
        ("axum", "0.7.9"),
        ("axum-core", "0.4.5"),
        ("reqwest", "0.12.28"),
        ("tonic", "0.12.3"),
    ] {
        let candidates: Vec<_> = packages
            .iter()
            .filter(|package| {
                package.name == name
                    && package.version == supported
                    && package.source.as_deref()
                        == Some("registry+https://github.com/rust-lang/crates.io-index")
            })
            .collect();
        if candidates.len() == 1 {
            selected.insert(name.to_owned(), supported.to_owned());
        }
    }
    Ok(selected)
}

fn stage_h2_trueos_overlay(work_dir: &Path, version: &str) -> Result<PathBuf, String> {
    let source_name = format!("h2-{version}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir.join("source-overlay-crates").join(source_name);
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    Ok(staged)
}

fn stage_rama_http_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    let source_name = "rama-http-0.3.0-alpha.4";
    let source = find_cargo_registry_crate(source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir.join("source-overlay-crates").join(source_name);
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    let path = staged.join("src/service/fs/serve_dir/open_file.rs");
    replace_file_text(&path, "    fs::Metadata,\n", "")?;
    replace_file_text(
        &path,
        "use tokio::io::AsyncRead;",
        "#[cfg(any(target_os = \"trueos\", target_os = \"zkvm\"))]\nuse tokio::fs::Metadata;\n#[cfg(not(any(target_os = \"trueos\", target_os = \"zkvm\")))]\nuse std::fs::Metadata;\nuse tokio::io::AsyncRead;",
    )?;
    Ok(staged)
}

fn stage_ctrlc_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const CTRL_C_VERSION: &str = "3.4.4";
    let source_name = format!("ctrlc-{CTRL_C_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join(source_name.as_str());
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_ctrlc_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_argmax_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const ARGMAX_VERSION: &str = "0.4.0";
    let source_name = format!("argmax-{ARGMAX_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join(source_name.as_str());
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_argmax_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_rustix_trueos_overlay(work_dir: &Path, version: &str) -> Result<PathBuf, String> {
    let source_name = format!("rustix-{version}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join(format!("rustix-{version}-trueos"));
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_rustix_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_socket2_trueos_overlay(work_dir: &Path, version: &str) -> Result<PathBuf, String> {
    let source_name = format!("socket2-{version}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join(format!("socket2-{version}-trueos"));
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_socket2_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_futures_timer_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const FUTURES_TIMER_VERSION: &str = "3.0.4";
    let source_name = format!("futures-timer-{FUTURES_TIMER_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join("futures-timer-trueos");
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_futures_timer_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_crossterm_0_28_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    let staged = work_dir
        .join("source-overlay-crates")
        .join("crossterm-0.28.1-trueos");
    reset_dir(&staged)?;
    // Ratatui 0.29 still requests Crossterm 0.28. Use the same terminal
    // implementation and event state as direct Crossterm 0.29 callers.
    fs::write(
        staged.join("Cargo.toml"),
        include_str!("crossterm_0_28_overlay.toml"),
    )
    .map_err(io_string)?;
    fs::write(staged.join("lib.rs"), "pub use crossterm_trueos::*;\n").map_err(io_string)?;
    Ok(staged)
}

fn stage_tokio_stream_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const TOKIO_STREAM_VERSION: &str = "0.1.19";
    let source_name = format!("tokio-stream-{TOKIO_STREAM_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join("tokio-stream-trueos");
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_tokio_stream_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_hyper_timeout_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const HYPER_TIMEOUT_VERSION: &str = "0.5.2";
    let source_name = format!("hyper-timeout-{HYPER_TIMEOUT_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir
        .join("source-overlay-crates")
        .join("hyper-timeout-trueos");
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_hyper_timeout_trueos_overlay(&staged)?;
    Ok(staged)
}

fn stage_tonic_trueos_overlay(work_dir: &Path) -> Result<PathBuf, String> {
    const TONIC_VERSION: &str = "0.14.6";
    let source_name = format!("tonic-{TONIC_VERSION}");
    let source = find_cargo_registry_crate(&source_name).ok_or_else(|| {
        format!(
            "missing Cargo registry source for {source_name}; run `cargo fetch` for the app once"
        )
    })?;
    let staged = work_dir.join("source-overlay-crates").join("tonic-trueos");
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    patch_tonic_trueos_overlay(&staged)?;
    Ok(staged)
}

fn find_cargo_registry_crate(crate_dir_name: &str) -> Option<PathBuf> {
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    let registry_src = cargo_home.join("registry").join("src");
    let entries = fs::read_dir(registry_src).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(crate_dir_name);
        if candidate.join("Cargo.toml").is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_crates_io_registry_crate(crate_dir_name: &str) -> Option<PathBuf> {
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    find_crates_io_registry_crate_in(&cargo_home, crate_dir_name)
}

fn find_crates_io_registry_crate_in(cargo_home: &Path, crate_dir_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(cargo_home.join("registry/src")).ok()?;
    for entry in entries.flatten() {
        let registry = entry.file_name();
        let Some(registry) = registry.to_str() else {
            continue;
        };
        // Cargo uses the sparse registry host plus a hash; its older Git index
        // uses this fixed canonical crates.io cache identity.
        if !registry.starts_with("index.crates.io-") && registry != "github.com-1ecc6299db9ec823" {
            continue;
        }
        let candidate = entry.path().join(crate_dir_name);
        if candidate.join("Cargo.toml").is_file() {
            return Some(candidate);
        }
    }
    None
}

fn ensure_overlay_registry_sources(
    app_dir: &Path,
    manifest_path: &Path,
    work_dir: &Path,
    flavor: BuildFlavor,
) -> Result<(), String> {
    let uses_crossterm = manifest_or_lock_requires_crossterm_overlays(app_dir, manifest_path)?;
    let uses_rustix =
        uses_crossterm || manifest_or_lock_mentions_crate(app_dir, manifest_path, "rustix")?;
    let uses_rustix_0_38 =
        uses_rustix && manifest_or_lock_requires_rustix_0_38_overlay(app_dir, manifest_path)?;
    let uses_tonic = manifest_or_lock_mentions_crate(app_dir, manifest_path, "tonic")?;
    let registry_overlays = [
        ("argmax", "0.4.0", "argmax-0.4.0"),
        ("ctrlc", "3.4.4", "ctrlc-3.4.4"),
        ("futures-timer", "3.0.4", "futures-timer-3.0.4"),
        ("hyper-timeout", "0.5.2", "hyper-timeout-0.5.2"),
        ("rama-http", "0.3.0-alpha.4", "rama-http-0.3.0-alpha.4"),
        ("rustix", "0.38.44", "rustix-0.38.44"),
        ("socket2", "0.5.10", "socket2-0.5.10"),
        ("tokio-stream", "0.1.19", "tokio-stream-0.1.19"),
        ("tonic", "0.14.6", "tonic-0.14.6"),
    ];
    let mut missing = Vec::new();
    for (crate_name, version, source_dir) in registry_overlays {
        let required_by_crossterm = uses_rustix_0_38 && crate_name == "rustix";
        let required_by_tonic = uses_tonic && crate_name == "hyper-timeout";
        if find_cargo_registry_crate(source_dir).is_none()
            && (required_by_crossterm
                || required_by_tonic
                || manifest_or_lock_mentions_crate(app_dir, manifest_path, crate_name)?)
        {
            missing.push((
                crate_name.to_owned(),
                version.to_owned(),
                source_dir.to_owned(),
            ));
        }
    }
    for version in h2_registry_overlay_versions(app_dir)? {
        let source_dir = format!("h2-{version}");
        if find_cargo_registry_crate(&source_dir).is_none() {
            missing.push(("h2".to_owned(), version, source_dir));
        }
    }
    for (crate_name, version) in legacy_std_http_versions(app_dir)? {
        let source_dir = format!("{crate_name}-{version}");
        if find_cargo_registry_crate(&source_dir).is_none() {
            missing.push((crate_name, version, source_dir));
        }
    }
    if let Some(version) = std_openssl_registry_overlay_version(app_dir, flavor)? {
        let source_dir = format!("openssl-src-{version}");
        if find_crates_io_registry_crate(&source_dir).is_none() {
            missing.push(("openssl-src".to_owned(), version.to_owned(), source_dir));
        }
    }
    if missing.is_empty() {
        return Ok(());
    }

    println!(
        "trueos-blueprint: fetching missing overlay sources: {}",
        missing
            .iter()
            .map(|(_, _, source_dir)| source_dir.as_str())
            .collect::<Vec<_>>()
            .join(",")
    );
    let fetch_dir = work_dir.join("registry-fetch");
    fs::create_dir_all(&fetch_dir).map_err(io_string)?;
    let mut fetch_manifest = String::from(
        "[package]\nname = \"trueos-overlay-source-fetch\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[lib]\npath = \"lib.rs\"\n\n[workspace]\n\n[dependencies]\n",
    );
    for (index, (crate_name, version, _)) in missing.iter().enumerate() {
        fetch_manifest.push_str(&format!(
            "overlay_{index} = {{ package = {}, version = {} }}\n",
            toml_string(crate_name),
            toml_string(&format!("={version}")),
        ));
    }
    let fetch_manifest_path = fetch_dir.join("Cargo.toml");
    fs::write(&fetch_manifest_path, fetch_manifest).map_err(io_string)?;
    fs::write(fetch_dir.join("lib.rs"), "").map_err(io_string)?;
    let mut fetch = toolchain::cargo_command();
    fetch
        .arg("fetch")
        .arg("--manifest-path")
        .arg(&fetch_manifest_path);
    run_command(&mut fetch, "cargo fetch overlay sources")?;

    let still_missing = missing
        .into_iter()
        .filter_map(|(crate_name, _, source_dir)| {
            let source = if crate_name == "openssl-src" {
                find_crates_io_registry_crate(&source_dir)
            } else {
                find_cargo_registry_crate(&source_dir)
            };
            source.is_none().then_some(source_dir)
        })
        .collect::<Vec<_>>();
    if still_missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "cargo fetch completed without required overlay sources: {}",
            still_missing.join(",")
        ))
    }
}

fn patch_tokio_stream_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/wrappers/tcp_listener.rs"),
        "use std::io;",
        "use tokio::io;",
    )?;
    replace_file_text(
        &crate_dir.join("src/wrappers/unix_listener.rs"),
        "use std::io;",
        "use tokio::io;",
    )
}

fn patch_futures_timer_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/lib.rs"),
        "#[cfg(not(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\")))]\nmod native;\n#[cfg(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\"))]\nmod wasm;\n\n#[cfg(not(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\")))]\npub use self::native::Delay;\n#[cfg(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\"))]\npub use self::wasm::Delay;",
        "#[cfg(any(target_os = \"trueos\", target_os = \"zkvm\"))]\nmod trueos;\n#[cfg(all(\n    not(any(target_os = \"trueos\", target_os = \"zkvm\")),\n    not(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\"))\n))]\nmod native;\n#[cfg(all(\n    not(any(target_os = \"trueos\", target_os = \"zkvm\")),\n    target_arch = \"wasm32\",\n    feature = \"wasm-bindgen\"\n))]\nmod wasm;\n\n#[cfg(any(target_os = \"trueos\", target_os = \"zkvm\"))]\npub use self::trueos::Delay;\n#[cfg(all(\n    not(any(target_os = \"trueos\", target_os = \"zkvm\")),\n    not(all(target_arch = \"wasm32\", feature = \"wasm-bindgen\"))\n))]\npub use self::native::Delay;\n#[cfg(all(\n    not(any(target_os = \"trueos\", target_os = \"zkvm\")),\n    target_arch = \"wasm32\",\n    feature = \"wasm-bindgen\"\n))]\npub use self::wasm::Delay;",
    )?;
    append_if_missing(
        &crate_dir.join("Cargo.toml"),
        "dependencies.trueos-tokio",
        "\n[target.\"cfg(any(target_os = \\\"trueos\\\", target_os = \\\"zkvm\\\"))\".dependencies.trueos-tokio]\npackage = \"tokio\"\nversion = \"=1.54.1\"\ndefault-features = false\nfeatures = [\"rt\", \"time\"]\n",
    )?;
    fs::write(crate_dir.join("src/trueos.rs"), FUTURES_TIMER_TRUEOS_RS).map_err(io_string)
}

fn patch_tonic_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/transport/channel/service/io.rs"),
        "use std::io::{self, IoSlice};",
        "use hyper::io::{self, IoSlice};",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        "    net::{SocketAddr, TcpListener as StdTcpListener},",
        "    net::SocketAddr,",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        "    time::Duration,\n};\n\nuse socket2::TcpKeepalive;",
        "    time::Duration,\n};\n\nuse socket2::TcpKeepalive;\nuse tokio::io;",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        "    pub fn bind(addr: SocketAddr) -> std::io::Result<Self> {\n        let std_listener = StdTcpListener::bind(addr)?;\n        std_listener.set_nonblocking(true)?;\n\n        Ok(TcpListener::from_std(std_listener)?.into())\n    }",
        "    pub async fn bind(addr: SocketAddr) -> io::Result<Self> {\n        TcpListener::bind(addr).await.map(Into::into)\n    }",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        "    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {",
        "    pub fn local_addr(&self) -> io::Result<SocketAddr> {",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        "    type Item = std::io::Result<TcpStream>;",
        "    type Item = io::Result<TcpStream>;",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/mod.rs"),
        "#[cfg(unix)]\nmod unix;",
        "#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\nmod unix;",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/mod.rs"),
        "#[cfg(unix)]\npub use unix::UdsConnectInfo;",
        "#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\npub use unix::UdsConnectInfo;",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/mod.rs"),
        "    fn bind_incoming(&self, addr: SocketAddr) -> Result<TcpIncoming, super::Error> {\n        Ok(TcpIncoming::bind(addr)\n            .map_err(super::Error::from_source)?\n            .with_nodelay(Some(self.tcp_nodelay))\n            .with_keepalive(self.tcp_keepalive)\n            .with_keepalive_interval(self.tcp_keepalive_interval)\n            .with_keepalive_retries(self.tcp_keepalive_retries))\n    }",
        "    async fn bind_incoming(&self, addr: SocketAddr) -> Result<TcpIncoming, super::Error> {\n        Ok(TcpIncoming::bind(addr)\n            .await\n            .map_err(super::Error::from_source)?\n            .with_nodelay(Some(self.tcp_nodelay))\n            .with_keepalive(self.tcp_keepalive)\n            .with_keepalive_interval(self.tcp_keepalive_interval)\n            .with_keepalive_retries(self.tcp_keepalive_retries))\n    }",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/mod.rs"),
        "        let incoming = self.bind_incoming(addr)?;",
        "        let incoming = self.bind_incoming(addr).await?;",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/channel/uds_connector.rs"),
        "#[cfg(not(target_os = \"windows\"))]\nuse tokio::net::UnixStream;\n\n#[cfg(not(target_os = \"windows\"))]",
        "#[cfg(not(any(target_os = \"windows\", target_os = \"trueos\", target_os = \"zkvm\")))]\nuse tokio::net::UnixStream;\n\n#[cfg(not(any(target_os = \"windows\", target_os = \"trueos\", target_os = \"zkvm\")))]",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/channel/uds_connector.rs"),
        "#[cfg(target_os = \"windows\")]\n#[allow(dead_code)]\ntype UnixStream = tokio::io::DuplexStream;\n\n#[cfg(target_os = \"windows\")]",
        "#[cfg(any(target_os = \"windows\", target_os = \"trueos\", target_os = \"zkvm\"))]\n#[allow(dead_code)]\ntype UnixStream = tokio::io::DuplexStream;\n\n#[cfg(any(target_os = \"windows\", target_os = \"trueos\", target_os = \"zkvm\"))]",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/channel/uds_connector.rs"),
        "\"uds connections are not allowed on windows\".into(),",
        "\"uds connections are not allowed on this platform\".into(),",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/channel/service/connection.rs"),
        "        let fut = self.inner.send_request(req);\n\n        Box::pin(async move { fut.await.map_err(Into::into).map(|res| res.map(Body::new)) })",
        "        let mut inner = self.inner.clone();\n\n        Box::pin(async move { inner.send_request(req).await.map_err(Into::into).map(|res| res.map(Body::new)) })",
    )?;
    replace_file_text(
        &crate_dir.join("src/transport/server/incoming.rs"),
        r#"    if let Some(keepalive) = keepalive {
        let sock_ref = socket2::SockRef::from(&stream);
        if let Err(e) = sock_ref.set_tcp_keepalive(keepalive) {
            warn!("error trying to set TCP_KEEPALIVE: {e}");
        }
    }"#,
        r#"    #[cfg(not(target_os = "trueos"))]
    if let Some(keepalive) = keepalive {
        let sock_ref = socket2::SockRef::from(&stream);
        if let Err(e) = sock_ref.set_tcp_keepalive(keepalive) {
            warn!("error trying to set TCP_KEEPALIVE: {e}");
        }
    }
    #[cfg(target_os = "trueos")]
    let _ = keepalive;"#,
    )?;
    Ok(())
}

fn patch_hyper_timeout_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/lib.rs"),
        "use std::io;",
        "use hyper::io;",
    )?;
    replace_file_text(
        &crate_dir.join("src/lib.rs"),
        ".map_err(|e| io::Error::new(io::ErrorKind::TimedOut, e))?",
        ".map_err(|_| io::Error::new(io::ErrorKind::TimedOut, \"connection timed out\"))?",
    )?;
    replace_file_text(
        &crate_dir.join("src/stream.rs"),
        "use std::io;",
        "use hyper::io;",
    )
}

fn patch_ctrlc_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/platform/mod.rs"),
        "#[cfg(unix)]\nmod unix;\n\n#[cfg(windows)]",
        "#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\nmod unix;\n\n#[cfg(any(target_os = \"trueos\", target_os = \"zkvm\"))]\nmod trueos;\n\n#[cfg(windows)]",
    )?;
    replace_file_text(
        &crate_dir.join("src/platform/mod.rs"),
        "#[cfg(unix)]\npub use self::unix::*;\n\n#[cfg(windows)]",
        "#[cfg(any(target_os = \"trueos\", target_os = \"zkvm\"))]\npub use self::trueos::*;\n\n#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\npub use self::unix::*;\n\n#[cfg(windows)]",
    )?;
    replace_file_text(
        &crate_dir.join("Cargo.toml"),
        "[target.\"cfg(unix)\".dependencies.nix]",
        "[target.\"cfg(all(unix, not(any(target_os = \\\"trueos\\\", target_os = \\\"zkvm\\\"))))\".dependencies.nix]",
    )?;
    replace_file_text(
        &crate_dir.join("src/error.rs"),
        "#[cfg(not(windows))]\n        if e == platform::Error::EEXIST {",
        "#[cfg(all(not(windows), not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\n        if e == platform::Error::EEXIST {",
    )?;

    let trueos_dir = crate_dir.join("src/platform/trueos");
    fs::create_dir_all(&trueos_dir).map_err(io_string)?;
    fs::write(trueos_dir.join("mod.rs"), CTRL_C_TRUEOS_PLATFORM_RS).map_err(io_string)?;
    Ok(())
}

fn patch_argmax_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("Cargo.toml"),
        "[dependencies.nix]",
        "[target.\"cfg(all(unix, not(any(target_os = \\\"trueos\\\", target_os = \\\"zkvm\\\"))))\".dependencies.nix]",
    )?;
    replace_file_text(
        &crate_dir.join("src/lib.rs"),
        "#[cfg(not(unix))]\nmod other;\n#[cfg(unix)]\nmod unix;",
        "#[cfg(any(not(unix), target_os = \"trueos\", target_os = \"zkvm\"))]\nmod other;\n#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\nmod unix;",
    )?;
    replace_file_text(
        &crate_dir.join("src/lib.rs"),
        "#[cfg(not(unix))]\nuse other as platform;\n#[cfg(unix)]\nuse unix as platform;",
        "#[cfg(any(not(unix), target_os = \"trueos\", target_os = \"zkvm\"))]\nuse other as platform;\n#[cfg(all(unix, not(any(target_os = \"trueos\", target_os = \"zkvm\"))))]\nuse unix as platform;",
    )?;
    Ok(())
}

fn patch_rustix_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    let ioctl_mod = crate_dir.join("src/ioctl/mod.rs");
    let source = fs::read_to_string(&ioctl_mod).map_err(io_string)?;
    if source.contains("type _RawOpcode = c::c_int;") {
        replace_file_text(
            &ioctl_mod,
            "    target_os = \"wasi\",\n    target_os = \"nto\"\n))]\ntype _RawOpcode = c::c_int;",
            "    target_os = \"wasi\",\n    target_os = \"nto\"\n))]\ntype _RawOpcode = c::c_int;\n\n#[cfg(target_os = \"trueos\")]\ntype _RawOpcode = crate::backend::c::Ioctl;",
        )?;
    } else {
        replace_file_text(
            &ioctl_mod,
            "    target_os = \"nto\",\n    target_os = \"wasi\",\n))]\ntype _Opcode = c::c_int;",
            "    target_os = \"nto\",\n    target_os = \"wasi\",\n))]\ntype _Opcode = c::c_int;\n\n#[cfg(target_os = \"trueos\")]\ntype _Opcode = crate::backend::c::Ioctl;",
        )?;
    }

    let fallocate_types = crate_dir.join("src/backend/libc/fs/types.rs");
    replace_file_text(
        &fallocate_types,
        "            target_os = \"linux\",\n            target_os = \"wasi\",\n        )))]\n        const NO_HIDE_STALE",
        "            target_os = \"linux\",\n            target_os = \"trueos\",\n            target_os = \"wasi\",\n        )))]\n        const NO_HIDE_STALE",
    )
}

fn patch_socket2_trueos_overlay(crate_dir: &Path) -> Result<(), String> {
    replace_file_text(
        &crate_dir.join("src/sys/unix.rs"),
        "    target_os = \"cygwin\",\n))]\ntype IovLen = c_int;",
        "    target_os = \"cygwin\",\n    target_os = \"trueos\",\n    target_os = \"zkvm\",\n))]\ntype IovLen = c_int;",
    )
}

fn replace_file_text(path: &Path, needle: &str, replacement: &str) -> Result<(), String> {
    let original = fs::read_to_string(path).map_err(io_string)?;
    if !original.contains(needle) {
        return Err(format!(
            "failed to patch {}; missing expected text",
            path.display()
        ));
    }
    let rewritten = original.replace(needle, replacement);
    fs::write(path, rewritten).map_err(io_string)
}

fn append_if_missing(path: &Path, needle: &str, addition: &str) -> Result<(), String> {
    let mut original = fs::read_to_string(path).map_err(io_string)?;
    if original.contains(needle) {
        return Ok(());
    }
    original.push_str(addition);
    fs::write(path, original).map_err(io_string)
}

const FUTURES_TIMER_TRUEOS_RS: &str = r#"//! TRUEOS timer backend: use the application's existing Tokio timer wheel.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use trueos_tokio::time::{Instant, Sleep, sleep_until};

/// A future which becomes ready after a duration has elapsed.
///
/// On TRUEOS this is deliberately a Tokio timer entry, not a helper pthread.
/// The sleep is created lazily so constructing a libp2p behaviour immediately
/// before entering its runtime remains valid.
pub struct Delay {
    deadline: Instant,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl Delay {
    /// Creates a new delay.
    #[inline]
    pub fn new(duration: Duration) -> Self {
        Self {
            deadline: deadline_after(duration),
            sleep: None,
        }
    }

    /// Restarts this delay with a new duration.
    #[inline]
    pub fn reset(&mut self, duration: Duration) {
        self.deadline = deadline_after(duration);
        if let Some(sleep) = self.sleep.as_mut() {
            sleep.as_mut().reset(self.deadline);
        }
    }
}

impl Future for Delay {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if this.sleep.is_none() {
            this.sleep = Some(Box::pin(sleep_until(this.deadline)));
        }
        this.sleep.as_mut().expect("sleep initialized").as_mut().poll(cx)
    }
}

impl fmt::Debug for Delay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delay")
            .field("deadline", &self.deadline)
            .finish()
    }
}

fn deadline_after(duration: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(duration)
        .unwrap_or_else(|| now + Duration::from_secs(86_400 * 365 * 30))
}
"#;

const CTRL_C_TRUEOS_PLATFORM_RS: &str = r#"// Patched by trueos-blueprint during SDK staging.

use std::io;
use std::thread;

/// Platform specific error type.
pub type Error = io::Error;

/// Platform specific signal type.
pub type Signal = u32;

/// Register os signal handler.
#[inline]
pub unsafe fn init_os_handler(_overwrite: bool) -> Result<(), Error> {
    Ok(())
}

/// Blocks until a Ctrl-C signal is received.
#[inline]
pub unsafe fn block_ctrl_c() -> Result<(), Error> {
    loop {
        thread::park();
    }
}
"#;

fn staged_manifest_for_overlay(
    app_dir: &Path,
    manifest_path: &Path,
    work_dir: &Path,
    build_settings: &BuildSettings,
    source_overlay: &[CratePatch],
    lock_mismatches: &[LockMismatch],
) -> Result<Option<PathBuf>, String> {
    let stage_for_source_rewrite =
        staged_source_needs_trueos_collection_rewrite(app_dir, manifest_path)?;
    if source_overlay.is_empty()
        && !build_settings.shims.add_entrypoint
        && !stage_for_source_rewrite
    {
        return Ok(None);
    }

    let staged_app_dir = work_dir.join("source-overlay-app");
    copy_app_tree(app_dir, &staged_app_dir)?;
    seed_staged_lockfile(app_dir, &staged_app_dir)?;
    link_blueprint_siblings_for_staged_app(app_dir, work_dir)?;
    let manifest_relative = manifest_path.strip_prefix(app_dir).map_err(|_| {
        format!(
            "manifest path {} is not under app dir {}",
            manifest_path.display(),
            app_dir.display()
        )
    })?;
    let staged_manifest = staged_app_dir.join(manifest_relative);
    let nested_workspace_package = manifest_relative.components().count() > 1;
    canonicalize_staged_manifest_paths_from_original(manifest_path, &staged_manifest)?;
    isolate_staged_workspace_members(&staged_manifest)?;
    materialize_staged_workspace_patches(app_dir, &staged_manifest)?;
    strip_manifest_patch_section(&staged_manifest)?;
    if !nested_workspace_package {
        materialize_staged_workspace_package_fields(app_dir, &staged_manifest)?;
        materialize_staged_workspace_dependencies(
            app_dir,
            work_dir,
            &staged_manifest,
            source_overlay,
        )?;
    }
    materialize_trueos_blueprint_dependency(app_dir, work_dir, &staged_manifest)?;
    materialize_hidden_build_std_pins(&staged_manifest, build_settings, source_overlay)?;
    if !nested_workspace_package {
        ensure_standalone_manifest_workspace(&staged_manifest)?;
    }
    canonicalize_staged_blueprint_dependency_paths(app_dir, &staged_app_dir)?;
    rewrite_staged_source_for_target(app_dir, &staged_app_dir, &staged_manifest, build_settings)?;

    if lock_mismatches.is_empty() {
        return Ok(Some(staged_manifest));
    }

    println!(
        "trueos-blueprint: staged lock overlay: {}",
        lock_mismatches
            .iter()
            .map(|mismatch| format!(
                "{} {}->{}",
                mismatch.name, mismatch.locked_version, mismatch.overlay_version
            ))
            .collect::<Vec<_>>()
            .join(",")
    );

    lock_overlay_batch::unlock_staged_lock_overlay_batch(
        &staged_manifest,
        source_overlay,
        lock_mismatches,
    )?;
    for mismatch in lock_mismatches {
        run_staged_lock_overlay_update(&staged_manifest, source_overlay, &mismatch)?;
    }

    Ok(Some(staged_manifest))
}

/// A staged workspace member becomes standalone, so Cargo can no longer find
/// its owning workspace lockfile. Seed a private copy before any staged Cargo
/// resolution; re-resolving from nothing can drop upstream pins (including
/// versions that were yanked after the upstream lock was written).
fn seed_staged_lockfile(app_dir: &Path, staged_app_dir: &Path) -> Result<(), String> {
    let source = app_lockfile(app_dir);
    if !source.is_file() {
        return Ok(());
    }
    let staged = staged_app_dir.join("Cargo.lock");
    // copy_app_tree preserves source symlinks. Cargo must never update a lock
    // through a staged link into the upstream checkout.
    if fs::symlink_metadata(&staged).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        fs::remove_file(&staged).map_err(io_string)?;
    }
    fs::copy(&source, &staged).map_err(|error| {
        format!(
            "failed to seed staged lockfile from {}: {error}",
            source.display()
        )
    })?;
    Ok(())
}

fn app_lockfile(app_dir: &Path) -> PathBuf {
    app_workspace_manifest(app_dir)
        .map(|(root, _)| root)
        .unwrap_or_else(|| app_dir.to_path_buf())
        .join("Cargo.lock")
}

/// Staging copies only the application tree. Resolve dependency paths against
/// the original manifest before that move so sibling engine workspaces remain
/// the same Cargo package identities instead of accidentally pointing under
/// `target/trueos-blueprint`.
fn canonicalize_staged_manifest_paths_from_original(
    original_manifest: &Path,
    staged_manifest: &Path,
) -> Result<(), String> {
    let original_dir = original_manifest.parent().unwrap_or(original_manifest);
    let cargo_toml = fs::read_to_string(staged_manifest).map_err(io_string)?;
    let mut changed = false;
    let mut out = String::with_capacity(cargo_toml.len());
    let mut table_dependency = None;
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            table_dependency = table_dependency_name(trimmed);
        }
        let rewritten = if let Some((dependency, path)) = inline_dependency_name_and_path(line) {
            rewrite_dependency_path(line, dependency, &path, original_dir)
        } else if table_dependency.is_some()
            && let Some((key, value)) = trimmed.split_once('=')
            && key.trim() == "path"
        {
            toml_string_value(value.trim())
                .and_then(|path| rewrite_path_field(line, &path, original_dir))
        } else {
            None
        };
        let output_line = rewritten.as_deref().unwrap_or(line);
        changed |= output_line != line;
        out.push_str(output_line);
        out.push('\n');
    }
    if changed {
        fs::write(staged_manifest, out).map_err(io_string)?;
    }
    Ok(())
}

fn rewrite_dependency_path(
    line: &str,
    dependency: &str,
    path: &str,
    original_dir: &Path,
) -> Option<String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        return None;
    }
    let canonical = fs::canonicalize(original_dir.join(&path)).ok()?;
    dependency_with_rewritten_path(line, dependency, &canonical)
}

fn rewrite_path_field(line: &str, path: &str, original_dir: &Path) -> Option<String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        return None;
    }
    let canonical = fs::canonicalize(original_dir.join(&path)).ok()?;
    let (declaration, comment) = line.split_once('#').unwrap_or((line, ""));
    let (key, value) = declaration.split_once('=')?;
    let old_value = toml_string(path.to_string_lossy().as_ref());
    let offset = value.find(old_value.as_str())?;
    let mut rewritten = String::with_capacity(line.len() + canonical.as_os_str().len());
    rewritten.push_str(key);
    rewritten.push('=');
    rewritten.push_str(&value[..offset]);
    rewritten.push_str(&toml_string(canonical.to_string_lossy().as_ref()));
    rewritten.push_str(&value[offset + old_value.len()..]);
    if !comment.is_empty() {
        rewritten.push('#');
        rewritten.push_str(comment);
    }
    Some(rewritten)
}

fn table_dependency_name(table: &str) -> Option<String> {
    let table = table.strip_prefix('[')?.strip_suffix(']')?;
    let dependency = if let Some(dep) = table.strip_prefix("dependencies.") {
        dep
    } else if let Some(dep) = table.strip_prefix("dev-dependencies.") {
        dep
    } else if let Some(dep) = table.strip_prefix("build-dependencies.") {
        dep
    } else if table.starts_with("target.") {
        let marker = [
            ".dependencies.",
            ".dev-dependencies.",
            ".build-dependencies.",
        ]
        .into_iter()
        .filter_map(|marker| table.rfind(marker).map(|index| (index, marker.len())))
        .max_by_key(|(index, _)| *index)?;
        &table[marker.0 + marker.1..]
    } else {
        return None;
    };
    let dependency = dependency.trim();
    let dependency = dependency
        .strip_prefix('"')
        .and_then(|dep| dep.strip_suffix('"'))
        .or_else(|| {
            dependency
                .strip_prefix('\'')
                .and_then(|dep| dep.strip_suffix('\''))
        })
        .unwrap_or(dependency);
    (!dependency.is_empty()).then(|| dependency.to_owned())
}

/// Build only the selected package from a staged application workspace.
///
/// Direct path dependencies are rewritten to their canonical source paths
/// above. Keeping copied workspace members as well would give Cargo two path
/// identities for the same name and version: one below the staging directory
/// and one at the canonical source path. That cannot be represented in a
/// lockfile unambiguously.
fn isolate_staged_workspace_members(manifest_path: &Path) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut out = String::with_capacity(cargo_toml.len());
    let mut in_workspace = false;
    let mut skipping_array = false;
    let mut array_depth = 0i32;

    for line in cargo_toml.lines() {
        if skipping_array {
            array_depth += toml_array_bracket_delta(line);
            if array_depth <= 0 {
                skipping_array = false;
            }
            continue;
        }

        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_workspace = trimmed == "[workspace]";
        }

        let Some((key, value)) = trimmed.split_once('=') else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        let key = key.trim();
        if !in_workspace || !matches!(key, "members" | "default-members") {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let indent_len = line.len() - line.trim_start().len();
        out.push_str(&line[..indent_len]);
        out.push_str(key);
        out.push_str(" = [\".\"]\n");

        array_depth = toml_array_bracket_delta(value);
        skipping_array = array_depth > 0;
    }

    fs::write(manifest_path, out).map_err(io_string)
}

fn toml_array_bracket_delta(line: &str) -> i32 {
    let mut delta = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    for character in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && character == '\\' {
            escaped = true;
            continue;
        }
        if character == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted || character == '#' {
            if character == '#' && !quoted {
                break;
            }
            continue;
        }
        match character {
            '[' => delta += 1,
            ']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn rewrite_staged_source_for_target(
    app_dir: &Path,
    staged_app_dir: &Path,
    staged_manifest: &Path,
    build_settings: &BuildSettings,
) -> Result<(), String> {
    let rewrite_collections = manifest_has_dependency(staged_manifest, "trueos")?
        && manifest_trueos_rewrite_std_imports(staged_manifest)?;
    if rewrite_collections {
        rewrite_trueos_collection_imports(staged_app_dir)?;
    }

    if !build_settings.shims.add_entrypoint {
        return Ok(());
    }

    let relative_source = build_settings
        .source_path
        .strip_prefix(app_dir)
        .map_err(|_| {
            format!(
                "source path {} is not under app dir {}",
                build_settings.source_path.display(),
                app_dir.display()
            )
        })?;
    let staged_source = staged_app_dir.join(relative_source);
    let original = fs::read_to_string(&staged_source).map_err(io_string)?;

    let header = "#![no_main]\n";

    let mut rewritten = String::with_capacity(original.len() + header.len() + 128);
    rewritten.push_str(header);
    rewritten.push_str(&original);
    if !original.ends_with('\n') {
        rewritten.push('\n');
    }
    rewritten.push_str(
        // Return terminal ownership, then stop the Blueprint through its native
        // lifecycle before its image can be released while workers still exist.
        // Preserve the existing policy of discarding main's return value.
        "\n#[allow(unsafe_code)]\n#[unsafe(no_mangle)]\npub extern \"C\" fn _start() -> ! {\n    let _ = main();\n    unsafe extern \"C\" {\n        fn trueos_cabi_blueprint_return_to_cli() -> i32;\n        fn trueos_cabi_blueprint_shutdown(data: *const u8, len: usize) -> i32;\n    }\n    unsafe {\n        let _ = trueos_cabi_blueprint_return_to_cli();\n        let _ = trueos_cabi_blueprint_shutdown(core::ptr::null(), 0);\n    }\n    loop { core::hint::spin_loop(); }\n}\n",
    );

    // A staged app may retain an upstream source symlink. Replace that link
    // instead of following it and changing the checkout we are packaging.
    if fs::symlink_metadata(&staged_source)
        .map_err(io_string)?
        .file_type()
        .is_symlink()
    {
        fs::remove_file(&staged_source).map_err(io_string)?;
    }
    fs::write(&staged_source, rewritten).map_err(io_string)
}

fn staged_source_needs_trueos_collection_rewrite(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<bool, String> {
    if !manifest_trueos_rewrite_std_imports(manifest_path)? {
        return Ok(false);
    }

    if !manifest_has_dependency(manifest_path, "trueos")?
        && !manifest_declared_features(manifest_path)?
            .iter()
            .any(|feature| feature == "trueos-blueprint")
    {
        return Ok(false);
    }

    for needle in [
        "std::collections::HashMap",
        "std::collections::HashSet",
        "std::collections::BTreeMap",
        "std::collections::BTreeSet",
        "use std::collections::{",
        "std::time::Instant",
        "use std::time::{",
    ] {
        if source_tree_mentions(app_dir, needle)? {
            return Ok(true);
        }
    }

    Ok(false)
}

fn manifest_trueos_rewrite_std_imports(manifest_path: &Path) -> Result<bool, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_metadata = false;
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_metadata = trimmed == "[package.metadata.trueos-blueprint]";
            continue;
        }
        if !in_metadata {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "rewrite-std-imports" {
            continue;
        }
        return match toml_bool_value(value.trim()) {
            Some(value) => Ok(value),
            None => Err(format!(
                "bad trueos-blueprint rewrite-std-imports in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(true)
}

fn rewrite_trueos_collection_imports(staged_app_dir: &Path) -> Result<(), String> {
    let source_dir = staged_app_dir.join("src");
    if !source_dir.is_dir() {
        return Ok(());
    }

    let mut changed_files = 0usize;
    rewrite_trueos_collection_imports_in_dir(&source_dir, &mut changed_files)?;
    if changed_files > 0 {
        println!(
            "trueos-blueprint: rewrote std collection imports for trueos: {changed_files} files"
        );
    }
    Ok(())
}

fn rewrite_trueos_collection_imports_in_dir(
    dir: &Path,
    changed_files: &mut usize,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(io_string)? {
        let entry = entry.map_err(io_string)?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_string)?;
        if file_type.is_dir() {
            rewrite_trueos_collection_imports_in_dir(&path, changed_files)?;
            continue;
        }
        if !file_type.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }

        let source = fs::read_to_string(&path).map_err(io_string)?;
        let rewritten = rewrite_trueos_collection_imports_in_source(&source);
        if rewritten != source {
            fs::write(&path, rewritten).map_err(io_string)?;
            *changed_files += 1;
        }
    }
    Ok(())
}

fn rewrite_trueos_collection_imports_in_source(source: &str) -> String {
    if source
        .lines()
        .any(|line| line.trim() == "// trueos-blueprint: preserve-std-collections")
    {
        return source.to_owned();
    }
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        out.push_str(&rewrite_trueos_collection_import_line(line));
        out.push('\n');
    }
    if !source.ends_with('\n') {
        out.pop();
    }
    out
}

fn rewrite_trueos_collection_import_line(line: &str) -> String {
    if line.trim_start().starts_with("use std::collections::") && line.contains(" as ") {
        return line.to_owned();
    }
    let line = rewrite_trueos_time_import_line(line);
    if let Some(rewritten) = rewrite_trueos_grouped_collection_import(&line) {
        return rewritten;
    }

    let mut rewritten = line;
    for (from, to) in [
        ("std::collections::HashMap", "trueos::collections::HashMap"),
        ("std::collections::HashSet", "trueos::collections::HashSet"),
        (
            "std::collections::BTreeMap",
            "trueos::collections::BTreeMap",
        ),
        (
            "std::collections::BTreeSet",
            "trueos::collections::BTreeSet",
        ),
    ] {
        rewritten = rewritten.replace(from, to);
    }
    rewritten
}

fn rewrite_trueos_time_import_line(line: &str) -> String {
    if line.trim_start().starts_with("use std::time::Instant as ") {
        return line.to_owned();
    }
    if let Some(rewritten) = rewrite_trueos_grouped_time_import(line) {
        return rewritten;
    }

    line.replace("std::time::Instant", "trueos::clock::Instant")
}

fn rewrite_trueos_grouped_time_import(line: &str) -> Option<String> {
    let indent_len = line.len() - line.trim_start().len();
    let indent = &line[..indent_len];
    let trimmed = line.trim_start();
    let inner = trimmed
        .strip_prefix("use std::time::{")?
        .strip_suffix("};")?;
    let mut std_items = Vec::new();
    let mut has_instant = false;
    for item in inner.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if item == "Instant" {
            has_instant = true;
        } else {
            std_items.push(item);
        }
    }
    if !has_instant {
        return None;
    }

    let mut out = String::new();
    if !std_items.is_empty() {
        out.push_str(&format!(
            "{indent}use std::time::{{{}}};\n",
            std_items.join(", ")
        ));
    }
    out.push_str(&format!("{indent}use trueos::clock::Instant;"));
    Some(out)
}

fn rewrite_trueos_grouped_collection_import(line: &str) -> Option<String> {
    let indent_len = line.len() - line.trim_start().len();
    let indent = &line[..indent_len];
    let trimmed = line.trim_start();
    let inner = trimmed
        .strip_prefix("use std::collections::{")?
        .strip_suffix("};")?;
    let mut std_items = Vec::new();
    let mut supported_items = Vec::new();
    for item in inner.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if matches!(item, "BTreeMap" | "BTreeSet" | "HashMap" | "HashSet") {
            supported_items.push(item);
        } else {
            if item.contains("::") || item.contains('{') || item.contains('}') {
                return None;
            }
            std_items.push(item);
        }
    }
    let trueos_items = if std_items.is_empty() {
        supported_items
    } else {
        let mut trueos_items = Vec::new();
        for item in supported_items {
            if item == "HashSet" {
                trueos_items.push(item);
            } else {
                std_items.push(item);
            }
        }
        trueos_items
    };
    if trueos_items.is_empty() {
        return None;
    }

    let mut lines = Vec::new();
    if !std_items.is_empty() {
        lines.push(format!(
            "{indent}use std::collections::{{{}}};",
            std_items.join(", ")
        ));
    }
    lines.push(format!(
        "{indent}use trueos::collections::{{{}}};",
        trueos_items.join(", ")
    ));
    Some(lines.join("\n"))
}

struct LockMismatch {
    name: String,
    locked_version: String,
    overlay_version: String,
}

struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
    dependencies: Vec<String>,
}

#[derive(Deserialize)]
struct CargoMetadata {
    packages: Vec<MetadataPackage>,
    resolve: Option<MetadataResolve>,
}

#[derive(Deserialize)]
struct MetadataPackage {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    manifest_path: PathBuf,
    dependencies: Vec<MetadataDependency>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct MetadataDependency {
    name: String,
    rename: Option<String>,
    req: String,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Deserialize)]
struct MetadataResolve {
    root: Option<String>,
    nodes: Vec<MetadataNode>,
}

#[derive(Deserialize)]
struct MetadataNode {
    id: String,
    deps: Vec<MetadataNodeDep>,
    #[serde(default)]
    features: Vec<String>,
}

#[derive(Deserialize)]
struct MetadataNodeDep {
    name: String,
    pkg: String,
    #[serde(default)]
    dep_kinds: Vec<MetadataDepKind>,
}

#[derive(Deserialize)]
struct MetadataDepKind {
    kind: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Debug, Default)]
struct RustcPayloadSelection {
    direct_externs: Vec<RustcPayloadDirectExtern>,
    artifacts: Vec<cargo_output::CargoTargetMetadataArtifact>,
}

#[derive(Debug)]
struct RustcPayloadDirectExtern {
    alias: String,
    crate_name: String,
    path: PathBuf,
}

struct IsolatedRustcPayloadBuild {
    manifest_path: PathBuf,
    artifacts: cargo_output::CargoBuildArtifacts,
}

struct RustcPayloadDependency {
    alias: String,
    package_name: String,
    version: String,
    path: Option<PathBuf>,
    features: Vec<String>,
}

struct VersionAlignmentTarget {
    overlay_version: String,
    parsed_overlay_version: SimpleVersion,
}

struct VersionAlignmentFinding {
    package_name: String,
    current_version: String,
    overlay_version: String,
    parent_name: String,
    parent_version: String,
    req: String,
}

struct VersionAlignmentReport {
    checked_targets: usize,
    compatible_edges: usize,
    unresolved_edges: usize,
    unparsed_requirements: usize,
    incompatible: Vec<VersionAlignmentFinding>,
}

fn preflight_source_overlay_version_alignment(
    app_dir: &Path,
    manifest_path: &Path,
    lock_mismatches: &[LockMismatch],
    source_overlay: &[CratePatch],
) -> Result<(), String> {
    if lock_mismatches.is_empty() {
        return Ok(());
    }

    let report = match source_overlay_version_alignment(
        app_dir,
        manifest_path,
        lock_mismatches,
        source_overlay,
    ) {
        Ok(report) => report,
        Err(err) => {
            println!("trueos-blueprint: version alignment skipped: {err}");
            return Ok(());
        }
    };

    if report.incompatible.is_empty() {
        println!(
            "trueos-blueprint: version alignment: checked {} overlay change(s), {} active edge(s) accept the forced version",
            report.checked_targets, report.compatible_edges
        );
        if report.unresolved_edges > 0 || report.unparsed_requirements > 0 {
            println!(
                "trueos-blueprint: version alignment notes: {} unresolved edge(s), {} unparsed requirement(s)",
                report.unresolved_edges, report.unparsed_requirements
            );
        }
        return Ok(());
    }

    Err(format!(
        "version alignment failed before staged lock overlay:\n{}\ntrueos-blueprint: at least one forced overlay version falls outside a depender's declared range; API compatibility was not attempted",
        report
            .incompatible
            .iter()
            .map(|finding| format!(
                "  {} {} -> {} blocked by {} {} requiring {}",
                finding.package_name,
                finding.current_version,
                finding.overlay_version,
                finding.parent_name,
                finding.parent_version,
                finding.req
            ))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

fn source_overlay_version_alignment(
    app_dir: &Path,
    manifest_path: &Path,
    lock_mismatches: &[LockMismatch],
    source_overlay: &[CratePatch],
) -> Result<VersionAlignmentReport, String> {
    let metadata = cargo_metadata(app_dir, manifest_path)?;
    source_overlay_version_alignment_from_metadata(
        metadata,
        manifest_path,
        lock_mismatches,
        source_overlay,
    )
}

fn source_overlay_version_alignment_from_metadata(
    metadata: CargoMetadata,
    manifest_path: &Path,
    lock_mismatches: &[LockMismatch],
    source_overlay: &[CratePatch],
) -> Result<VersionAlignmentReport, String> {
    let resolve = metadata
        .resolve
        .ok_or_else(|| "cargo metadata returned no resolve graph".to_string())?;

    let mut packages_by_id = HashMap::new();
    for package in &metadata.packages {
        packages_by_id.insert(package.id.clone(), package);
    }

    // Cargo metadata includes every workspace member, even when the packer
    // requested one member's manifest. Only that package's dependency closure
    // constrains its staged build; another app can legitimately pin a different
    // version. Keep all dependency kinds here, including host/build edges.
    let requested_manifest = fs::canonicalize(manifest_path).map_err(io_string)?;
    let root_id = metadata
        .packages
        .iter()
        .find(|package| {
            fs::canonicalize(&package.manifest_path).ok().as_deref()
                == Some(requested_manifest.as_path())
        })
        .map(|package| package.id.clone())
        .or_else(|| resolve.root.clone())
        .ok_or_else(|| {
            format!(
                "cargo metadata has no selected package for {}",
                manifest_path.display()
            )
        })?;
    let nodes_by_id = resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect::<HashMap<_, _>>();
    let mut reachable = BTreeSet::new();
    let mut pending = vec![root_id];
    while let Some(id) = pending.pop() {
        if !reachable.insert(id.clone()) {
            continue;
        }
        if let Some(node) = nodes_by_id.get(id.as_str()) {
            pending.extend(node.deps.iter().map(|dependency| dependency.pkg.clone()));
        }
    }

    let mut overlay_targets = BTreeMap::new();
    for mismatch in lock_mismatches {
        let target_key = (mismatch.name.clone(), mismatch.locked_version.clone());
        match overlay_targets.entry(target_key) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                let parsed_overlay_version = SimpleVersion::parse(&mismatch.overlay_version)
                    .map_err(|err| {
                        format!(
                            "failed to parse overlay version {} for {}: {err}",
                            mismatch.overlay_version, mismatch.name
                        )
                    })?;
                slot.insert(VersionAlignmentTarget {
                    overlay_version: mismatch.overlay_version.clone(),
                    parsed_overlay_version,
                });
            }
            std::collections::btree_map::Entry::Occupied(existing)
                if existing.get().overlay_version != mismatch.overlay_version =>
            {
                return Err(format!(
                    "overlay version for {} {} is inconsistent: {} vs {}",
                    mismatch.name,
                    mismatch.locked_version,
                    existing.get().overlay_version,
                    mismatch.overlay_version
                ));
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
    }

    let mut compatible_edges = 0usize;
    let mut unresolved_edges = 0usize;
    let mut unparsed_requirements = 0usize;
    let mut incompatible = Vec::new();

    // The original resolve graph identifies active edges, but a selected source
    // replacement supplies its own dependency requirements. Checking the old
    // parent's requirements against a replaced child can falsely reject a pair
    // of compatible overlays (for example quinn + quinn-proto).
    let mut replacement_dependencies = HashMap::new();
    for package in metadata
        .packages
        .iter()
        .filter(|package| reachable.contains(&package.id))
    {
        for patch in source_overlay
            .iter()
            .filter(|patch| patch.name == package.name)
        {
            let manifest = patch.path.join("Cargo.toml");
            let Some(version) = package_version(&manifest)? else {
                continue;
            };
            if cargo_semver_same_line(&package.version, &version) {
                let source = fs::read_to_string(&manifest).map_err(io_string)?;
                replacement_dependencies.insert(
                    package.id.clone(),
                    (version, overlay_dependency_declarations(&source)),
                );
                break;
            }
        }
    }

    for node in resolve.nodes {
        if !reachable.contains(&node.id) {
            continue;
        }
        let Some(parent_package) = packages_by_id.get(&node.id) else {
            continue;
        };

        for dep in node.deps {
            let Some(dep_package) = packages_by_id.get(&dep.pkg) else {
                continue;
            };
            let target_key = (dep_package.name.clone(), dep_package.version.clone());
            let Some(target) = overlay_targets.get(&target_key) else {
                continue;
            };
            if dep_package.version == target.overlay_version {
                continue;
            }

            let replacement = replacement_dependencies.get(&node.id);
            let (parent_version, declarations) = replacement
                .map(|(version, declarations)| (version, declarations.as_slice()))
                .unwrap_or((
                    &parent_package.version,
                    parent_package.dependencies.as_slice(),
                ));
            for declaration in declarations.iter().filter(|declaration| {
                dependency_display_name(declaration).replace('-', "_") == dep.name
                    && declaration.name == dep_package.name
                    && (dep.dep_kinds.is_empty()
                        || dep.dep_kinds.iter().any(|kind| {
                            kind.kind == declaration.kind && kind.target == declaration.target
                        }))
            }) {
                if declaration.req.is_empty() {
                    unparsed_requirements += 1;
                    continue;
                }
                // A replacement can move a dependency to another version
                // line (for example getrandom 0.4 -> 0.3). The original
                // resolve edge then no longer identifies its selected child.
                // Let the staged Cargo resolver and lock guard validate that
                // new edge instead of forcing the old child's overlay on it.
                if replacement.is_some()
                    && let Ok(current_version) = SimpleVersion::parse(&dep_package.version)
                    && matches!(
                        version_req_matches(&declaration.req, &current_version),
                        Ok(false)
                    )
                {
                    unresolved_edges += 1;
                    continue;
                }
                match version_req_matches(&declaration.req, &target.parsed_overlay_version) {
                    Ok(true) => compatible_edges += 1,
                    Err(_) => unparsed_requirements += 1,
                    Ok(false) => incompatible.push(VersionAlignmentFinding {
                        package_name: dep_package.name.clone(),
                        current_version: dep_package.version.clone(),
                        overlay_version: target.overlay_version.clone(),
                        parent_name: parent_package.name.clone(),
                        parent_version: parent_version.clone(),
                        req: declaration.req.clone(),
                    }),
                }
            }
            if declared_dependency_for_resolved_edge(declarations, &dep.name).is_none() {
                // A replacement may remove an old edge. New edges are checked
                // by the subsequent staged Cargo resolver and lock verifier.
                unresolved_edges += 1;
            }
        }
    }

    incompatible.sort_by(|a, b| {
        a.package_name
            .cmp(&b.package_name)
            .then(a.parent_name.cmp(&b.parent_name))
            .then(a.parent_version.cmp(&b.parent_version))
    });
    incompatible.dedup_by(|left, right| {
        left.package_name == right.package_name
            && left.current_version == right.current_version
            && left.overlay_version == right.overlay_version
            && left.parent_name == right.parent_name
            && left.parent_version == right.parent_version
            && left.req == right.req
    });

    Ok(VersionAlignmentReport {
        checked_targets: overlay_targets.len(),
        compatible_edges,
        unresolved_edges,
        unparsed_requirements,
        incompatible,
    })
}

/// Read dependency declarations from normalized Cargo manifests, preserving
/// renamed packages, dependency kinds and target tables. Unmaterialized
/// workspace requirements stay unparsed; Cargo still validates the full staged
/// graph after this diagnostic preflight.
fn overlay_dependency_declarations(source: &str) -> Vec<MetadataDependency> {
    fn string(value: &str) -> Option<String> {
        toml_string_value(value).or_else(|| {
            value
                .trim()
                .strip_prefix('\'')?
                .strip_suffix('\'')
                .map(str::to_owned)
        })
    }
    fn section(table: &str) -> Option<(Option<String>, Option<String>, Option<String>)> {
        let table = table.strip_prefix('[')?.strip_suffix(']')?;
        for (name, kind) in [
            ("dependencies", None),
            ("build-dependencies", Some("build")),
            ("dev-dependencies", Some("dev")),
        ] {
            let (rest, target) = if let Some(rest) = table.strip_prefix(name) {
                (rest, None)
            } else if let Some(target_table) = table.strip_prefix("target.") {
                let marker = format!(".{name}");
                let Some((target, rest)) = target_table.rsplit_once(&marker) else {
                    continue;
                };
                (rest, Some(string(target)?))
            } else {
                continue;
            };
            let alias = if rest.is_empty() {
                None
            } else {
                let alias = rest.strip_prefix('.')?;
                Some(string(alias).unwrap_or_else(|| alias.to_owned()))
            };
            return Some((kind.map(str::to_owned), target, alias));
        }
        None
    }
    let mut tables: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    for line in source.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && line.ends_with(']') {
            tables.push((line.to_owned(), BTreeMap::new()));
        } else if let Some((_, values)) = tables.last_mut()
            && let Some((name, value)) = line.split_once('=')
        {
            values.insert(name.trim().to_owned(), value.trim().to_owned());
        }
    }
    let mut dependencies = Vec::new();
    for (table, values) in tables {
        let Some((kind, target, alias)) = section(&table) else {
            continue;
        };
        let entries = if let Some(alias) = alias {
            vec![(
                alias,
                values.get("version").and_then(|value| string(value)),
                values.get("package").and_then(|value| string(value)),
                values
                    .get("path")
                    .and_then(|value| string(value))
                    .map(PathBuf::from),
            )]
        } else {
            values
                .into_iter()
                .map(|(alias, value)| {
                    let alias = string(&alias).unwrap_or(alias);
                    let version = string(&value).or_else(|| inline_table_string(&value, "version"));
                    let package = inline_table_string(&value, "package");
                    let path = inline_table_path(&value).map(PathBuf::from);
                    (alias, version, package, path)
                })
                .collect()
        };
        for (alias, version, package, path) in entries {
            let name = package.unwrap_or_else(|| alias.clone());
            dependencies.push(MetadataDependency {
                rename: (name != alias).then_some(alias),
                name,
                req: version.unwrap_or_else(|| {
                    if path.is_some() {
                        "*".into()
                    } else {
                        String::new()
                    }
                }),
                path,
                kind: kind.clone(),
                target: target.clone(),
            });
        }
    }
    dependencies
}

#[cfg(test)]
mod selected_overlay_version_alignment_tests {
    use super::*;

    fn report(replacement_req: Option<&str>) -> VersionAlignmentReport {
        let root = env::temp_dir().join(format!(
            "trueos-overlay-alignment-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("replacement")).unwrap();
        let manifest = root.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname=\"quinn\"\nversion=\"0.11.12\"\n",
        )
        .unwrap();
        let metadata: CargoMetadata = serde_json::from_value(serde_json::json!({
            "packages":[
                {"id":"quinn", "name":"quinn", "version":"0.11.12", "manifest_path":manifest,
                 "dependencies":[{"name":"quinn-proto","rename":"proto","req":"^0.11.18","kind":null,"target":null}]},
                {"id":"proto", "name":"quinn-proto", "version":"0.11.19", "dependencies":[]}
            ],
            "resolve":{"root":"quinn","nodes":[
                {"id":"quinn", "deps":[{"name":"proto","pkg":"proto","dep_kinds":[{"kind":null,"target":null}]}]},
                {"id":"proto","deps":[]}
            ]}
        })).unwrap();
        let overlays = replacement_req.map(|req| {
            fs::write(root.join("replacement/Cargo.toml"), format!(
                "[package]\nname=\"quinn\"\nversion=\"0.11.9\"\n[dependencies.proto]\npackage=\"quinn-proto\"\nversion=\"{req}\"\n\
                 [build-dependencies.proto]\npackage=\"quinn-proto\"\nversion=\"=99.0.0\"\n\
                 [target.'cfg(windows)'.dependencies.proto]\npackage=\"quinn-proto\"\nversion=\"=98.0.0\"\n"
            )).unwrap();
            CratePatch::new("quinn", root.join("replacement"))
        }).into_iter().collect::<Vec<_>>();
        let result = source_overlay_version_alignment_from_metadata(
            metadata,
            &manifest,
            &[LockMismatch {
                name: "quinn-proto".into(),
                locked_version: "0.11.19".into(),
                overlay_version: "0.11.14".into(),
            }],
            &overlays,
        )
        .unwrap();
        fs::remove_dir_all(root).unwrap();
        result
    }

    #[test]
    fn replaced_depender_uses_selected_manifest_and_only_matching_kind_and_target() {
        let result = report(Some("0.11.12"));
        assert_eq!(result.compatible_edges, 1);
        assert!(result.incompatible.is_empty());
    }

    #[test]
    fn genuine_incompatibility_in_selected_or_original_depender_still_rejects() {
        for replacement in [None, Some("0.11.18")] {
            let result = report(replacement);
            assert_eq!(result.incompatible.len(), 1);
            assert_eq!(
                result.incompatible[0].parent_version,
                if replacement.is_some() {
                    "0.11.9"
                } else {
                    "0.11.12"
                }
            );
        }
    }

    #[test]
    fn replaced_depender_can_move_to_another_existing_dependency_version_line() {
        let root = env::temp_dir().join(format!(
            "trueos-overlay-version-line-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("replacement")).unwrap();
        let manifest = root.join("Cargo.toml");
        fs::write(&manifest, "[package]\nname=\"app\"\nversion=\"0.1.0\"\n").unwrap();
        fs::write(root.join("replacement/Cargo.toml"),
            "[package]\nname=\"quinn-proto\"\nversion=\"0.11.14\"\n[dependencies.getrandom]\nversion=\"0.3\"\n").unwrap();
        let metadata: CargoMetadata = serde_json::from_value(serde_json::json!({
            "packages":[
                {"id":"app", "name":"app", "version":"0.1.0", "manifest_path":manifest,
                 "dependencies":[
                    {"name":"quinn-proto", "req":"0.11", "rename":null},
                    {"name":"getrandom", "req":"0.3", "rename":"getrandom_03"},
                    {"name":"getrandom", "req":"0.4", "rename":"getrandom_04"}
                 ]},
                {"id":"proto", "name":"quinn-proto", "version":"0.11.19",
                 "dependencies":[{"name":"getrandom", "req":"0.4", "rename":null}]},
                {"id":"random03", "name":"getrandom", "version":"0.3.4", "dependencies":[]},
                {"id":"random04", "name":"getrandom", "version":"0.4.2", "dependencies":[]}
            ],
            "resolve":{"root":"app", "nodes":[
                {"id":"app", "deps":[
                    {"name":"quinn_proto", "pkg":"proto", "dep_kinds":[]},
                    {"name":"getrandom_03", "pkg":"random03", "dep_kinds":[]},
                    {"name":"getrandom_04", "pkg":"random04", "dep_kinds":[]}
                ]},
                {"id":"proto", "deps":[{"name":"getrandom", "pkg":"random04", "dep_kinds":[]}]},
                {"id":"random03", "deps":[]}, {"id":"random04", "deps":[]}
            ]}
        }))
        .unwrap();
        let result = source_overlay_version_alignment_from_metadata(
            metadata,
            &manifest,
            &[
                LockMismatch {
                    name: "quinn-proto".into(),
                    locked_version: "0.11.19".into(),
                    overlay_version: "0.11.14".into(),
                },
                LockMismatch {
                    name: "getrandom".into(),
                    locked_version: "0.4.2".into(),
                    overlay_version: "0.4.3".into(),
                },
            ],
            &[CratePatch::new("quinn-proto", root.join("replacement"))],
        )
        .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            result.incompatible.is_empty(),
            "selected getrandom 0.3 must not be checked against the old 0.4 edge"
        );
        assert_eq!(result.compatible_edges, 2);
        assert_eq!(result.unresolved_edges, 1);
    }

    #[test]
    fn declarations_cover_inline_aliases_and_normal_build_dev_target_tables() {
        let declarations = overlay_dependency_declarations(
            "[dependencies]\nproto_alias={package=\"quinn-proto\",version=\"0.11.12\"}\n\
             [build-dependencies.proto]\npackage=\"quinn-proto\"\nversion=\"0.11.13\"\n\
             [target.'cfg(unix)'.dev-dependencies.proto]\npackage=\"quinn-proto\"\nversion=\"0.11.14\"\n",
        );
        assert_eq!(declarations.len(), 3);
        assert_eq!(declarations[0].rename.as_deref(), Some("proto_alias"));
        assert_eq!(declarations[1].kind.as_deref(), Some("build"));
        assert_eq!(declarations[2].kind.as_deref(), Some("dev"));
        assert_eq!(declarations[2].target.as_deref(), Some("cfg(unix)"));
    }
}

fn cargo_metadata(app_dir: &Path, manifest_path: &Path) -> Result<CargoMetadata, String> {
    cargo_metadata_with_lock_policy(app_dir, manifest_path, true)
}

/// Overlay selection needs the resolved versions, including on a first build.
/// Resolve only an absent lock; existing pins must reach the normal locked
/// metadata checks without being updated or replaced by this preparation step.
fn ensure_app_lockfile(app_dir: &Path, manifest_path: &Path) -> Result<(), String> {
    let lock = app_lockfile(app_dir);
    match fs::metadata(&lock) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot inspect app lockfile {}: {error}",
                lock.display()
            ));
        }
    }
    cargo_metadata_with_lock_policy(app_dir, manifest_path, false)
        .map_err(|error| format!("cannot prepare app lockfile {}: {error}", lock.display()))?;
    if !lock.is_file() {
        return Err(format!(
            "cargo metadata did not create app lockfile {}",
            lock.display()
        ));
    }
    Ok(())
}

fn cargo_metadata_with_lock_policy(
    app_dir: &Path,
    manifest_path: &Path,
    locked: bool,
) -> Result<CargoMetadata, String> {
    let mut metadata = toolchain::cargo_command();
    if let Some(manifest_dir) = manifest_path.parent() {
        metadata.current_dir(manifest_dir);
    } else {
        metadata.current_dir(app_dir);
    }
    metadata
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--manifest-path")
        .arg(manifest_path);
    if locked {
        metadata.arg("--locked");
    }
    let output = metadata
        .output()
        .map_err(|err| format!("cargo metadata failed to start: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            return Err(format!(
                "cargo metadata failed with status {}",
                output.status
            ));
        }
        return Err(format!("cargo metadata failed: {stderr}"));
    }

    serde_json::from_slice(&output.stdout)
        .map_err(|err| format!("failed to parse cargo metadata JSON: {err}"))
}

#[cfg(test)]
mod app_lock_bootstrap_tests {
    use super::*;

    fn fixture(name: &str, workspace_member: bool) -> (PathBuf, PathBuf) {
        let root = env::temp_dir().join(format!(
            "blueprint-lock-bootstrap-{name}-{}",
            std::process::id()
        ));
        reset_dir(&root).unwrap();
        let app = if workspace_member {
            root.join("app")
        } else {
            root.clone()
        };
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(app.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname=\"bootstrap-app\"\nversion=\"0.1.0\"\nedition=\"2024\"\n",
        )
        .unwrap();
        if workspace_member {
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers=[\"app\"]\nresolver=\"3\"\n",
            )
            .unwrap();
        }
        (root, app)
    }

    #[test]
    fn first_build_resolves_versions_before_overlay_selection() {
        let (root, app) = fixture("standalone", false);
        let manifest = app.join("Cargo.toml");
        assert!(!app_lockfile(&app).exists());
        ensure_app_lockfile(&app, &manifest).unwrap();
        let packages = lock_packages(&app_lockfile(&app)).unwrap();
        assert!(
            packages
                .iter()
                .any(|package| package.name == "bootstrap-app" && package.version == "0.1.0")
        );
        assert!(!cargo_metadata(&app, &manifest).unwrap().packages.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn member_bootstrap_uses_owning_workspace_lock() {
        let (root, app) = fixture("member", true);
        let manifest = app.join("Cargo.toml");
        ensure_app_lockfile(&app, &manifest).unwrap();
        assert_eq!(app_lockfile(&app), root.join("Cargo.lock"));
        assert!(root.join("Cargo.lock").is_file());
        assert!(!app.join("Cargo.lock").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_pins_are_not_updated_even_if_manifest_needs_resolution() {
        let (root, app) = fixture("pins", false);
        let manifest = app.join("Cargo.toml");
        ensure_app_lockfile(&app, &manifest).unwrap();
        let lock = fs::read(app_lockfile(&app)).unwrap();
        fs::write(
            &manifest,
            "[package]\nname=\"bootstrap-app\"\nversion=\"0.2.0\"\nedition=\"2024\"\n",
        )
        .unwrap();
        ensure_app_lockfile(&app, &manifest).unwrap();
        assert_eq!(fs::read(app_lockfile(&app)).unwrap(), lock);
        let error = cargo_metadata(&app, &manifest)
            .err()
            .expect("locked metadata must reject stale pins");
        assert!(error.contains("lock"), "{error}");
        assert_eq!(fs::read(app_lockfile(&app)).unwrap(), lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_initial_resolution_names_the_missing_lock_and_manifest_error() {
        let (root, app) = fixture("failure", false);
        let manifest = app.join("Cargo.toml");
        fs::write(&manifest, "[package]\nname=\"bootstrap-app\"\nversion=\"0.1.0\"\n[dependencies]\nmissing={path=\"absent\"}\n").unwrap();
        let error = ensure_app_lockfile(&app, &manifest).unwrap_err();
        assert!(error.contains("cannot prepare app lockfile"), "{error}");
        assert!(
            error.contains(app_lockfile(&app).to_str().unwrap()),
            "{error}"
        );
        assert!(error.contains("absent"), "{error}");
        assert!(!app_lockfile(&app).exists());
        fs::remove_dir_all(root).unwrap();
    }
}

fn cargo_metadata_for_rustc_payload(
    manifest_path: &Path,
    target_spec: &Path,
    source_overlay: &[CratePatch],
    no_default_features: bool,
    features: &[String],
) -> Result<CargoMetadata, String> {
    let mut metadata = toolchain::cargo_command();
    if let Some(manifest_dir) = manifest_path.parent() {
        metadata.current_dir(manifest_dir);
    }
    metadata
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--locked")
        .arg("-Z")
        .arg("json-target-spec")
        .arg("--filter-platform")
        .arg(target_spec)
        .arg("--manifest-path")
        .arg(manifest_path);
    push_source_overlay_configs(&mut metadata, source_overlay);
    if no_default_features {
        metadata.arg("--no-default-features");
    }
    if !features.is_empty() {
        metadata.arg("--features").arg(features.join(","));
    }
    metadata.env("RUSTC_BOOTSTRAP_SYNTHETIC_TARGET", "1");

    let output = metadata
        .output()
        .map_err(|err| format!("rustc payload cargo metadata failed to start: {err}"))?;
    let notes = write_filtered_cargo_output("rustc payload cargo metadata", &[], &output.stderr)?;
    print_cargo_output_notes("rustc payload cargo metadata", &notes);
    if !output.status.success() {
        return Err(format!(
            "rustc payload cargo metadata failed with status {}",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|err| format!("failed to parse rustc payload cargo metadata JSON: {err}"))
}

fn build_isolated_rustc_payload(
    metadata: &CargoMetadata,
    requested_roots: &[String],
    work_dir: &Path,
    cargo_target_dir: &Path,
    target_spec: &Path,
    target_name: &str,
    cargo_profile: CargoProfile,
    source_overlay: &[CratePatch],
) -> Result<IsolatedRustcPayloadBuild, String> {
    let dependencies = rustc_payload_dependencies(metadata, requested_roots)?;
    let payload_dir = work_dir.join("rustc-payload-min");
    fs::create_dir_all(&payload_dir).map_err(io_string)?;
    let manifest_path = payload_dir.join("Cargo.toml");
    let source_path = payload_dir.join("lib.rs");

    let mut manifest = String::from(
        "[package]\n\
         name = \"trueos-rustc-payload-min\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\n\
         [lib]\n\
         path = \"lib.rs\"\n\n\
         [workspace]\n\n\
         [dependencies]\n",
    );
    for dependency in &dependencies {
        manifest.push_str(&toml_string(&dependency.alias));
        manifest.push_str(" = { package = ");
        manifest.push_str(&toml_string(&dependency.package_name));
        manifest.push_str(", version = ");
        manifest.push_str(&toml_string(&format!("={}", dependency.version)));
        if let Some(path) = &dependency.path {
            manifest.push_str(", path = ");
            manifest.push_str(&toml_string(path.to_string_lossy().as_ref()));
        }
        manifest.push_str(", default-features = false");
        if !dependency.features.is_empty() {
            manifest.push_str(", features = [");
            for (index, feature) in dependency.features.iter().enumerate() {
                if index > 0 {
                    manifest.push_str(", ");
                }
                manifest.push_str(&toml_string(feature));
            }
            manifest.push(']');
        }
        manifest.push_str(" }\n");
    }
    fs::write(&manifest_path, manifest).map_err(io_string)?;
    fs::write(
        &source_path,
        "#![no_std]\n\n// Dependency-only crate used to authenticate the compiler payload graph.\n",
    )
    .map_err(io_string)?;

    let payload_target_dir = cargo_target_dir.join("rustc-payload-min");
    fs::create_dir_all(&payload_target_dir).map_err(io_string)?;
    let deps_dir = payload_target_dir
        .join(target_name)
        .join(cargo_profile.target_subdir())
        .join("deps");
    let mut cargo = toolchain::cargo_command();
    cargo
        .current_dir(&payload_dir)
        .arg("rustc")
        .arg("--message-format=json-render-diagnostics")
        .arg("-Z")
        .arg("build-std=core,compiler_builtins,alloc")
        .arg("-Z")
        .arg("json-target-spec")
        .arg("--target")
        .arg(target_spec)
        .arg("--manifest-path")
        .arg(&manifest_path)
        .arg("--lib");
    push_source_overlay_configs(&mut cargo, source_overlay);
    push_extra_rustflags(&mut cargo, BLUEPRINT_RUSTFLAGS);
    push_bindgen_clang_args(&mut cargo);
    push_trueos_cc_flags(&mut cargo);
    cargo.env("RUSTC_BOOTSTRAP_SYNTHETIC_TARGET", "1");
    cargo.env("CARGO_TARGET_DIR", &payload_target_dir);
    toolchain::configure_rustc_bootstrap_env(&mut cargo, target_name)?;
    match cargo_profile {
        CargoProfile::Dev => {}
        CargoProfile::Release => {
            cargo.arg("--release");
        }
        CargoProfile::Bringup => {
            cargo.arg("--profile").arg("bringup");
        }
    }
    cargo.arg("--").arg("-Zno-link").arg("--emit=metadata");

    println!(
        "trueos-blueprint: isolated rustc payload roots={} build-std=core,compiler_builtins,alloc",
        requested_roots.join(",")
    );
    println!(
        "trueos-blueprint: isolated rustc payload cache: {}",
        payload_target_dir.display()
    );
    let artifacts =
        run_cargo_rustc_command(&mut cargo, "isolated rustc payload cargo rustc", &deps_dir)?;
    if !deps_dir.is_dir() {
        return Err(format!(
            "missing isolated rustc payload deps dir: {}",
            deps_dir.display()
        ));
    }

    Ok(IsolatedRustcPayloadBuild {
        manifest_path,
        artifacts,
    })
}

fn rustc_payload_dependencies(
    metadata: &CargoMetadata,
    requested_roots: &[String],
) -> Result<Vec<RustcPayloadDependency>, String> {
    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or_else(|| "cargo metadata returned no resolve graph for rustc payload".to_owned())?;
    let root_id = resolve
        .root
        .as_deref()
        .ok_or_else(|| "cargo metadata returned no root package for rustc payload".to_owned())?;
    let root_node = resolve
        .nodes
        .iter()
        .find(|node| node.id == root_id)
        .ok_or_else(|| format!("cargo metadata omitted root node {root_id}"))?;
    let root_package = metadata
        .packages
        .iter()
        .find(|package| package.id == root_id)
        .ok_or_else(|| format!("cargo metadata omitted root package {root_id}"))?;

    let mut dependencies = Vec::with_capacity(requested_roots.len());
    for requested in requested_roots {
        let alias = cargo_extern_name(requested);
        let mut resolved_matches = root_node.deps.iter().filter(|dependency| {
            metadata_dependency_is_normal(dependency)
                && cargo_extern_name(&dependency.name) == alias
        });
        let Some(resolved) = resolved_matches.next() else {
            return Err(format!(
                "rustc payload dependency `{requested}` is not an active normal dependency \
                 of Cargo root {root_id}"
            ));
        };
        if resolved_matches.any(|candidate| candidate.pkg != resolved.pkg) {
            return Err(format!(
                "rustc payload dependency alias `{requested}` resolves ambiguously from \
                 Cargo root {root_id}"
            ));
        }
        let declaration = root_package
            .dependencies
            .iter()
            .find(|dependency| {
                cargo_extern_name(dependency_display_name(dependency))
                    == cargo_extern_name(&resolved.name)
            })
            .ok_or_else(|| {
                format!(
                    "cargo metadata omitted the declaration for rustc payload dependency \
                     `{requested}` on root package {root_id}"
                )
            })?;
        let package = metadata
            .packages
            .iter()
            .find(|package| package.id == resolved.pkg)
            .ok_or_else(|| {
                format!(
                    "cargo metadata omitted resolved rustc payload package {}",
                    resolved.pkg
                )
            })?;
        let node = resolve
            .nodes
            .iter()
            .find(|node| node.id == resolved.pkg)
            .ok_or_else(|| {
                format!(
                    "cargo metadata omitted resolved rustc payload node {}",
                    resolved.pkg
                )
            })?;
        let mut features = node
            .features
            .iter()
            .filter(|feature| package.features.contains_key(feature.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        features.sort();
        features.dedup();
        dependencies.push(RustcPayloadDependency {
            alias: requested.clone(),
            package_name: package.name.clone(),
            version: package.version.clone(),
            path: declaration.path.clone(),
            features,
        });
    }
    dependencies.sort_by(|left, right| left.alias.cmp(&right.alias));
    Ok(dependencies)
}

fn metadata_dependency_is_normal(dependency: &MetadataNodeDep) -> bool {
    dependency.dep_kinds.is_empty() || dependency.dep_kinds.iter().any(|kind| kind.kind.is_none())
}

fn cargo_extern_name(name: &str) -> String {
    name.replace('-', "_")
}

fn select_rustc_payload(
    metadata: &CargoMetadata,
    requested_roots: &[String],
    target_artifacts: &[cargo_output::CargoTargetMetadataArtifact],
) -> Result<RustcPayloadSelection, String> {
    if requested_roots.is_empty() {
        return Ok(RustcPayloadSelection::default());
    }

    let resolve = metadata
        .resolve
        .as_ref()
        .ok_or_else(|| "cargo metadata returned no resolve graph for rustc payload".to_owned())?;
    let root_id = resolve
        .root
        .as_deref()
        .ok_or_else(|| "cargo metadata returned no root package for rustc payload".to_owned())?;
    let nodes = resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect::<HashMap<_, _>>();
    let root = nodes
        .get(root_id)
        .copied()
        .ok_or_else(|| format!("cargo metadata omitted root node {root_id}"))?;

    let mut direct_packages = Vec::with_capacity(requested_roots.len());
    for requested in requested_roots {
        let alias = cargo_extern_name(requested);
        let mut matches = root.deps.iter().filter(|dependency| {
            metadata_dependency_is_normal(dependency)
                && cargo_extern_name(&dependency.name) == alias
        });
        let Some(dependency) = matches.next() else {
            return Err(format!(
                "rustc payload dependency `{requested}` is not an active normal dependency \
                 of Cargo root {root_id}"
            ));
        };
        if matches.any(|candidate| candidate.pkg != dependency.pkg) {
            return Err(format!(
                "rustc payload dependency alias `{requested}` resolves ambiguously from \
                 Cargo root {root_id}"
            ));
        }
        direct_packages.push((alias, dependency.pkg.as_str()));
    }

    let mut reachable = BTreeSet::new();
    let mut pending = direct_packages
        .iter()
        .map(|(_, package_id)| *package_id)
        .collect::<Vec<_>>();
    while let Some(package_id) = pending.pop() {
        if !reachable.insert(package_id) {
            continue;
        }
        let Some(node) = nodes.get(package_id).copied() else {
            continue;
        };
        pending.extend(
            node.deps
                .iter()
                .filter(|dependency| metadata_dependency_is_normal(dependency))
                .map(|dependency| dependency.pkg.as_str()),
        );
    }

    let artifacts = target_artifacts
        .iter()
        .filter(|artifact| reachable.contains(artifact.package_id.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let mut direct_externs = Vec::with_capacity(direct_packages.len());
    for (alias, package_id) in direct_packages {
        let mut matches = artifacts
            .iter()
            .filter(|artifact| artifact.package_id == package_id);
        let Some(artifact) = matches.next() else {
            return Err(format!(
                "rustc payload dependency `{alias}` ({package_id}) produced no target rmeta; \
                 direct proc-macro and host-only dependencies are unsupported"
            ));
        };
        if matches.next().is_some() {
            return Err(format!(
                "rustc payload dependency `{alias}` ({package_id}) produced multiple target \
                 rmeta artifacts; refusing to guess its library target"
            ));
        }
        direct_externs.push(RustcPayloadDirectExtern {
            alias,
            crate_name: artifact.crate_name.clone(),
            path: artifact.path.clone(),
        });
    }

    for direct in &direct_externs {
        if direct.alias != direct.crate_name
            && artifacts
                .iter()
                .any(|artifact| artifact.crate_name == direct.alias && artifact.path != direct.path)
        {
            return Err(format!(
                "rustc payload alias `{}` collides with a different closure crate name; \
                 exact extern lookup would be ambiguous",
                direct.alias
            ));
        }
    }

    Ok(RustcPayloadSelection {
        direct_externs,
        artifacts,
    })
}

fn dependency_display_name(dependency: &MetadataDependency) -> &str {
    dependency.rename.as_deref().unwrap_or(&dependency.name)
}

fn declared_dependency_for_resolved_edge<'a>(
    dependencies: &'a [MetadataDependency],
    resolved_name: &str,
) -> Option<&'a MetadataDependency> {
    dependencies
        .iter()
        .find(|dependency| dependency_display_name(dependency).replace('-', "_") == resolved_name)
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct SimpleVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

impl SimpleVersion {
    fn parse(value: &str) -> Result<Self, String> {
        let core = value
            .split_once('+')
            .map(|(prefix, _)| prefix)
            .unwrap_or(value)
            .split_once('-')
            .map(|(prefix, _)| prefix)
            .unwrap_or(value);
        let mut parts = core.split('.');
        let major = parse_u64_component(parts.next(), value)?;
        let minor = parse_u64_component(parts.next(), value)?;
        let patch = parse_u64_component(parts.next(), value)?;
        if parts.next().is_some() {
            return Err(format!("unsupported version `{value}`"));
        }
        Ok(Self {
            major,
            minor,
            patch,
        })
    }
}

struct ReqVersion {
    major: u64,
    minor: Option<u64>,
    patch: Option<u64>,
}

fn version_req_matches(req: &str, version: &SimpleVersion) -> Result<bool, String> {
    if req.contains("||") {
        return Err(format!("unsupported disjunctive requirement `{req}`"));
    }

    for raw_token in req.split(',') {
        let token = raw_token.trim();
        if token.is_empty() || token == "*" {
            continue;
        }
        if !requirement_token_matches(token, version)? {
            return Ok(false);
        }
    }

    Ok(true)
}

fn requirement_token_matches(token: &str, version: &SimpleVersion) -> Result<bool, String> {
    if let Some(rest) = token.strip_prefix(">=") {
        return Ok(version >= &req_lower_bound(&parse_req_version(rest.trim(), token)?));
    }
    if let Some(rest) = token.strip_prefix("<=") {
        return Ok(version <= &req_lower_bound(&parse_req_version(rest.trim(), token)?));
    }
    if let Some(rest) = token.strip_prefix('>') {
        return Ok(version > &req_lower_bound(&parse_req_version(rest.trim(), token)?));
    }
    if let Some(rest) = token.strip_prefix('<') {
        return Ok(version < &req_lower_bound(&parse_req_version(rest.trim(), token)?));
    }
    if let Some(rest) = token.strip_prefix('=') {
        return Ok(exact_req_matches(
            version,
            &parse_req_version(rest.trim(), token)?,
        ));
    }
    if let Some(rest) = token.strip_prefix('^') {
        return Ok(caret_req_matches(
            version,
            &parse_req_version(rest.trim(), token)?,
        ));
    }
    if let Some(rest) = token.strip_prefix('~') {
        return Ok(tilde_req_matches(
            version,
            &parse_req_version(rest.trim(), token)?,
        ));
    }
    if token.contains('*') || token.contains('x') || token.contains('X') {
        return Ok(wildcard_req_matches(version, &parse_req_prefix(token)?));
    }
    Ok(caret_req_matches(
        version,
        &parse_req_version(token, token)?,
    ))
}

fn exact_req_matches(version: &SimpleVersion, req: &ReqVersion) -> bool {
    version.major == req.major
        && req.minor.is_none_or(|minor| version.minor == minor)
        && req.patch.is_none_or(|patch| version.patch == patch)
}

fn wildcard_req_matches(version: &SimpleVersion, req: &ReqVersion) -> bool {
    version.major == req.major
        && req.minor.is_none_or(|minor| version.minor == minor)
        && req.patch.is_none_or(|patch| version.patch == patch)
}

fn caret_req_matches(version: &SimpleVersion, req: &ReqVersion) -> bool {
    let lower = req_lower_bound(req);
    version >= &lower && version < &caret_upper_bound(req)
}

fn tilde_req_matches(version: &SimpleVersion, req: &ReqVersion) -> bool {
    let lower = req_lower_bound(req);
    version >= &lower && version < &tilde_upper_bound(req)
}

fn req_lower_bound(req: &ReqVersion) -> SimpleVersion {
    SimpleVersion {
        major: req.major,
        minor: req.minor.unwrap_or(0),
        patch: req.patch.unwrap_or(0),
    }
}

fn caret_upper_bound(req: &ReqVersion) -> SimpleVersion {
    if req.major > 0 {
        return SimpleVersion {
            major: req.major + 1,
            minor: 0,
            patch: 0,
        };
    }

    let Some(minor) = req.minor else {
        return SimpleVersion {
            major: 1,
            minor: 0,
            patch: 0,
        };
    };

    if minor > 0 {
        return SimpleVersion {
            major: 0,
            minor: minor + 1,
            patch: 0,
        };
    }

    let Some(patch) = req.patch else {
        return SimpleVersion {
            major: 0,
            minor: 1,
            patch: 0,
        };
    };

    SimpleVersion {
        major: 0,
        minor: 0,
        patch: patch + 1,
    }
}

fn tilde_upper_bound(req: &ReqVersion) -> SimpleVersion {
    match req.minor {
        Some(minor) => SimpleVersion {
            major: req.major,
            minor: minor + 1,
            patch: 0,
        },
        None => SimpleVersion {
            major: req.major + 1,
            minor: 0,
            patch: 0,
        },
    }
}

fn parse_req_version(value: &str, original: &str) -> Result<ReqVersion, String> {
    let core = value
        .split_once('+')
        .map(|(prefix, _)| prefix)
        .unwrap_or(value)
        .split_once('-')
        .map(|(prefix, _)| prefix)
        .unwrap_or(value)
        .trim();
    let parts = core.split('.').collect::<Vec<_>>();
    if parts.is_empty() || parts.len() > 3 {
        return Err(format!("unsupported requirement `{original}`"));
    }
    let major = parse_req_component(parts.first().copied(), original)?;
    let minor = parse_optional_req_component(parts.get(1).copied(), original)?;
    let patch = parse_optional_req_component(parts.get(2).copied(), original)?;
    Ok(ReqVersion {
        major,
        minor,
        patch,
    })
}

fn parse_req_prefix(token: &str) -> Result<ReqVersion, String> {
    let mut major = None;
    let mut minor = None;
    let mut patch = None;
    for (index, part) in token.split('.').enumerate() {
        if part == "*" || part == "x" || part == "X" {
            break;
        }
        match index {
            0 => major = Some(parse_req_component(Some(part), token)?),
            1 => minor = Some(parse_req_component(Some(part), token)?),
            2 => patch = Some(parse_req_component(Some(part), token)?),
            _ => return Err(format!("unsupported requirement `{token}`")),
        }
    }
    Ok(ReqVersion {
        major: major.ok_or_else(|| format!("unsupported requirement `{token}`"))?,
        minor,
        patch,
    })
}

fn parse_u64_component(component: Option<&str>, original: &str) -> Result<u64, String> {
    let value = component.ok_or_else(|| format!("unsupported version `{original}`"))?;
    value
        .parse::<u64>()
        .map_err(|_| format!("unsupported version `{original}`"))
}

fn parse_req_component(component: Option<&str>, original: &str) -> Result<u64, String> {
    let value = component.ok_or_else(|| format!("unsupported requirement `{original}`"))?;
    value
        .parse::<u64>()
        .map_err(|_| format!("unsupported requirement `{original}`"))
}

fn parse_optional_req_component(
    component: Option<&str>,
    original: &str,
) -> Result<Option<u64>, String> {
    match component {
        Some("*") | Some("x") | Some("X") => Ok(None),
        Some(value) => value
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("unsupported requirement `{original}`")),
        None => Ok(None),
    }
}

fn source_overlay_lock_mismatches(
    app_dir: &Path,
    source_overlay: &[CratePatch],
) -> Result<Vec<LockMismatch>, String> {
    let lock_path = app_lockfile(app_dir);
    if !lock_path.is_file() {
        return Ok(Vec::new());
    }

    let lock_packages = lock_package_versions(&lock_path)?;
    let mut out = Vec::new();
    for patch in source_overlay {
        let Some(overlay_version) = package_version(&patch.path.join("Cargo.toml"))? else {
            continue;
        };
        let has_matching_locked_version = lock_packages.iter().any(|(name, locked_version)| {
            name == &patch.name && locked_version == &overlay_version
        });
        if has_matching_locked_version {
            continue;
        }
        for (name, locked_version) in &lock_packages {
            if name == &patch.name && locked_version != &overlay_version {
                if !cargo_semver_same_line(locked_version, &overlay_version) {
                    continue;
                }
                out.push(LockMismatch {
                    name: name.clone(),
                    locked_version: locked_version.clone(),
                    overlay_version: overlay_version.clone(),
                });
            }
        }
    }
    Ok(out)
}

fn lock_package_versions(lock_path: &Path) -> Result<Vec<(String, String)>, String> {
    Ok(lock_packages(lock_path)?
        .into_iter()
        .map(|package| (package.name, package.version))
        .collect())
}

fn lock_packages(lock_path: &Path) -> Result<Vec<LockedPackage>, String> {
    let cargo_lock = fs::read_to_string(lock_path).map_err(io_string)?;
    let mut out = Vec::new();
    let mut in_package = false;
    let mut in_dependencies = false;
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut source: Option<String> = None;
    let mut dependencies = Vec::new();

    for line in cargo_lock.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            if in_package && let (Some(name), Some(version)) = (name.take(), version.take()) {
                out.push(LockedPackage {
                    name,
                    version,
                    source: source.take(),
                    dependencies,
                });
            }
            in_package = true;
            in_dependencies = false;
            name = None;
            version = None;
            source = None;
            dependencies = Vec::new();
            continue;
        }
        if trimmed.starts_with('[') && trimmed != "]" {
            if in_package && let (Some(name), Some(version)) = (name.take(), version.take()) {
                out.push(LockedPackage {
                    name,
                    version,
                    source: source.take(),
                    dependencies: std::mem::take(&mut dependencies),
                });
            }
            in_package = false;
            in_dependencies = false;
            continue;
        }
        if !in_package {
            continue;
        }
        if in_dependencies {
            if trimmed == "]" {
                in_dependencies = false;
                continue;
            }
            if let Some(dep) = lock_dependency_name(trimmed) {
                dependencies.push(dep);
            }
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            match key.trim() {
                "name" => name = toml_string_value(value.trim()),
                "version" => version = toml_string_value(value.trim()),
                "source" => source = toml_string_value(value.trim()),
                "dependencies" if value.trim() == "[" => in_dependencies = true,
                _ => {}
            }
        }
    }

    if in_package && let (Some(name), Some(version)) = (name, version) {
        out.push(LockedPackage {
            name,
            version,
            source,
            dependencies,
        });
    }
    Ok(out)
}

fn lock_dependency_name(line: &str) -> Option<String> {
    let value = line.trim().trim_end_matches(',');
    let dep = toml_string_value(value)?;
    let name = dep.split_whitespace().next()?;
    Some(name.to_string())
}

fn package_version(manifest_path: &Path) -> Result<Option<String>, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_package = false;
    let mut inherited = false;
    let mut workspace = None;
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            match key.trim() {
                "version" => return Ok(toml_string_value(value.trim())),
                "version.workspace" => inherited = value.trim() == "true",
                "workspace" => workspace = toml_string_value(value.trim()),
                _ => {}
            }
        }
    }
    if inherited {
        let directory = manifest_path.parent().unwrap_or(manifest_path);
        let candidates = match workspace {
            Some(path) => vec![directory.join(path).join("Cargo.toml")],
            None => directory
                .ancestors()
                .map(|dir| dir.join("Cargo.toml"))
                .collect(),
        };
        for candidate in candidates {
            if !candidate.is_file() {
                continue;
            }
            let source = fs::read_to_string(&candidate).map_err(io_string)?;
            let mut in_workspace_package = false;
            for line in source.lines() {
                let trimmed = line.split('#').next().unwrap_or("").trim();
                if trimmed.starts_with('[') {
                    in_workspace_package = trimmed == "[workspace.package]";
                } else if in_workspace_package
                    && let Some((key, value)) = trimmed.split_once('=')
                    && key.trim() == "version"
                    && let Some(version) = toml_string_value(value)
                {
                    return Ok(Some(version));
                }
            }
        }
        return Err(format!(
            "cannot resolve inherited package version in {}",
            manifest_path.display()
        ));
    }
    Ok(None)
}

fn copy_app_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(io_string)?;
    for entry in fs::read_dir(from).map_err(io_string)? {
        let entry = entry.map_err(io_string)?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if matches!(name_str, ".git" | "target" | "dist") {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let file_type = entry.file_type().map_err(io_string)?;
        if file_type.is_dir() {
            copy_app_tree(&src, &dst)?;
        } else if file_type.is_file() {
            fs::copy(&src, &dst).map_err(io_string)?;
        } else if file_type.is_symlink()
            && let Ok(target) = fs::read_link(&src)
        {
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, dst).map_err(io_string)?;
        }
    }
    Ok(())
}

fn link_blueprint_siblings_for_staged_app(app_dir: &Path, work_dir: &Path) -> Result<(), String> {
    let blueprint_root = blueprint_root(app_dir).unwrap_or_else(|| app_dir.to_path_buf());
    let staging_root = work_dir.parent().unwrap_or(work_dir);
    let app_target_root = app_dir.join("target");

    link_staged_sibling(&staging_root.join("api"), &blueprint_root.join("api"))?;
    link_staged_sibling(&staging_root.join("vendor"), &blueprint_root.join("vendor"))?;
    link_staged_sibling(&staging_root.join("crates"), &blueprint_root.join("crates"))?;
    link_staged_sibling(
        &app_target_root.join("crates"),
        &blueprint_root.join("crates"),
    )?;

    if let Some(kernel_manifest) = trueos_kernel_manifest(app_dir)
        && let Some(kernel_root) = kernel_manifest.parent()
    {
        link_staged_sibling(&staging_root.join("TRUEOS"), kernel_root)?;
    }

    Ok(())
}

fn link_staged_sibling(link: &Path, target: &Path) -> Result<(), String> {
    if !target.exists() {
        return Ok(());
    }

    if let Ok(metadata) = fs::symlink_metadata(link) {
        let file_type = metadata.file_type();
        if file_type.is_symlink()
            && let Ok(existing_target) = fs::read_link(link)
            && existing_target == target
        {
            return Ok(());
        }

        if file_type.is_dir() && !file_type.is_symlink() {
            fs::remove_dir_all(link).map_err(io_string)?;
        } else {
            fs::remove_file(link).map_err(io_string)?;
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map_err(io_string)?;
    }
    Ok(())
}

fn push_source_overlay_configs(cmd: &mut Command, source_overlay: &[CratePatch]) {
    for patch in source_overlay {
        if patch.key != patch.name {
            cmd.arg("--config").arg(format!(
                "patch.crates-io.{}.package={}",
                patch.key,
                toml_string(&patch.name)
            ));
        }
        cmd.arg("--config").arg(format!(
            "patch.crates-io.{}.path={}",
            patch.key,
            toml_string(&patch.path.to_string_lossy())
        ));
    }
}

fn trueos_kernel_manifest(app_dir: &Path) -> Option<PathBuf> {
    if let Some(root) = env::var_os("TRUEOS_BLUEPRINT_KERNEL_ROOT") {
        let candidate = PathBuf::from(root).join("Cargo.toml");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let blueprint_root = blueprint_root(app_dir)?;
    let candidate = blueprint_root.parent()?.join("TRUEOS").join("Cargo.toml");
    if candidate.is_file() && package_name(&candidate).ok().as_deref() == Some("TRUEOS") {
        return Some(candidate);
    }

    None
}

fn strip_manifest_patch_section(manifest_path: &Path) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut out = String::with_capacity(cargo_toml.len());
    let mut in_patch = false;

    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_patch = trimmed == "[patch.crates-io]";
            if in_patch {
                out.push_str("[patch.crates-io]\n");
                continue;
            }
        }
        if in_patch
            && !trimmed.starts_with("glutin =")
            && !trimmed.starts_with("raw-window-handle =")
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }

    fs::write(manifest_path, out).map_err(io_string)
}

fn materialize_staged_workspace_patches(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<(), String> {
    let Some((workspace_root, workspace_manifest)) = app_workspace_manifest(app_dir) else {
        return Ok(());
    };
    let workspace = fs::read_to_string(workspace_manifest).map_err(io_string)?;
    let mut in_patch = false;
    let mut patches = Vec::new();
    for line in workspace.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_patch = trimmed == "[patch.crates-io]";
            continue;
        }
        if !in_patch {
            continue;
        }
        if let Some((dependency, path)) = inline_dependency_name_and_path(line)
            && matches!(dependency, "glutin" | "raw-window-handle")
        {
            if let Some(patch) = rewrite_dependency_path(line, &dependency, &path, &workspace_root)
            {
                patches.push(patch);
            }
        }
    }
    if patches.is_empty() {
        return Ok(());
    }

    let mut staged = fs::read_to_string(manifest_path).map_err(io_string)?;
    if !staged.ends_with('\n') {
        staged.push('\n');
    }
    merge_staged_patches(&mut staged, &patches);
    fs::write(manifest_path, staged).map_err(io_string)
}

// A standalone app can already contain audited patches. Only entries in the
// patch table count: a normal dependency with the same name is independent.
fn merge_staged_patches(staged: &mut String, patches: &[String]) {
    let mut in_patch = false;
    let mut existing = Vec::new();
    for line in staged.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_patch = trimmed == "[patch.crates-io]";
        } else if in_patch {
            if let Some((name, _)) = trimmed.split_once('=') {
                existing.push(name.trim().to_owned());
            }
        }
    }
    let missing: Vec<_> = patches
        .iter()
        .filter(|patch| {
            let name = patch.split('=').next().unwrap().trim();
            !existing.iter().any(|entry| entry == name)
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        return;
    }
    let payload = format!("{}\n", missing.join("\n"));
    if let Some(header) = staged.find("[patch.crates-io]\n") {
        let start = header + "[patch.crates-io]\n".len();
        let end = staged[start..]
            .find("\n[")
            .map_or(staged.len(), |offset| start + offset + 1);
        staged.insert_str(end, &payload);
    } else {
        staged.push_str("\n[patch.crates-io]\n");
        staged.push_str(&payload);
    }
}

#[cfg(test)]
mod staged_patch_tests {
    use super::merge_staged_patches;

    #[test]
    fn standalone_workspace_keeps_one_patch_table() {
        let mut manifest = "[patch.crates-io]\nraw-window-handle = { path = \"original\" }\n[profile.release]\nopt-level = 1\n".to_owned();
        let original = manifest.clone();
        merge_staged_patches(
            &mut manifest,
            &["raw-window-handle = { path = \"duplicate\" }".to_owned()],
        );
        assert_eq!(manifest, original);
        merge_staged_patches(
            &mut manifest,
            &["glutin = { path = \"native\" }".to_owned()],
        );
        assert_eq!(manifest.matches("[patch.crates-io]").count(), 1);
        assert!(manifest.contains("glutin = { path = \"native\" }\n[profile.release]"));
    }

    #[test]
    fn dependency_is_not_an_existing_patch() {
        let mut manifest = "[dependencies]\nraw-window-handle = \"0.6\"\n".to_owned();
        merge_staged_patches(
            &mut manifest,
            &["raw-window-handle = { path = \"native\" }".to_owned()],
        );
        assert!(manifest.contains("[patch.crates-io]\nraw-window-handle = { path = \"native\" }"));
    }
}

fn materialize_staged_workspace_dependencies(
    app_dir: &Path,
    work_dir: &Path,
    manifest_path: &Path,
    source_overlay: &[CratePatch],
) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let blueprint_root = blueprint_root(app_dir).unwrap_or_else(|| app_dir.to_path_buf());
    let mut changed = false;
    let mut out = String::with_capacity(cargo_toml.len());
    let mut table = String::new();

    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            table = trimmed.to_owned();
        }
        if is_dependency_table(&table)
            && let Some(dep_name) = workspace_dependency_name(line)
        {
            let mut dependency = materialized_workspace_dependency(
                app_dir,
                &blueprint_root,
                work_dir,
                source_overlay,
                &dep_name,
            )?;
            dependency = merge_workspace_dependency_features(&dependency, line);
            if workspace_dependency_is_optional(line) {
                dependency = optional_dependency_line(&dependency);
            }
            out.push_str(&dependency);
            out.push('\n');
            changed = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if changed {
        fs::write(manifest_path, out).map_err(io_string)?;
    }
    Ok(())
}

fn is_dependency_table(table: &str) -> bool {
    matches!(
        table,
        "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
    ) || (table.starts_with("[target.")
        && table.ends_with(".dependencies]")
        && !table.starts_with("[workspace."))
}

fn materialize_staged_workspace_package_fields(
    app_dir: &Path,
    manifest_path: &Path,
) -> Result<(), String> {
    let Some((_, workspace_manifest)) = app_workspace_manifest(app_dir) else {
        return Ok(());
    };
    let workspace = fs::read_to_string(workspace_manifest).map_err(io_string)?;
    let package_values = toml_table_values(&workspace, "[workspace.package]");
    if package_values.is_empty() {
        return Ok(());
    }

    let manifest = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut table = String::new();
    let mut out = String::with_capacity(manifest.len());
    let mut changed = false;
    for line in manifest.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            table = trimmed.to_owned();
        }
        if table == "[package]"
            && let Some((key, value)) = trimmed.split_once('=')
            && value.trim() == "true"
            && let Some(field) = key.trim().strip_suffix(".workspace")
            && let Some(inherited) = package_values.get(field)
        {
            out.push_str(field);
            out.push_str(" = ");
            out.push_str(inherited);
            out.push('\n');
            changed = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if changed {
        fs::write(manifest_path, out).map_err(io_string)?;
    }
    Ok(())
}

fn toml_table_values(source: &str, wanted_table: &str) -> HashMap<String, String> {
    let mut table = String::new();
    let mut values = HashMap::new();
    for line in source.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            table = trimmed.to_owned();
        } else if table == wanted_table
            && let Some((key, value)) = trimmed.split_once('=')
        {
            values.insert(
                key.trim().to_owned(),
                value.trim().trim_end_matches(',').to_owned(),
            );
        }
    }
    values
}

fn materialize_hidden_build_std_pins(
    manifest_path: &Path,
    build_settings: &BuildSettings,
    source_overlay: &[CratePatch],
) -> Result<(), String> {
    if !matches!(build_settings.flavor, BuildFlavor::TokioStd) {
        return Ok(());
    }
    if manifest_has_dependency(manifest_path, "libc")? {
        return Ok(());
    }
    let Some(libc_patch) = source_overlay.iter().find(|patch| patch.name == "libc") else {
        return Ok(());
    };
    let Some(libc_version) = package_version(&libc_patch.path.join("Cargo.toml"))? else {
        return Ok(());
    };

    let dependency = format!(
        "# Pinned because Rust build-std pulls libc outside the app dependency graph.\nlibc = {{ version = \"={libc_version}\", default-features = false }}"
    );
    insert_manifest_dependency(manifest_path, &dependency)
}

fn materialize_trueos_blueprint_dependency(
    app_dir: &Path,
    _work_dir: &Path,
    manifest_path: &Path,
) -> Result<(), String> {
    if !manifest_declared_features(manifest_path)?
        .iter()
        .any(|feature| feature == "trueos-blueprint")
        || manifest_has_dependency(manifest_path, "trueos")?
    {
        return Ok(());
    }

    let blueprint_root = blueprint_root(app_dir).unwrap_or_else(|| app_dir.to_path_buf());
    // Inject the canonical SDK path for external workspace roots. Routing this
    // edge through the staging symlink makes Cargo treat transitive sibling
    // paths (for example `crates/trueos-math`) as both their canonical and
    // symlinked package IDs, which cannot be represented in one lockfile.
    let trueos_api = blueprint_root.join("api");
    let dependency = format!(
        "# Injected by trueos-blueprint for external app packaging.\n{}",
        path_dependency_line("trueos", &trueos_api)
    );
    insert_manifest_dependency(manifest_path, &dependency)
}

fn canonicalize_staged_blueprint_dependency_paths(
    app_dir: &Path,
    staged_app_dir: &Path,
) -> Result<(), String> {
    let blueprint_root = blueprint_root(app_dir).unwrap_or_else(|| app_dir.to_path_buf());
    let canonical_blueprint_root =
        fs::canonicalize(&blueprint_root).unwrap_or_else(|_| blueprint_root.clone());
    canonicalize_staged_blueprint_dependency_paths_in_dir(staged_app_dir, &canonical_blueprint_root)
}

fn canonicalize_staged_blueprint_dependency_paths_in_dir(
    dir: &Path,
    canonical_blueprint_root: &Path,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(io_string)? {
        let entry = entry.map_err(io_string)?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(io_string)?;
        if file_type.is_dir() {
            let name = entry.file_name();
            if !matches!(name.to_str(), Some(".git" | "target" | "dist")) {
                canonicalize_staged_blueprint_dependency_paths_in_dir(
                    &path,
                    canonical_blueprint_root,
                )?;
            }
        } else if file_type.is_file() && entry.file_name() == "Cargo.toml" {
            canonicalize_staged_blueprint_manifest_dependency_paths(
                &path,
                canonical_blueprint_root,
            )?;
        }
    }
    Ok(())
}

fn canonicalize_staged_blueprint_manifest_dependency_paths(
    manifest_path: &Path,
    canonical_blueprint_root: &Path,
) -> Result<(), String> {
    let manifest_dir = manifest_path.parent().unwrap_or(manifest_path);
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut changed = false;
    let mut out = String::with_capacity(cargo_toml.len());

    for line in cargo_toml.lines() {
        let mut rewritten = None;
        if let Some((dependency, dependency_path)) = inline_dependency_name_and_path(line) {
            let dependency_path = PathBuf::from(dependency_path);
            let staged_path = if dependency_path.is_absolute() {
                dependency_path
            } else {
                manifest_dir.join(dependency_path)
            };
            if let Ok(canonical_path) = fs::canonicalize(staged_path)
                && canonical_path.starts_with(&canonical_blueprint_root)
            {
                rewritten = dependency_with_rewritten_path(line, dependency, &canonical_path);
            }
        }
        let output_line = rewritten.as_deref().unwrap_or(line);
        changed |= output_line != line;
        out.push_str(output_line);
        out.push('\n');
    }

    if changed {
        fs::write(manifest_path, out).map_err(io_string)?;
    }
    Ok(())
}

fn inline_dependency_name_and_path(line: &str) -> Option<(&str, String)> {
    let declaration = line
        .split_once('#')
        .map_or(line, |(declaration, _)| declaration);
    let (key, value) = declaration.split_once('=')?;
    let dependency = key.trim();
    let path = inline_table_path(value.trim())?;
    Some((dependency, path))
}

fn dependency_with_rewritten_path(line: &str, dep_name: &str, path: &Path) -> Option<String> {
    let (declaration, comment) = line.split_once('#').unwrap_or((line, ""));
    let (key, value) = declaration.split_once('=')?;
    if key.trim() != dep_name {
        return None;
    }

    let old_path = inline_table_path(value.trim())?;
    let old_path = toml_string(old_path.as_str());
    let offset = value.find(old_path.as_str())?;
    let mut rewritten = String::with_capacity(line.len().saturating_add(path.as_os_str().len()));
    rewritten.push_str(key);
    rewritten.push('=');
    rewritten.push_str(&value[..offset]);
    rewritten.push_str(toml_string(path.to_string_lossy().as_ref()).as_str());
    rewritten.push_str(&value[offset + old_path.len()..]);
    if !comment.is_empty() {
        rewritten.push('#');
        rewritten.push_str(comment);
    }
    Some(rewritten)
}

fn insert_manifest_dependency(manifest_path: &Path, dependency: &str) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut out = String::with_capacity(cargo_toml.len() + dependency.len() + 2);
    let mut in_dependencies = false;
    let mut inserted = false;

    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if in_dependencies && trimmed.starts_with('[') {
            out.push_str(dependency);
            out.push('\n');
            inserted = true;
            in_dependencies = false;
        }

        out.push_str(line);
        out.push('\n');

        if trimmed == "[dependencies]" {
            in_dependencies = true;
        }
    }

    if !inserted {
        if !in_dependencies {
            out.push_str("\n[dependencies]\n");
        }
        out.push_str(dependency);
        out.push('\n');
    }

    fs::write(manifest_path, out).map_err(io_string)
}

fn workspace_dependency_name(line: &str) -> Option<String> {
    let line = line.split('#').next().unwrap_or("").trim();
    let Some((key, value)) = line.split_once('=') else {
        return None;
    };
    let key = key.trim();
    let value = value.trim();
    if value == "true"
        && let Some(dep_name) = key.strip_suffix(".workspace")
    {
        return Some(dep_name.to_string());
    }
    let compact = value
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    if compact.contains("workspace=true") {
        return Some(key.to_string());
    }
    None
}

fn workspace_dependency_is_optional(line: &str) -> bool {
    let line = line.split('#').next().unwrap_or("").trim();
    line.contains("optional") && line.contains("true")
}

fn optional_dependency_line(line: &str) -> String {
    if line.contains("optional") {
        return line.to_string();
    }
    let Some(index) = line.rfind('}') else {
        return line.to_string();
    };
    let mut out = String::with_capacity(line.len() + ", optional = true".len());
    out.push_str(&line[..index]);
    out.push_str(", optional = true");
    out.push_str(&line[index..]);
    out
}

fn merge_workspace_dependency_features(dependency: &str, declaration: &str) -> String {
    let declaration = declaration.split('#').next().unwrap_or("");
    let Some((_, requested)) = declaration.split_once('=') else {
        return dependency.to_owned();
    };
    let Some(requested) = inline_table_field(requested, "features") else {
        return dependency.to_owned();
    };
    let Some((name, value)) = dependency.split_once('=') else {
        return dependency.to_owned();
    };
    let inherited = inline_table_field(value, "features");
    let mut features = inherited.map(parse_string_array).unwrap_or_default();
    for feature in parse_string_array(requested) {
        push_feature(&mut features, &feature);
    }
    let features = format!(
        "[{}]",
        features
            .iter()
            .map(|feature| toml_string(feature))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if let Some(inherited) = inherited {
        let offset = dependency.len() - value.len() + value.find(inherited).unwrap();
        let mut merged = dependency.to_owned();
        merged.replace_range(offset..offset + inherited.len(), &features);
        return merged;
    }
    let value = value.trim();
    if let Some(table) = value.strip_suffix('}') {
        return format!(
            "{name}= {}, features = {features} }}",
            table.trim_end().trim_end_matches(',')
        );
    }
    format!("{name}= {{ version = {value}, features = {features} }}")
}

fn materialized_workspace_dependency(
    app_dir: &Path,
    blueprint_root: &Path,
    work_dir: &Path,
    source_overlay: &[CratePatch],
    dep_name: &str,
) -> Result<String, String> {
    let line = match dep_name {
        "anyhow" => "anyhow = { version = \"1.0\", default-features = false }".to_string(),
        "axum" => format!(
            "axum = {{ path = {}, default-features = false, features = [\"http1\", \"json\", \"tokio\", \"ws\"] }}",
            toml_string(
                &workspace_dependency_vendor_path(
                    source_overlay,
                    work_dir,
                    "axum",
                    &blueprint_root.join("vendor/axum-0.8.9"),
                )
                .display()
                .to_string(),
            )
        ),
        "colored" => "colored = \"2.1\"".to_string(),
        "glob" => "glob = \"0.3\"".to_string(),
        "http-body-util" => {
            path_dependency_line(
                dep_name,
                &workspace_dependency_vendor_path(
                    source_overlay,
                    work_dir,
                    dep_name,
                    &blueprint_root.join("../TRUEOS-Buildins/vendor/http-body-util-0.1.3"),
                ),
            )
        }
        "hyper" => format!(
            "hyper = {{ path = {}, default-features = false, features = [\"client\", \"server\", \"http1\", \"std-compat\"] }}",
            toml_string(
                &workspace_dependency_vendor_path(
                    source_overlay,
                    work_dir,
                    "hyper",
                    &blueprint_root.join("../TRUEOS/vendor/hyper-1.10.0"),
                )
                .display()
                .to_string(),
            )
        ),
        "hyper-util" => {
            format!(
                "hyper-util = {{ path = {}, default-features = false, features = [\"std\", \"tokio\"] }}",
                toml_string(
                    &workspace_dependency_vendor_path(
                        source_overlay,
                        work_dir,
                        "hyper-util",
                        &blueprint_root.join("../TRUEOS-Buildins/vendor/hyper-util-0.1.20"),
                    )
                    .display()
                    .to_string(),
                )
            )
        }
        "ignore" => "ignore = \"0.4\"".to_string(),
        "libm" => "libm = { version = \"0.2\", default-features = false }".to_string(),
        "regex" => {
            "regex = { version = \"1\", default-features = false, features = [\"perf\"] }"
                .to_string()
        }
        "reqwest" => {
            let path = workspace_dependency_vendor_path(
                source_overlay,
                work_dir,
                "reqwest",
                &blueprint_root.join("../TRUEOS-Buildins/vendor/reqwest-0.13.3"),
            );
            let tls = if package_version(&path.join("Cargo.toml"))?
                .is_some_and(|version| version.starts_with("0.12.")) {
                "rustls-tls"
            } else {
                "rustls"
            };
            format!(
                "reqwest = {{ path = {}, default-features = false, features = [\"json\", {}] }}",
                toml_string(&path.display().to_string()), toml_string(tls),
            )
        },
        "rustls" => {
            "rustls = { version = \"0.23.27\", default-features = false, features = [\"std\", \"tls12\"] }"
                .to_string()
        }
        "rustls-rustcrypto" => {
            format!(
                "rustls-rustcrypto = {{ path = {}, default-features = false, features = [\"std\", \"tls12\"] }}",
                toml_string(
                    &workspace_dependency_vendor_path(
                        source_overlay,
                        work_dir,
                        "rustls-rustcrypto",
                        &blueprint_root.join("../TRUEOS/vendor/rustls-rustcrypto-0.0.2-alpha"),
                    )
                    .display()
                    .to_string(),
                )
            )
        }
        "rustyline" => "rustyline = \"14.0\"".to_string(),
        "serde" => {
            "serde = { version = \"1.0\", default-features = false, features = [\"derive\", \"alloc\"] }"
                .to_string()
        }
        "serde_json" => {
            "serde_json = { version = \"1.0\", default-features = false, features = [\"alloc\"] }"
                .to_string()
        }
        "serde_yaml" => "serde_yaml = \"0.9\"".to_string(),
        "tempfile" => "tempfile = \"3\"".to_string(),
        "tokio" => format!(
            "tokio = {{ path = {}, version = \"=1.54.1\", default-features = false, features = [\"full\"] }}",
            toml_string(
                &workspace_dependency_vendor_path(
                    source_overlay,
                    work_dir,
                    "tokio",
                    &blueprint_root.join("../TRUEOS-Buildins/vendor/tokio-1.54.1"),
                )
                .display()
                .to_string(),
            )
        ),
        "tokio-rustls" => {
            format!(
                "tokio-rustls = {{ path = {}, default-features = false, features = [\"tls12\"] }}",
                toml_string(
                    &workspace_dependency_vendor_path(
                        source_overlay,
                        work_dir,
                        "tokio-rustls",
                        &blueprint_root.join("../TRUEOS-Buildins/vendor/tokio-rustls-0.26.4"),
                    )
                    .display()
                    .to_string(),
                )
            )
        }
        "tower" => format!(
            "tower = {{ path = {}, default-features = false, features = [\"util\"] }}",
            toml_string(
                &workspace_dependency_vendor_path(
                    source_overlay,
                    work_dir,
                    "tower",
                    &blueprint_root.join("../TRUEOS-Buildins/vendor/tower-0.5.3"),
                )
                .display()
                .to_string(),
            )
        ),
        // Keep the SDK and all of its relative `../crates/*` dependencies on
        // one canonical path identity. Cargo does not canonicalize a staging
        // symlink consistently when it writes package IDs to Cargo.lock.
        "trueos" => path_dependency_line(dep_name, &blueprint_root.join("api")),
        "trueos-chat" => path_dependency_line(dep_name, &blueprint_root.join("apps/chatserver/trueos-chat")),
        "trueos-currency" => {
            path_dependency_line(dep_name, &blueprint_root.join("../uiout/currency_reqwest/trueos-currency"))
        }
        "trueos-flags" => {
            path_dependency_line(dep_name, &blueprint_root.join("../uiout/flags/trueos-flags"))
        }
        "trueos-gfx-core" => format!(
            "trueos-gfx-core = {{ path = {}, features = [\"alloc\"] }}",
            toml_string(
                &staged_blueprint_path(blueprint_root, work_dir, "crates/trueos-gfx-core")
                    .display()
                    .to_string(),
            )
        ),
        "trueos-tetris" => path_dependency_line(
            dep_name,
            &stage_trueos_tetris_crate(blueprint_root, work_dir)?,
        ),
        "trueos-weather" => {
            path_dependency_line(dep_name, &blueprint_root.join("../uiout/weather/trueos-weather"))
        }
        "webpki-roots" => {
            "webpki-roots = { version = \"1\", default-features = false }".to_string()
        }
        other => {
            return app_workspace_dependency_line(app_dir, other)?.ok_or_else(|| {
                format!(
                    "unsupported workspace dependency `{other}` in {}",
                    blueprint_root.display()
                )
            });
        }
    };
    Ok(line)
}

fn workspace_dependency_vendor_path(
    source_overlay: &[CratePatch],
    _work_dir: &Path,
    dep_name: &str,
    fallback: &Path,
) -> PathBuf {
    // Keep direct workspace dependencies on the same canonical path used by
    // `[patch.crates-io]`. Cargo treats a staging symlink and its real target as
    // different package IDs, which makes same-name/version packages collide in
    // the generated lockfile.
    source_overlay
        .iter()
        .find(|patch| patch.key == dep_name && patch.name == dep_name)
        .map(|patch| patch.path.clone())
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn staged_blueprint_path(blueprint_root: &Path, work_dir: &Path, relative: &str) -> PathBuf {
    let staged = work_dir.parent().unwrap_or(work_dir).join(relative);
    if staged.exists() {
        staged
    } else {
        blueprint_root.join(relative)
    }
}

fn app_workspace_dependency_line(app_dir: &Path, dep_name: &str) -> Result<Option<String>, String> {
    let Some((workspace_root, workspace_manifest)) = app_workspace_manifest(app_dir) else {
        return Ok(None);
    };
    let cargo_toml = fs::read_to_string(&workspace_manifest).map_err(io_string)?;
    let mut in_workspace_dependencies = false;

    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_workspace_dependencies = trimmed == "[workspace.dependencies]";
            continue;
        }
        if !in_workspace_dependencies || trimmed.is_empty() {
            continue;
        }
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        if name.trim() != dep_name {
            continue;
        }
        return Ok(Some(materialize_app_workspace_dependency(
            dep_name,
            value.trim(),
            &workspace_root,
        )));
    }

    Ok(None)
}

fn app_workspace_manifest(app_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    for ancestor in app_dir.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        if manifest_has_app_workspace(&manifest) {
            return Some((ancestor.to_path_buf(), manifest));
        }
    }
    None
}

fn manifest_has_app_workspace(manifest_path: &Path) -> bool {
    let Ok(cargo_toml) = fs::read_to_string(manifest_path) else {
        return false;
    };
    cargo_toml
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .any(|line| {
            matches!(
                line,
                "[workspace]" | "[workspace.package]" | "[workspace.dependencies]"
            )
        })
}

fn materialize_app_workspace_dependency(
    dep_name: &str,
    value: &str,
    workspace_root: &Path,
) -> String {
    let line = format!("{dep_name} = {value}");
    if let Some(path) = inline_table_path(value) {
        let path = resolve_manifest_path(workspace_root, &path);
        return dependency_with_rewritten_path(&line, dep_name, &path).unwrap_or(line);
    }
    line
}

fn path_dependency_line(dep_name: &str, path: &Path) -> String {
    format!(
        "{dep_name} = {{ path = {} }}",
        toml_string(&path.display().to_string())
    )
}

fn stage_trueos_tetris_crate(blueprint_root: &Path, work_dir: &Path) -> Result<PathBuf, String> {
    let source = blueprint_root.join("../uiout/crates/trueos-tetris");
    let staged = work_dir.join("blueprint-crates").join("trueos-tetris");
    reset_dir(&staged)?;
    copy_app_tree(&source, &staged)?;
    rewrite_manifest_dependency_path(
        &staged.join("Cargo.toml"),
        "trueos",
        &blueprint_root.join("api").display().to_string(),
    )?;
    Ok(staged)
}

fn rewrite_manifest_dependency_path(
    manifest_path: &Path,
    dep_name: &str,
    path: &str,
) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut out = String::with_capacity(cargo_toml.len());
    let mut changed = false;

    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        let is_dep = trimmed
            .split_once('=')
            .map(|(key, _)| key.trim() == dep_name)
            .unwrap_or(false);
        if is_dep {
            out.push_str(dep_name);
            out.push_str(" = { path = ");
            out.push_str(&toml_string(path));
            out.push_str(" }\n");
            changed = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if !changed {
        return Err(format!(
            "missing dependency `{dep_name}` in {}",
            manifest_path.display()
        ));
    }

    fs::write(manifest_path, out).map_err(io_string)
}

fn ensure_standalone_manifest_workspace(manifest_path: &Path) -> Result<(), String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    if cargo_toml
        .lines()
        .any(|line| line.split('#').next().unwrap_or("").trim() == "[workspace]")
    {
        return Ok(());
    }

    let mut out = cargo_toml;
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("\n[workspace]\n");

    fs::write(manifest_path, out).map_err(io_string)
}

fn push_extra_rustflags(command: &mut Command, flags: &[&str]) {
    let mut encoded = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    for flag in flags {
        if !encoded.is_empty() {
            encoded.push(RUSTFLAGS_ENCODED_SEPARATOR);
        }
        encoded.push_str(flag);
    }
    command.env("CARGO_ENCODED_RUSTFLAGS", encoded);
}

fn push_bindgen_clang_args(command: &mut Command) {
    let Some(builtin_include) = bindgen_builtin_include_dir() else {
        return;
    };
    let mut args = env::var("BINDGEN_EXTRA_CLANG_ARGS").unwrap_or_default();
    push_clang_isystem_arg(&mut args, &builtin_include);
    if let Some(include_dir) = host_multiarch_include_dir() {
        push_clang_isystem_arg(&mut args, &include_dir);
    }
    command.env("BINDGEN_EXTRA_CLANG_ARGS", args);
}

fn push_trueos_cc_flags(command: &mut Command) {
    push_env_words(
        command,
        "CFLAGS",
        &[
            "-fno-stack-protector",
            "-DROCKSDB_PLATFORM_POSIX",
            "-DROCKSDB_LIB_IO_POSIX",
            "-DOS_LINUX",
        ],
    );
    push_env_words(
        command,
        "CXXFLAGS",
        &[
            "-fno-stack-protector",
            "-DROCKSDB_PLATFORM_POSIX",
            "-DROCKSDB_LIB_IO_POSIX",
            "-DOS_LINUX",
        ],
    );
}

fn push_env_words(command: &mut Command, key: &str, words: &[&str]) {
    let mut value = env::var(key).unwrap_or_default();
    for word in words {
        if !value.split_whitespace().any(|existing| existing == *word) {
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(word);
        }
    }
    command.env(key, value);
}

fn push_clang_isystem_arg(args: &mut String, include_dir: &Path) {
    if !args.is_empty() {
        args.push(' ');
    }
    args.push_str("-isystem ");
    args.push_str(&include_dir.to_string_lossy());
}

fn bindgen_builtin_include_dir() -> Option<PathBuf> {
    if let Ok(output) = Command::new("clang").arg("-print-resource-dir").output()
        && output.status.success()
    {
        let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !resource_dir.is_empty() {
            let builtin_include = PathBuf::from(resource_dir).join("include");
            if builtin_include.is_dir() {
                return Some(builtin_include);
            }
        }
    }

    let Ok(output) = Command::new("cc").arg("-print-file-name=include").output() else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    let builtin_include = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string());
    builtin_include.is_dir().then_some(builtin_include)
}

fn host_multiarch_include_dir() -> Option<PathBuf> {
    let Ok(output) = Command::new("cc").arg("-dumpmachine").output() else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    let triple = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if triple.is_empty() {
        return None;
    }
    let include_dir = PathBuf::from("/usr/include").join(triple);
    include_dir.is_dir().then_some(include_dir)
}

fn inline_table_path(value: &str) -> Option<String> {
    inline_table_string(value, "path")
}

fn inline_table_string(value: &str, field: &str) -> Option<String> {
    toml_string_value(inline_table_field(value, field)?)
}

fn inline_table_field<'a>(value: &'a str, field: &str) -> Option<&'a str> {
    let table = value
        .trim()
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))?;
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0usize;
    for item in table.split(|ch: char| {
        if escaped {
            escaped = false;
            return false;
        }
        if let Some(delimiter) = quote {
            if ch == '\\' && delimiter == '"' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
            return false;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return true,
            _ => {}
        }
        false
    }) {
        let Some((key, value)) = item.split_once('=') else {
            continue;
        };
        if key.trim() == field {
            return Some(value.trim());
        }
    }
    None
}

fn toml_string_value(value: &str) -> Option<String> {
    let value = value.trim();
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            escaped => out.push(escaped),
        }
    }
    Some(out)
}

fn toml_bool_value(value: &str) -> Option<bool> {
    match value.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn resolve_manifest_path(manifest_root: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_root.join(path)
    }
}

fn toml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn parse_string_array(value: &str) -> Vec<String> {
    let Some(inner) = value
        .trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return Vec::new();
    };
    inner
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.trim_matches('"').to_string())
        .collect()
}

fn workdir(app_dir: &Path, packer_target_dir: &Path, output_name: &str) -> Result<PathBuf, String> {
    let safe_name = sanitize_path_component(output_name);
    if is_helix_app_dir(app_dir) {
        return Ok(env::temp_dir()
            .join("trueos-blueprint-work")
            .join(safe_name));
    }

    Ok(packer_target_dir.join("work").join(safe_name))
}

fn is_helix_app_dir(app_dir: &Path) -> bool {
    app_dir.file_name().and_then(|name| name.to_str()) == Some("helix")
}

fn sanitize_path_component(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => ch,
            _ => '_',
        })
        .collect()
}

fn reset_dir(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_dir_all(path).map_err(io_string)?;
    }
    fs::create_dir_all(path).map_err(io_string)
}

#[cfg(test)]
#[test]
fn package_build_env_forwards_literals_and_keeps_sqlite_worker_constraint_last() {
    let root = env::temp_dir().join(format!(
        "blueprint-package-build-env-{}",
        std::process::id()
    ));
    reset_dir(&root).unwrap();
    fs::create_dir(root.join("assets")).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        r#"
[package.metadata.trueos-blueprint.build-env]
LIBSQLITE3_FLAGS = "-DSQLITE_OS_OTHER=1 -DSQLITE_MAX_WORKER_THREADS=8"
APP_VALUE = "literal #1 with spaces"
[package.metadata.trueos-blueprint.build-env-paths]
ASSET_DIR = "assets"
"#,
    )
    .unwrap();
    let mut cargo = Command::new("cargo");
    cargo.env("APP_VALUE", "inherited value");
    push_package_build_env(
        &mut cargo,
        &manifest,
        Some("-DINHERITED=1 -DSQLITE_MAX_WORKER_THREADS=4".into()),
    )
    .unwrap();
    let forwarded: BTreeMap<_, _> = cargo
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.unwrap().to_owned()))
        .collect();
    assert_eq!(
        forwarded.get(std::ffi::OsStr::new("APP_VALUE")).unwrap(),
        "literal #1 with spaces"
    );
    assert_eq!(
        forwarded.get(std::ffi::OsStr::new("ASSET_DIR")).unwrap(),
        fs::canonicalize(root.join("assets")).unwrap().as_os_str()
    );
    assert_eq!(
        forwarded
            .get(std::ffi::OsStr::new("LIBSQLITE3_FLAGS"))
            .unwrap(),
        "-DINHERITED=1 -DSQLITE_MAX_WORKER_THREADS=4 -DSQLITE_OS_OTHER=1 -DSQLITE_MAX_WORKER_THREADS=8 -USQLITE_MAX_WORKER_THREADS -DSQLITE_MAX_WORKER_THREADS=0"
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn package_build_env_preserves_inherited_sqlite_flags_without_app_metadata() {
    let root = env::temp_dir().join(format!(
        "blueprint-inherited-build-env-{}",
        std::process::id()
    ));
    reset_dir(&root).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(&manifest, "[package]\nname = \"probe\"\n").unwrap();
    let mut cargo = Command::new("cargo");
    push_package_build_env(&mut cargo, &manifest, Some("-DKEEP_ME=1".into())).unwrap();
    let flags = cargo
        .get_envs()
        .find(|(key, _)| *key == "LIBSQLITE3_FLAGS")
        .unwrap()
        .1
        .unwrap();
    assert_eq!(
        flags,
        "-DKEEP_ME=1 -USQLITE_MAX_WORKER_THREADS -DSQLITE_MAX_WORKER_THREADS=0"
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn openssl_overlay_selection_preserves_flavor_version_and_source_boundaries() {
    let root = env::temp_dir().join(format!(
        "blueprint-openssl-selection-{}",
        std::process::id()
    ));
    reset_dir(&root).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"server\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert_eq!(
        std_openssl_registry_overlay_version(&root, BuildFlavor::TokioStd).unwrap(),
        None
    );
    let official = "registry+https://github.com/rust-lang/crates.io-index";
    let package = |name: &str, version: &str, source: Option<&str>| {
        let mut text = format!("[[package]]\nname = {name:?}\nversion = {version:?}\n");
        if let Some(source) = source {
            text.push_str(&format!("source = {source:?}\n"));
        }
        text
    };
    for (name, version, source, expected) in [
        (
            "openssl-src",
            TRUEOS_OPENSSL_SRC_VERSION,
            Some(official),
            true,
        ),
        (
            "other-app",
            TRUEOS_OPENSSL_SRC_VERSION,
            Some(official),
            false,
        ),
        ("openssl-src", "300.5.4+3.5.4", Some(official), false),
        ("openssl-src", "300.6.2+3.6.4", Some(official), false),
        ("openssl-src", "300.6.1+3.6.2", Some(official), false),
        (
            "openssl-src",
            TRUEOS_OPENSSL_SRC_VERSION,
            Some("git+https://example.invalid/fork#1234"),
            false,
        ),
        (
            "openssl-src",
            TRUEOS_OPENSSL_SRC_VERSION,
            Some("registry+https://example.invalid/index"),
            false,
        ),
        ("openssl-src", TRUEOS_OPENSSL_SRC_VERSION, None, false),
    ] {
        fs::write(root.join("Cargo.lock"), package(name, version, source)).unwrap();
        assert_eq!(
            std_openssl_registry_overlay_version(&root, BuildFlavor::TokioStd)
                .unwrap()
                .is_some(),
            expected,
            "{name} {version} {source:?}",
        );
        assert_eq!(
            std_openssl_registry_overlay_version(&root, BuildFlavor::ThinNoStd).unwrap(),
            None
        );
    }
    let upstream = package("openssl-src", TRUEOS_OPENSSL_SRC_VERSION, Some(official));
    for other in [
        package("openssl-src", "300.5.4+3.5.4", Some(official)),
        package(
            "openssl-src",
            TRUEOS_OPENSSL_SRC_VERSION,
            Some("git+https://example.invalid/fork#1234"),
        ),
        package("openssl-src", TRUEOS_OPENSSL_SRC_VERSION, None),
    ] {
        fs::write(root.join("Cargo.lock"), format!("{upstream}{other}")).unwrap();
        assert_eq!(
            std_openssl_registry_overlay_version(&root, BuildFlavor::TokioStd).unwrap(),
            None
        );
    }
    fs::write(
        root.join("Cargo.lock"),
        format!(
            "{upstream}\n[[patch.unused]]\nname = \"openssl-src\"\nversion = \"300.5.4+3.5.4\"\n"
        ),
    )
    .unwrap();
    assert_eq!(
        std_openssl_registry_overlay_version(&root, BuildFlavor::TokioStd).unwrap(),
        Some(TRUEOS_OPENSSL_SRC_VERSION)
    );
    let member = root.join("server");
    fs::create_dir(&member).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"server\"]\n",
    )
    .unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert_eq!(
        std_openssl_registry_overlay_version(&member, BuildFlavor::TokioStd).unwrap(),
        Some(TRUEOS_OPENSSL_SRC_VERSION)
    );
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"member\"\nversion = \"0.1.0\"\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        member.join("Cargo.lock"),
        package("other-app", "1.0.0", None),
    )
    .unwrap();
    assert_eq!(
        std_openssl_registry_overlay_version(&member, BuildFlavor::TokioStd).unwrap(),
        None
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn openssl_overlay_registry_source_does_not_use_private_cache_copies() {
    let root = env::temp_dir().join(format!("blueprint-openssl-registry-{}", std::process::id()));
    reset_dir(&root).unwrap();
    let source = format!("openssl-src-{TRUEOS_OPENSSL_SRC_VERSION}");
    let private = root
        .join("registry/src/private.example-deadbeef")
        .join(&source);
    fs::create_dir_all(&private).unwrap();
    fs::write(private.join("Cargo.toml"), "private copy").unwrap();
    assert_eq!(find_crates_io_registry_crate_in(&root, &source), None);
    for registry in [
        "index.crates.io-1949cf8c6b5b557f",
        "github.com-1ecc6299db9ec823",
    ] {
        let official = root.join("registry/src").join(registry).join(&source);
        fs::create_dir_all(&official).unwrap();
        fs::write(official.join("Cargo.toml"), "upstream copy").unwrap();
        assert_eq!(
            find_crates_io_registry_crate_in(&root, &source),
            Some(official.clone())
        );
        fs::remove_dir_all(official.parent().unwrap()).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn h2_overlay_keeps_resident_pin_and_preserves_newer_locked_releases() {
    let root = env::temp_dir().join(format!("blueprint-h2-selection-{}", std::process::id()));
    reset_dir(&root).expect("create workspace fixture");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"server\"]\n",
    )
    .expect("write workspace manifest");
    let member = root.join("server");
    fs::create_dir(&member).expect("create workspace member");
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"server\"\nversion = \"0.1.0\"\n",
    )
    .expect("write member manifest");
    assert!(h2_registry_overlay_versions(&member).unwrap().is_empty());
    for (locked, expected) in [
        ("0.4.14", Vec::<String>::new()),
        ("0.3.27", Vec::<String>::new()),
        ("0.4.19", vec!["0.4.19".to_owned()]),
        ("0.4.20", vec!["0.4.20".to_owned()]),
    ] {
        fs::write(
            root.join("Cargo.lock"),
            format!("[[package]]\nname = \"h2\"\nversion = \"{locked}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"),
        ).expect("write workspace lock");
        assert_eq!(h2_registry_overlay_versions(&member).unwrap(), expected);
    }
    fs::remove_dir_all(root).expect("remove workspace fixture");
}

#[cfg(test)]
#[test]
fn legacy_http_selection_preserves_registry_versions_and_respects_source_forks() {
    let root = env::temp_dir().join(format!("blueprint-http-selection-{}", std::process::id()));
    reset_dir(&root).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"server\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    for (name, version) in [
        ("axum", "0.7.9"),
        ("axum-core", "0.4.5"),
        ("reqwest", "0.12.28"),
        ("tonic", "0.12.3"),
    ] {
        for (source, selected) in [
            (
                Some("registry+https://github.com/rust-lang/crates.io-index"),
                true,
            ),
            (Some("git+https://example.invalid/fork#1234"), false),
            (None, false),
        ] {
            let mut locked = format!("[[package]]\nname = {name:?}\nversion = {version:?}\n");
            if let Some(source) = source {
                locked.push_str(&format!("source = {source:?}\n"));
            }
            fs::write(root.join("Cargo.lock"), locked).unwrap();
            assert_eq!(
                legacy_std_http_versions(&root).unwrap().contains_key(name),
                selected
            );
        }
    }
    fs::write(root.join("Cargo.lock"), "[[package]]\nname = \"axum\"\nversion = \"0.8.9\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n").unwrap();
    assert!(legacy_std_http_versions(&root).unwrap().is_empty());
    fs::write(
        root.join("Cargo.lock"),
        "[[package]]\nname = \"reqwest\"\nversion = \"0.12.28\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"reqwest\"\nversion = \"0.13.3\"\n",
    )
    .unwrap();
    assert_eq!(
        legacy_std_http_versions(&root).unwrap().get("reqwest"),
        Some(&"0.12.28".to_owned())
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn workspace_member_overlay_detection_uses_nearest_lockfile() {
    let root = env::temp_dir().join(format!("blueprint-workspace-lock-{}", std::process::id()));
    reset_dir(&root).expect("create workspace fixture");
    let member = root.join("cli");
    fs::create_dir(&member).expect("create member");
    let manifest = member.join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n",
    )
    .expect("write member manifest");
    fs::write(
        root.join("Cargo.lock"),
        "[[package]]\nname = \"rama-http\"\nversion = \"0.3.0-alpha.4\"\n",
    )
    .expect("write workspace lock");
    assert!(manifest_or_lock_mentions_crate(&member, &manifest, "rama-http").unwrap());
    fs::write(
        member.join("Cargo.lock"),
        "[[package]]\nname = \"other\"\nversion = \"1.0.0\"\n",
    )
    .expect("write standalone lock");
    assert!(!manifest_or_lock_mentions_crate(&member, &manifest, "rama-http").unwrap());
    fs::remove_dir_all(root).expect("remove workspace fixture");
}

#[cfg(test)]
#[test]
fn lock_parser_ignores_unused_patches() {
    let path =
        std::env::temp_dir().join(format!("blueprint-lock-parser-{}.lock", std::process::id()));
    fs::write(
        &path,
        r#"version = 4
[[package]]
name = "actual"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[patch.unused]]
name = "rustix"
version = "0.38.44"
"#,
    )
    .expect("write lock fixture");
    let packages = lock_packages(&path).expect("parse lock fixture");
    fs::remove_file(path).expect("remove lock fixture");
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0].name, "actual");
    assert_eq!(packages[0].version, "1.0.0");
}
