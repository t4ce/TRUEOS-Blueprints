use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{CargoProfile, PackageCatalog};
use crate::{io_string, parse_string_array, push_feature, toml_string_value};

pub(crate) struct ExampleSpec {
    pub(crate) name: String,
    pub(crate) required_features: Vec<String>,
}

pub(crate) struct PackageAppSpec {
    pub(crate) name: String,
    pub(crate) dir: PathBuf,
    pub(crate) manifest_path: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RustcTier {
    Min,
}

#[derive(Deserialize)]
struct AppRegistry {
    apps: Vec<AppRegistryEntry>,
}

#[derive(Deserialize)]
struct ProbeRegistry {
    probes: Vec<AppRegistryEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AppRegistryEntry {
    Name(String),
    Spec {
        name: String,
        path: Option<PathBuf>,
        #[serde(default)]
        optional: bool,
    },
}

struct RegisteredAppSpec {
    name: String,
    dir: PathBuf,
    optional: bool,
}

pub(crate) fn package_name(manifest_path: &Path) -> Result<String, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package && trimmed.starts_with("name") {
            let Some((_, value)) = trimmed.split_once('=') else {
                continue;
            };
            return Ok(value.trim().trim_matches('"').to_string());
        }
    }
    Err(format!(
        "failed to read package name from {}",
        manifest_path.display()
    ))
}

pub(crate) fn package_bin_name(manifest_path: &Path) -> Result<Option<String>, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_package = false;
    let mut in_bin = false;
    let mut default_run = None;
    let mut first_bin = None;

    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            in_bin = trimmed == "[[bin]]";
            continue;
        }

        if in_package && trimmed.starts_with("default-run") {
            if let Some((_, value)) = trimmed.split_once('=') {
                default_run = toml_string_value(value.trim());
            }
            continue;
        }

        if in_bin && first_bin.is_none() && trimmed.starts_with("name") {
            if let Some((_, value)) = trimmed.split_once('=') {
                first_bin = toml_string_value(value.trim());
            }
        }
    }

    Ok(default_run.or(first_bin))
}

pub(crate) fn package_app_specs(
    app_dir: &Path,
    package_catalog: PackageCatalog,
) -> Result<Vec<PackageAppSpec>, String> {
    let mut specs = Vec::new();
    for app in registered_app_specs(app_dir, package_catalog)? {
        if app.optional {
            println!(
                "trueos-blueprint: skipping optional {}: {} ({})",
                package_catalog.item_label(),
                app.name,
                app.dir.display()
            );
            continue;
        }
        specs.push(package_app_spec_required(&app)?);
    }
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(specs)
}

pub(crate) fn package_app_spec(
    app_dir: &Path,
    app_name: &str,
    package_catalog: PackageCatalog,
) -> Result<Option<PackageAppSpec>, String> {
    let app_name = package_app_lookup_name(app_name);
    let Some(app) = registered_app_specs(app_dir, package_catalog)?
        .into_iter()
        .find(|app| app.name.eq_ignore_ascii_case(app_name))
    else {
        return Ok(None);
    };
    package_app_spec_required(&app).map(Some)
}

fn package_app_lookup_name(app_name: &str) -> &str {
    if app_name.eq_ignore_ascii_case("codex") {
        "codex-cli"
    } else if app_name.eq_ignore_ascii_case("ferrumc") {
        "pumpkin"
    } else if app_name.eq_ignore_ascii_case("3dfr") {
        "3DFluxRefine"
    } else {
        app_name
    }
}

fn package_app_spec_required(app: &RegisteredAppSpec) -> Result<PackageAppSpec, String> {
    let app_name = app.name.as_str();
    // Cargo reports canonical source paths. Normalize named apps at the same
    // boundary as directory-mode builds, before deriving staging/cache paths.
    let dir = fs::canonicalize(&app.dir).map_err(|error| {
        format!(
            "failed to resolve registered app `{app_name}` at {}: {error}",
            app.dir.display()
        )
    })?;
    let mut manifest_path = dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(format!(
            "registered app `{app_name}` is missing {}",
            manifest_path.display()
        ));
    }

    let mut name = match package_name(&manifest_path) {
        Ok(name) => name,
        Err(_) => {
            let package_manifest_path = virtual_package_app_manifest_path(&dir, app_name);
            if !package_manifest_path.is_file() {
                return Err(format!(
                    "registered app `{app_name}` has virtual manifest {} without a known package manifest",
                    manifest_path.display()
                ));
            }
            manifest_path = package_manifest_path;
            package_name(&manifest_path)?
        }
    };
    let bin_matches_app =
        package_bin_name(&manifest_path)?.is_some_and(|bin_name| bin_name == app_name);
    if name != app_name && !bin_matches_app && !virtual_package_app_alias(app_name) {
        return Err(format!(
            "registered app `{app_name}` has package name `{name}` and no matching binary in {}",
            manifest_path.display()
        ));
    }
    if name != app_name {
        name = app_name.to_string();
    }

    Ok(PackageAppSpec {
        name,
        dir,
        manifest_path,
    })
}

fn virtual_package_app_manifest_path(dir: &Path, app_name: &str) -> PathBuf {
    match app_name {
        "helix" => dir.join("helix-term").join("Cargo.toml"),
        "edit" => dir.join("crates").join("edit").join("Cargo.toml"),
        "pumpkin" => dir.join("crates").join("pumpkin").join("Cargo.toml"),
        "matrix" => dir.join("src").join("main").join("Cargo.toml"),
        "yazi" => dir.join("yazi-fm").join("Cargo.toml"),
        _ => dir.join("src").join("main").join("Cargo.toml"),
    }
}

fn virtual_package_app_alias(app_name: &str) -> bool {
    matches!(
        app_name,
        "helix" | "matrix" | "scope_tui" | "aud_player_scope_tui" | "yazi"
    )
}

fn registered_app_specs(
    app_dir: &Path,
    package_catalog: PackageCatalog,
) -> Result<Vec<RegisteredAppSpec>, String> {
    let registry_path = app_dir.join(package_catalog.registry_file());
    let raw = fs::read_to_string(&registry_path)
        .map_err(|err| format!("failed to read {}: {err}", registry_path.display()))?;
    let entries = match package_catalog {
        PackageCatalog::Apps => {
            serde_json::from_str::<AppRegistry>(&raw).map(|registry| registry.apps)
        }
        PackageCatalog::Probes => {
            serde_json::from_str::<ProbeRegistry>(&raw).map(|registry| registry.probes)
        }
    }
    .map_err(|err| format!("failed to parse {}: {err}", registry_path.display()))?;

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let (name, path, optional) = match entry {
            AppRegistryEntry::Name(name) => (name, None, false),
            AppRegistryEntry::Spec {
                name,
                path,
                optional,
            } => (name, path, optional),
        };
        if name.trim().is_empty() {
            return Err(format!("empty app name in {}", registry_path.display()));
        }
        if out
            .iter()
            .any(|existing: &RegisteredAppSpec| existing.name == name)
        {
            return Err(format!(
                "duplicate registered app `{name}` in {}",
                registry_path.display()
            ));
        }
        let dir = match path {
            Some(path) if path.is_absolute() => path,
            Some(path) => app_dir.join(path),
            None => app_dir
                .join(package_catalog.default_dir())
                .join(name.as_str()),
        };
        out.push(RegisteredAppSpec {
            name,
            dir,
            optional,
        });
    }
    Ok(out)
}

pub(crate) fn package_blueprint_profile(
    manifest_path: &Path,
) -> Result<Option<CargoProfile>, String> {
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
        if key.trim() != "profile" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("dev") | Some("debug") => Ok(Some(CargoProfile::Dev)),
            Some("release") => Ok(Some(CargoProfile::Release)),
            Some("bringup") => Ok(Some(CargoProfile::Bringup)),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint profile `{other}` in {}",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint profile in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(None)
}

/// Literal environment values declared by the app and forwarded to Cargo.
pub(crate) fn package_blueprint_build_env(
    manifest_path: &Path,
) -> Result<Vec<(String, String)>, String> {
    package_blueprint_build_env_table(manifest_path, "build-env")
}

fn package_blueprint_build_env_table(
    manifest_path: &Path,
    table: &str,
) -> Result<Vec<(String, String)>, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let header = format!("[package.metadata.trueos-blueprint.{table}]");
    let mut in_table = false;
    let mut entries = Vec::new();
    for line in cargo_toml.lines() {
        // A '#' inside a quoted value is data, including paths such as foo#1.
        let mut quote = None;
        let mut escaped = false;
        let comment = line.char_indices().find_map(|(index, ch)| {
            if escaped {
                escaped = false;
            } else if quote == Some('"') && ch == '\\' {
                escaped = true;
            } else if let Some(delimiter) = quote {
                if ch == delimiter {
                    quote = None;
                }
            } else if ch == '"' || ch == '\'' {
                quote = Some(ch);
            } else if ch == '#' {
                return Some(index);
            }
            None
        });
        let trimmed = line[..comment.unwrap_or(line.len())].trim();
        if trimmed.starts_with('[') {
            in_table = trimmed == header;
            continue;
        }
        if !in_table || trimmed.is_empty() {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            return Err(format!("bad {table} entry in {}", manifest_path.display()));
        };
        let parse_string = |value: &str| {
            toml_string_value(value).or_else(|| {
                value
                    .strip_prefix('\'')?
                    .strip_suffix('\'')
                    .map(str::to_owned)
            })
        };
        let key = key.trim();
        let key = parse_string(key).unwrap_or_else(|| key.to_owned());
        let Some(value) = parse_string(value.trim()) else {
            return Err(format!(
                "bad {table} value for `{key}` in {}",
                manifest_path.display()
            ));
        };
        if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
            return Err(format!(
                "invalid {table} environment entry in {}",
                manifest_path.display()
            ));
        }
        entries.push((key, value));
    }
    Ok(entries)
}

/// Environment variables whose values are paths relative to the package
/// manifest. The packer resolves these against the original app directory and
/// forwards them to Cargo, including staged builds.
pub(crate) fn package_blueprint_build_env_paths(
    manifest_path: &Path,
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut paths = Vec::new();
    for (key, value) in package_blueprint_build_env_table(manifest_path, "build-env-paths")? {
        let path = PathBuf::from(value);
        let path = if path.is_absolute() {
            path
        } else {
            manifest_path.parent().unwrap_or(Path::new(".")).join(path)
        };
        let path = fs::canonicalize(&path).map_err(|err| {
            format!(
                "failed to resolve build environment path {}: {err}",
                path.display()
            )
        })?;
        paths.push((key, path));
    }
    Ok(paths)
}

pub(crate) fn package_blueprint_rustc_tier(
    manifest_path: &Path,
) -> Result<Option<RustcTier>, String> {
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
        if key.trim() != "rustc-tier" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("min") => Ok(Some(RustcTier::Min)),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint rustc-tier `{other}` in {}; \
                 expected min",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint rustc-tier in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(None)
}

/// Native compilers may reuse a separately prepared sysroot. Embedding remains
/// the default so existing compiler packages keep their self-contained inputs.
pub(crate) fn package_blueprint_rustc_embed_sysroot(manifest_path: &Path) -> Result<bool, String> {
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
        if let Some(("rustc-embed-sysroot", value)) = trimmed
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
        {
            return match value {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(format!(
                    "bad rustc-embed-sysroot value in {}; expected true or false",
                    manifest_path.display()
                )),
            };
        }
    }
    Ok(true)
}

pub(crate) fn package_blueprint_rustc_payload_dependencies(
    manifest_path: &Path,
) -> Result<Vec<String>, String> {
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
        if key.trim() != "rustc-payload-dependencies" {
            continue;
        }
        let value = value.trim();
        if !value.starts_with('[') || !value.ends_with(']') {
            return Err(format!(
                "bad trueos-blueprint rustc-payload-dependencies in {}; \
                 expected an array of direct Cargo dependency names",
                manifest_path.display()
            ));
        }
        let mut dependencies = parse_string_array(value);
        if dependencies.iter().any(|dependency| {
            dependency.is_empty()
                || !dependency
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }) {
            return Err(format!(
                "bad dependency name in trueos-blueprint \
                 rustc-payload-dependencies in {}",
                manifest_path.display()
            ));
        }
        dependencies.sort();
        let original_len = dependencies.len();
        dependencies.dedup();
        if dependencies.len() != original_len {
            return Err(format!(
                "duplicate trueos-blueprint rustc-payload-dependencies entry in {}",
                manifest_path.display()
            ));
        }
        return Ok(dependencies);
    }
    Ok(Vec::new())
}

pub(crate) fn package_blueprint_replicatable(manifest_path: &Path) -> Result<bool, String> {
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
        if key.trim() != "replicatable" {
            continue;
        }
        return match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!(
                "bad trueos-blueprint replicatable value in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

/// Enables an explicitly diagnostic Blueprint build with frame pointers and
/// separately retained symbols. Ordinary package builds keep their profile.
pub(crate) fn package_blueprint_stack_capture(manifest_path: &Path) -> Result<bool, String> {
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
        if key.trim() == "stack-capture" {
            return match value.trim() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(format!(
                    "bad trueos-blueprint stack-capture value in {}",
                    manifest_path.display()
                )),
            };
        }
    }
    Ok(false)
}

pub(crate) fn package_blueprint_filesystem_independent(
    manifest_path: &Path,
) -> Result<bool, String> {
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
        if key.trim() != "filesystem-independent" {
            continue;
        }
        return match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!(
                "bad trueos-blueprint filesystem-independent value in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

pub(crate) fn package_blueprint_argv_entry_v1(manifest_path: &Path) -> Result<bool, String> {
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
        if key.trim() != "entry-abi" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("legacy") => Ok(false),
            Some("argv-v1") => Ok(true),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint entry-abi `{other}` in {}; expected legacy or argv-v1",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint entry-abi in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

pub(crate) fn package_blueprint_trueosfs_scope(manifest_path: &Path) -> Result<bool, String> {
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
        if key.trim() != "fs-scope" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("trueosfs") => Ok(true),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint fs-scope `{other}` in {}; expected trueosfs",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint fs-scope in {}",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

/// Prefer a P core for the VM carrier without requiring one. An omitted value
/// or `"any"` keeps the ordinary, unbiased carrier selection policy.
pub(crate) fn package_blueprint_prefer_performance_core(
    manifest_path: &Path,
) -> Result<bool, String> {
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
        if key.trim() != "vm-core-preference" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("any") => Ok(false),
            Some("performance") => Ok(true),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint vm-core-preference `{other}` in {}; expected any or performance",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint vm-core-preference in {}; expected a string: any or performance",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

/// Request the explicit 20 GiB softcap `universe-ram` VM memory profile and
/// single-instance admission for high-RAM image generation Blueprints.
pub(crate) fn package_blueprint_universe_ram(manifest_path: &Path) -> Result<bool, String> {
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
        if key.trim() != "memory-profile" {
            continue;
        }
        return match toml_string_value(value.trim()).as_deref() {
            Some("default") => Ok(false),
            Some("universe-ram") => Ok(true),
            Some(other) => Err(format!(
                "unsupported trueos-blueprint memory-profile `{other}` in {}; expected default or universe-ram",
                manifest_path.display()
            )),
            None => Err(format!(
                "bad trueos-blueprint memory-profile in {}; expected a string: default or universe-ram",
                manifest_path.display()
            )),
        };
    }
    Ok(false)
}

pub(crate) fn manifest_declared_features(manifest_path: &Path) -> Result<Vec<String>, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_features = false;
    let mut out = Vec::new();
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_features = trimmed == "[features]";
            continue;
        }
        if !in_features || trimmed.is_empty() {
            continue;
        }
        let Some((key, _)) = trimmed.split_once('=') else {
            continue;
        };
        out.push(key.trim().to_string());
    }
    Ok(out)
}

pub(crate) fn manifest_has_dependency(
    manifest_path: &Path,
    dependency_name: &str,
) -> Result<bool, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut in_dependencies = false;
    for line in cargo_toml.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            let section = trimmed.trim_start_matches('[').trim_end_matches(']');
            in_dependencies = matches!(
                section,
                "dependencies" | "dev-dependencies" | "build-dependencies"
            ) || (section.starts_with("target.")
                && matches!(
                    section.rsplit('.').next(),
                    Some("dependencies" | "dev-dependencies" | "build-dependencies")
                ));
            continue;
        }
        if !in_dependencies || trimmed.is_empty() {
            continue;
        }
        let Some((key, _)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() == dependency_name || key.trim().starts_with(&format!("{dependency_name}.")) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn push_app_or_trueos_feature(
    features: &mut Vec<String>,
    feature: &str,
    declared_features: &[String],
    has_trueos_dependency: bool,
) {
    if declared_features.iter().any(|declared| declared == feature) {
        push_feature(features, feature);
    } else if has_trueos_dependency {
        push_feature(features, &format!("trueos/{feature}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn build_env_preserves_quoted_comments_and_resolves_manifest_relative_paths() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("trueos-blueprint-build-env-{nonce}"));
        fs::create_dir_all(root.join("assets#1")).unwrap();
        let manifest = root.join("Cargo.toml");
        fs::write(
            &manifest,
            r#"
[package.metadata.trueos-blueprint.build-env]
"FLAGS" = "-DNAME=\"hello#world\" -DCOUNT=2" # actual comment
'LITERAL' = 'C:\native#data' # backslash stays literal
EMPTY = ""
[package.metadata.trueos-blueprint.build-env-paths] # actual comment
"ASSET_DIR" = "assets#1"
"#,
        )
        .unwrap();
        assert_eq!(
            package_blueprint_build_env(&manifest).unwrap(),
            vec![
                (
                    "FLAGS".to_owned(),
                    "-DNAME=\"hello#world\" -DCOUNT=2".to_owned()
                ),
                ("LITERAL".to_owned(), "C:\\native#data".to_owned()),
                ("EMPTY".to_owned(), String::new()),
            ]
        );
        assert_eq!(
            package_blueprint_build_env_paths(&manifest).unwrap(),
            vec![(
                "ASSET_DIR".to_owned(),
                fs::canonicalize(root.join("assets#1")).unwrap()
            ),]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn build_env_rejects_non_string_values() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let manifest =
            env::temp_dir().join(format!("trueos-blueprint-build-env-invalid-{nonce}.toml"));
        fs::write(
            &manifest,
            "[package.metadata.trueos-blueprint.build-env]\nFLAGS = 42\n",
        )
        .unwrap();
        assert!(
            package_blueprint_build_env(&manifest)
                .unwrap_err()
                .contains("bad build-env value")
        );
        fs::remove_file(manifest).unwrap();
    }

    #[test]
    fn optional_apps_are_skipped_by_default_but_can_be_selected() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("trueos-blueprint-optional-{nonce}"));
        fs::create_dir_all(root.join("apps/cubes")).unwrap();
        fs::write(
            root.join("apps.json"),
            r#"{"apps":[{"name":"cubes","optional":true}]}"#,
        )
        .unwrap();
        fs::write(
            root.join("apps/cubes/Cargo.toml"),
            "[package]\nname = \"cubes\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        assert!(
            package_app_specs(&root, PackageCatalog::Apps)
                .unwrap()
                .is_empty()
        );
        assert!(
            package_app_spec(&root, "cubes", PackageCatalog::Apps)
                .unwrap()
                .is_some()
        );
        fs::remove_file(root.join("apps/cubes/Cargo.toml")).unwrap();
        assert!(
            package_app_specs(&root, PackageCatalog::Apps)
                .unwrap()
                .is_empty()
        );
        assert!(package_app_spec(&root, "cubes", PackageCatalog::Apps).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_pumpkin_workspace_package_and_legacy_lookup() {
        let root = Path::new("/workspace/Pumpkin");
        assert_eq!(
            virtual_package_app_manifest_path(root, "pumpkin"),
            root.join("crates/pumpkin/Cargo.toml")
        );
        assert_eq!(package_app_lookup_name("ferrumc"), "pumpkin");
        assert_eq!(package_app_lookup_name("pumpkin"), "pumpkin");
        assert_eq!(package_app_lookup_name("3dfr"), "3DFluxRefine");
        assert_eq!(package_app_lookup_name("3DFR"), "3DFluxRefine");
    }

    #[test]
    fn package_lookup_is_case_insensitive() {
        assert!("trueos-picasso-example".eq_ignore_ascii_case("TRUEOS-Picasso-Example"));
    }

    #[test]
    fn named_external_apps_keep_cargo_metadata_and_cache_paths_identical() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = env::temp_dir().join(format!("trueos-blueprint-external-cache-{nonce}"));
        let sdk = fixture.join("TRUEOS-Blueprints");
        let app = fixture.join("codex/codex-rs/cli");
        fs::create_dir_all(&sdk).unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(
            sdk.join("apps.json"),
            r#"{"apps":[{"name":"codex-cli","path":"../codex/codex-rs/cli"}]}"#,
        )
        .unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"codex-cli\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let selected = package_app_spec(&sdk, "codex-cli", PackageCatalog::Apps)
            .unwrap()
            .unwrap();
        let work = selected.dir.join("target/work");
        let staged = work.join("source-overlay-app/Cargo.toml");
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::copy(&selected.manifest_path, &staged).unwrap();
        // Cargo emits canonical source identities even when its caller used
        // a catalog path containing ../ to reach another checkout.
        let metadata: crate::CargoMetadata = serde_json::from_value(serde_json::json!({
            "packages": [{
                "id": "cli", "name": "codex-cli", "version": "1.0.0",
                "manifest_path": fs::canonicalize(&staged).unwrap(), "dependencies": []
            }],
            "resolve": {"root": "cli", "nodes": [{"id": "cli", "deps": []}]}
        }))
        .unwrap();
        let inputs = crate::cache_inputs::Dependencies::from_metadata(
            &metadata,
            &staged,
            &selected.dir,
            &work,
        )
        .unwrap();
        assert!(inputs.roots().contains(&fs::canonicalize(app).unwrap()));
        assert!(!inputs.roots().iter().any(|path| path.starts_with(&work)));
        fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn manifest_has_dependency_sees_target_dependencies() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("trueos-blueprint-manifest-{nonce}.toml"));
        fs::write(
            &path,
            r#"
[package]
name = "probe"
version = "0.1.0"

[target.'cfg(any(target_os = "trueos", target_os = "zkvm"))'.dependencies]
trueos = { path = "../../api" }
"#,
        )
        .unwrap();

        assert!(manifest_has_dependency(&path, "trueos").unwrap());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn reads_replicatable_blueprint_metadata() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("trueos-blueprint-capability-{nonce}.toml"));
        fs::write(
            &path,
            r#"
[package]
name = "probe"
version = "0.1.0"

[package.metadata.trueos-blueprint]
replicatable = true
"#,
        )
        .unwrap();

        assert!(package_blueprint_replicatable(&path).unwrap());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn reads_filesystem_independent_blueprint_metadata() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("trueos-blueprint-fs-capability-{nonce}.toml"));
        fs::write(
            &path,
            r#"
[package]
name = "probe"
version = "0.1.0"

[package.metadata.trueos-blueprint]
filesystem-independent = true
"#,
        )
        .unwrap();

        assert!(package_blueprint_filesystem_independent(&path).unwrap());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn reads_argv_entry_abi_from_blueprint_metadata() {
        let path = temporary_manifest("entry-abi", "argv-v1");
        assert!(package_blueprint_argv_entry_v1(&path).unwrap());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn stack_capture_requires_explicit_boolean_metadata_opt_in() {
        let path = temporary_manifest("stack-capture", "invalid");
        for (metadata, expected) in [
            ("", false),
            ("[package.metadata.other]\nstack-capture = true\n", false),
            (
                "[package.metadata.trueos-blueprint]\nstack-capture = false\n",
                false,
            ),
            (
                "[package.metadata.trueos-blueprint]\nstack-capture = true # diagnostic\n",
                true,
            ),
        ] {
            fs::write(&path, format!("[package]\nname = \"probe\"\n{metadata}")).unwrap();
            assert_eq!(package_blueprint_stack_capture(&path).unwrap(), expected);
        }
        fs::write(
            &path,
            "[package.metadata.trueos-blueprint]\nstack-capture = \"true\"\n",
        )
        .unwrap();
        assert!(
            package_blueprint_stack_capture(&path)
                .unwrap_err()
                .contains("stack-capture value")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_trueosfs_scope_from_blueprint_metadata() {
        let path = temporary_manifest("fs-scope", "trueosfs");
        assert!(package_blueprint_trueosfs_scope(&path).unwrap());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn vm_core_preference_defaults_to_any_and_accepts_performance() {
        let path = temporary_manifest("vm-core-preference", "performance");
        for (metadata, expected) in [
            ("", false),
            (
                "[package.metadata.other]\nvm-core-preference = \"performance\"\n",
                false,
            ),
            (
                "[package.metadata.trueos-blueprint.build-env]\nvm-core-preference = \"performance\"\n",
                false,
            ),
            (
                "[package.metadata.trueos-blueprint]\nvm-core-preference = \"any\"\n",
                false,
            ),
            (
                "[package.metadata.trueos-blueprint]\nvm-core-preference = \"performance\" # soft placement\n",
                true,
            ),
        ] {
            fs::write(&path, format!("[package]\nname = \"probe\"\n{metadata}")).unwrap();
            assert_eq!(
                package_blueprint_prefer_performance_core(&path).unwrap(),
                expected
            );
        }
        fs::remove_file(path).unwrap();
        let ptts = Path::new(env!("CARGO_MANIFEST_DIR")).join("apps/ptts/Cargo.toml");
        assert!(package_blueprint_prefer_performance_core(&ptts).unwrap());
    }

    #[test]
    fn vm_core_preference_rejects_unknown_or_non_string_values() {
        let path = temporary_manifest("vm-core-preference", "invalid");
        for value in ["\"efficiency\"", "\"Performance\"", "true", "1", "[]"] {
            fs::write(
                &path,
                format!("[package.metadata.trueos-blueprint]\nvm-core-preference = {value}\n"),
            )
            .unwrap();
            let error = package_blueprint_prefer_performance_core(&path).unwrap_err();
            assert!(error.contains("vm-core-preference"), "{error}");
            assert!(error.contains("any or performance"), "{error}");
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_unknown_entry_abi() {
        let path = temporary_manifest("entry-abi", "argv-v2");
        let error = package_blueprint_argv_entry_v1(&path).unwrap_err();
        assert!(error.contains("expected legacy or argv-v1"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn external_rustc_sysroot_requires_explicit_boolean_opt_out() {
        let path = temporary_manifest("rustc-embed-sysroot", "invalid");
        for (metadata, expected) in [
            ("", true),
            (
                "[package.metadata.other]\nrustc-embed-sysroot = false\n",
                true,
            ),
            (
                "[package.metadata.trueos-blueprint]\nrustc-embed-sysroot = true\n",
                true,
            ),
            (
                "[package.metadata.trueos-blueprint]\nrustc-embed-sysroot = false # external inputs\n",
                false,
            ),
        ] {
            fs::write(&path, format!("[package]\nname = \"probe\"\n{metadata}")).unwrap();
            assert_eq!(
                package_blueprint_rustc_embed_sysroot(&path).unwrap(),
                expected
            );
        }
        fs::write(
            &path,
            "[package.metadata.trueos-blueprint]\nrustc-embed-sysroot = \"false\"\n",
        )
        .unwrap();
        assert!(package_blueprint_rustc_embed_sysroot(&path).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_native_rustc_contract_from_blueprint_metadata() {
        let path = temporary_manifest("rustc-tier", "min");
        assert_eq!(
            package_blueprint_rustc_tier(&path).unwrap(),
            Some(RustcTier::Min)
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_unknown_rustc_tier() {
        let path = temporary_manifest("rustc-tier", "max");
        let error = package_blueprint_rustc_tier(&path).unwrap_err();
        assert!(error.contains("expected min"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_sorted_rustc_payload_dependency_roots() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("trueos-blueprint-rustc-payload-{nonce}.toml"));
        fs::write(
            &path,
            r#"
[package]
name = "probe"
version = "0.1.0"

[package.metadata.trueos-blueprint]
rustc-payload-dependencies = ["trueos", "itoa"]
"#,
        )
        .unwrap();

        assert_eq!(
            package_blueprint_rustc_payload_dependencies(&path).unwrap(),
            vec!["itoa", "trueos"]
        );

        let _ = fs::remove_file(path);
    }

    #[test]
    fn root_catalogs_keep_apps_and_probes_separate() {
        // Exercise the real catalog entries and their relative path mapping
        // without requiring every external sibling checkout on the test host.
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = env::temp_dir().join(format!("trueos-blueprint-catalog-{nonce}"));
        let fixture_root = fixture.join("TRUEOS-Blueprints");
        fs::create_dir_all(&fixture_root).unwrap();
        let root = fixture_root.as_path();
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
        fs::copy(checkout.join("apps.json"), root.join("apps.json")).unwrap();
        let probe_names = [
            "condvar",
            "cross",
            "framework_stack",
            "panick",
            "posix_file_world_probe",
            "posix_fd_probe",
            "redb_probe",
            "redb_multirt",
            "signal_probe",
            "test_some_crates",
            "tokio_fs",
            "tokio_mrt",
            "tokio_net",
            "tokio_rt",
            "tokio_stack",
            "unix_api_probe",
            "wls",
        ];
        fs::write(
            root.join("probes.json"),
            serde_json::json!({ "probes": probe_names }).to_string(),
        )
        .unwrap();
        for catalog in [PackageCatalog::Apps, PackageCatalog::Probes] {
            for app in registered_app_specs(root, catalog).unwrap() {
                assert!(
                    app.dir.starts_with(root),
                    "catalog fixture must use a relative path"
                );
                fs::create_dir_all(&app.dir).unwrap();
                fs::write(
                    app.dir.join("Cargo.toml"),
                    format!("[package]\nname = {:?}\nversion = \"0.1.0\"\n", app.name),
                )
                .unwrap();
            }
        }
        let apps = registered_app_specs(root, PackageCatalog::Apps).unwrap();
        let probes = package_app_specs(root, PackageCatalog::Probes).unwrap();

        for probe_name in probe_names {
            assert!(apps.iter().all(|app| app.name != probe_name));
            let probe = probes
                .iter()
                .find(|probe| probe.name == probe_name)
                .unwrap();
            assert_eq!(probe.dir, root.join("probes").join(probe_name));
        }

        for app_name in ["calculator", "bios", "rebsky", "reticulum", "tantivy"] {
            let app = apps.iter().find(|app| app.name == app_name).unwrap();
            assert_eq!(app.dir, root.join("apps").join(app_name));
        }

        let picasso_example =
            package_app_spec(root, "TRUEOS-PICASSO-EXAMPLE", PackageCatalog::Apps)
                .unwrap()
                .unwrap();
        assert_eq!(picasso_example.name, "trueos-picasso-example");
        assert_eq!(
            picasso_example.dir,
            fs::canonicalize(root.join("../TRUEOS-Picasso-Example")).unwrap()
        );
        assert!(
            package_app_spec(root, "picasso", PackageCatalog::Apps)
                .unwrap()
                .is_none()
        );
        assert!(
            package_app_spec(root, "helio-example", PackageCatalog::Apps)
                .unwrap()
                .is_none()
        );
        for retired in [
            "HelioV",
            "HelioC",
            "HELIO_CHURN_TRUEOS",
            "HELIO_PORTAL_TRUEOS",
        ] {
            assert!(
                package_app_spec(root, retired, PackageCatalog::Apps)
                    .unwrap()
                    .is_none()
            );
        }
        fs::remove_dir_all(fixture).unwrap();
    }

    fn temporary_manifest(key: &str, value: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("trueos-blueprint-{key}-{value}-{nonce}.toml"));
        fs::write(
            &path,
            format!(
                r#"
[package]
name = "probe"
version = "0.1.0"

[package.metadata.trueos-blueprint]
{key} = "{value}"
"#
            ),
        )
        .unwrap();
        path
    }
}

pub(crate) fn example_required_features(
    manifest_path: &Path,
    example_name: &str,
) -> Result<Vec<String>, String> {
    example_specs(manifest_path)?
        .into_iter()
        .find(|example| example.name == example_name)
        .map(|example| example.required_features)
        .ok_or_else(|| format!("unknown example `{example_name}`"))
}

pub(crate) fn example_specs(manifest_path: &Path) -> Result<Vec<ExampleSpec>, String> {
    let cargo_toml = fs::read_to_string(manifest_path).map_err(io_string)?;
    let mut specs = Vec::new();
    let mut in_example = false;
    let mut current_name: Option<String> = None;
    let mut current_required_features = Vec::new();
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_example && let Some(name) = current_name.take() {
                specs.push(ExampleSpec {
                    name,
                    required_features: core::mem::take(&mut current_required_features),
                });
            }
            in_example = trimmed == "[[example]]";
            if in_example {
                current_name = None;
                current_required_features.clear();
            }
            continue;
        }
        if !in_example {
            continue;
        }
        if trimmed.starts_with("name") {
            let Some((_, value)) = trimmed.split_once('=') else {
                continue;
            };
            current_name = Some(value.trim().trim_matches('"').to_string());
        } else if trimmed.starts_with("required-features") {
            let Some((_, value)) = trimmed.split_once('=') else {
                continue;
            };
            current_required_features = parse_string_array(value.trim());
        }
    }
    if in_example && let Some(name) = current_name {
        specs.push(ExampleSpec {
            name,
            required_features: current_required_features,
        });
    }
    Ok(specs)
}
