//! Unit tests for the Blueprint packer.

use super::*;

#[test]
fn native_file_overlays_follow_dependencies_and_preserve_explicit_sources() {
    let root = env::temp_dir().join(format!("trueos-shared-files-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"native-files-test\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        root.join("Cargo.lock"),
        r#"
version = 4
[[package]]
name = "memmap2"
version = "0.9.11"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "tempfile"
version = "3.27.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "walkdir"
version = "2.5.0"
"#,
    )
    .unwrap();
    let explicit = root.join("explicit-tempfile");
    let mut patches = vec![CratePatch::new("tempfile", explicit.clone())];
    add_shared_native_file_overlays(&root, &root.join("work"), &mut patches).unwrap();
    assert_eq!(patches.len(), 2);
    assert_eq!(patches[0].path, explicit);
    let memmap = patches
        .iter()
        .find(|patch| patch.name == "memmap2")
        .unwrap();
    assert!(memmap.path.join("src/trueos.rs").is_file());
    assert!(
        fs::read_to_string(memmap.path.join("src/lib.rs"))
            .unwrap()
            .contains("#[cfg_attr(target_os = \"trueos\", path = \"trueos.rs\")]")
    );
    // A path dependency keeps its source identity instead of being replaced by
    // a same-name registry provider merely because its version matches.
    assert!(!patches.iter().any(|patch| patch.name == "walkdir"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn entrypoint_rewrite_preserves_std_and_explicit_no_std_sources() {
    let root = env::temp_dir().join(format!("trueos-entrypoint-rewrite-{}", std::process::id()));
    let staged = root.join("staged");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(staged.join("src")).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"entrypoint-test\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    for (source, thin, entrypoint) in [
        ("fn main() {}\n", false, true),
        ("#![no_std]\nfn main() {}\n", true, true),
        ("#![no_std]\n#![no_main]\n", true, false),
        (
            "#![cfg_attr(target_os = \"trueos\", no_main)]\nfn main() {}\n#[cfg(target_os = \"trueos\")]\npub extern \"C\" fn _start() -> ! { loop {} }\n",
            false,
            false,
        ),
    ] {
        fs::write(root.join("src/main.rs"), source).unwrap();
        fs::write(staged.join("src/main.rs"), source).unwrap();
        let settings = resolve_build_settings(&root, &manifest, &BuildTarget::Package).unwrap();
        assert_eq!(matches!(settings.flavor, BuildFlavor::ThinNoStd), thin);
        rewrite_staged_source_for_target(&root, &staged, &manifest, &settings).unwrap();
        let rewritten = fs::read_to_string(staged.join("src/main.rs")).unwrap();
        assert_eq!(rewritten.matches("#![no_std]").count(), usize::from(thin));
        if entrypoint {
            assert!(rewritten.starts_with(&format!("#![no_main]\n{source}")));
            assert!(rewritten.contains("pub extern \"C\" fn _start() -> !"));
            assert!(rewritten.contains("trueos_cabi_blueprint_return_to_cli()"));
            assert!(rewritten.contains("trueos_cabi_blueprint_shutdown(core::ptr::null(), 0)"));
            assert!(!rewritten.contains("fn exit("));
        } else {
            assert_eq!(rewritten, source);
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn entrypoint_rewrite_exits_after_main_returns() {
    let root = env::temp_dir().join(format!("trueos-entrypoint-exit-{}", std::process::id()));
    let staged = root.join("staged");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(staged.join("src")).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"entrypoint-exit-test\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    for (index, source) in [
        "fn main() { std::fs::write(\"marker\", b\"returned\").unwrap(); }\n",
        "fn main() -> Result<(), &'static str> { std::fs::write(\"marker\", b\"returned\").unwrap(); Ok(()) }\n",
    ].into_iter().enumerate() {
        fs::write(root.join("src/main.rs"), source).unwrap();
        fs::write(staged.join("src/main.rs"), source).unwrap();
        let settings = resolve_build_settings(&root, &manifest, &BuildTarget::Package).unwrap();
        rewrite_staged_source_for_target(&root, &staged, &manifest, &settings).unwrap();
        let rewritten = fs::read_to_string(staged.join("src/main.rs")).unwrap();
        // Run the generated function inside a module, keeping the host CRT's
        // own _start symbol so this tests process termination without a rig.
        let body = rewritten.trim_start_matches("#![no_main]\n")
            .replace("#[unsafe(no_mangle)]\n", "");
        let fixture = root.join(format!("fixture{index}.rs"));
        let executable = root.join(format!("fixture{index}"));
        fs::write(&fixture, format!(r#"
mod app {{
{body}
}}
static PHASE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[unsafe(no_mangle)]
extern "C" fn trueos_cabi_blueprint_return_to_cli() -> i32 {{
    assert_eq!(std::fs::read("marker").unwrap(), b"returned");
    assert_eq!(PHASE.swap(1, std::sync::atomic::Ordering::SeqCst), 0);
    0
}}
#[unsafe(no_mangle)]
extern "C" fn trueos_cabi_blueprint_shutdown(data: *const u8, len: usize) -> i32 {{
    assert_eq!(PHASE.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(data.is_null());
    assert_eq!(len, 0);
    std::process::exit(0);
}}
fn main() {{ app::_start(); }}
"#)).unwrap();
        let result = Command::new("rustc").arg("--edition=2024").arg(&fixture)
            .arg("-o").arg(&executable).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let mut child = Command::new(&executable).current_dir(&root).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("generated entrypoint did not exit after main returned");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::read(root.join("marker")).unwrap(), b"returned");
        fs::remove_file(root.join("marker")).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn trueos_std_directory_decoder_matches_tdl1() {
    let root = env::temp_dir().join(format!("trueos-std-directory-wire-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let fixture = root.join("directory_wire.rs");
    let executable = root.join("directory_wire");
    let tests = r#"
#[test]
fn empty_and_typed_entries_decode() {
    assert!(trueos_directory_names(b"TDL1\0\0\0\0\0\0\0\0").unwrap().is_empty());
    let names = trueos_directory_names(b"TDL1\0\0\0\0\x02\0\0\0\x02\0\x07\0.system\x01\0\x07\0a.rules").unwrap();
    assert_eq!(names[0].to_bytes(), b".system");
    assert_eq!(names[1].to_bytes(), b"a.rules");
}
#[test]
fn names_preserve_newlines_and_non_utf8_bytes() {
    let names = trueos_directory_names(b"TDL1\0\0\0\0\x02\0\0\0\x01\0\x03\0a\nb\x01\0\x01\0\xff").unwrap();
    assert_eq!(names[0].to_bytes(), b"a\nb");
    assert_eq!(names[1].to_bytes(), b"\xff");
}
#[test]
fn malformed_and_truncated_records_are_rejected() {
    for bytes in [
        b"".as_slice(), b"TDL1", b"BAD!\0\0\0\0\0\0\0\0",
        b"TDL1\x01\0\0\0\0\0\0\0", b"TDL1\0\0\x01\0\0\0\0\0",
        b"TDL1\0\0\0\0\xff\xff\xff\xff",
        b"TDL1\0\0\0\0\x01\0\0\0\x03\0\x01\0a",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\x01\x01\0a",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\x03\0ab",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\0\0",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\x01\0.",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\x02\0..",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\x03\0a/b",
        b"TDL1\0\0\0\0\x01\0\0\0\x01\0\x03\0a\0b",
        b"TDL1\0\0\0\0\0\0\0\0trailing",
    ] {
        assert_eq!(trueos_directory_names(bytes).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
"#;
    fs::write(
        &fixture,
        format!(
            "use std::io;\nmod ffi {{ pub use std::ffi::CString; }}\n{}\n{tests}",
            include_str!("rust_std_trueos_dir_listing.rs"),
        ),
    )
    .unwrap();
    let result = Command::new("rustc")
        .arg("--edition=2024")
        .arg("--test")
        .arg(&fixture)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(Command::new(&executable).status().unwrap().success());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn entrypoint_rewrite_does_not_modify_upstream_source_symlink() {
    let root = env::temp_dir().join(format!("trueos-entrypoint-symlink-{}", std::process::id()));
    let staged = root.join("staged");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(staged.join("src")).unwrap();
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"entrypoint-symlink-test\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let original = "fn main() {}\n";
    fs::write(root.join("src/main.rs"), original).unwrap();
    std::os::unix::fs::symlink(root.join("src/main.rs"), staged.join("src/main.rs")).unwrap();
    let settings = resolve_build_settings(&root, &manifest, &BuildTarget::Package).unwrap();
    rewrite_staged_source_for_target(&root, &staged, &manifest, &settings).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        original
    );
    let rewritten = fs::read_to_string(staged.join("src/main.rs")).unwrap();
    assert!(rewritten.contains("pub extern \"C\" fn _start() -> !"));
    assert!(
        !fs::symlink_metadata(staged.join("src/main.rs"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
mod external_path_overlay_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let serial = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "trueos-blueprint-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create isolated test directory");
        path
    }

    #[test]
    fn app_path_patch_becomes_an_audited_source_overlay() {
        let root = test_dir("path-patch");
        let app = root.join("app");
        let engine = root.join("engine-wgpu");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&engine).unwrap();
        fs::write(
            engine.join("Cargo.toml"),
            "[package]\nname = \"wgpu\"\nversion = \"30.0.0\"\n",
        )
        .unwrap();
        let manifest = app.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[patch.crates-io]\nwgpu = { path = \"../engine-wgpu\" }\n",
        )
        .unwrap();

        let mut patches = Vec::new();
        add_manifest_source_patches(&manifest, &mut patches).unwrap();

        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].key, "wgpu");
        assert_eq!(patches[0].name, "wgpu");
        assert_eq!(patches[0].path, fs::canonicalize(&engine).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_patch_requires_an_immutable_revision() {
        let rev = "3786da941f0042c923fb5981a0edda86b8d38dba";
        assert_eq!(
            pinned_git_patch_revision("stylo", &format!("{{ rev = \"{rev}\" }}")).unwrap(),
            rev
        );
        for value in [
            "{ branch = \"main\" }".to_owned(),
            "{ rev = \"3786da9\" }".to_owned(),
            format!("{{ rev = \"{rev}\", tag = \"v0.20.0\" }}"),
        ] {
            assert!(pinned_git_patch_revision("stylo", &value).is_err());
        }
    }

    #[test]
    fn git_patch_selects_only_the_locked_fork_commit() {
        let git = "https://github.com/t4ce/stylo";
        let rev = "3786da941f0042c923fb5981a0edda86b8d38dba";
        let metadata: CargoMetadata = serde_json::from_value(serde_json::json!({
            "packages": [
                { "id": "registry-stylo", "name": "stylo", "version": "0.20.0",
                  "source": "registry+https://github.com/rust-lang/crates.io-index",
                  "manifest_path": "/registry/stylo/Cargo.toml", "dependencies": [] },
                { "id": "fork-stylo", "name": "stylo", "version": "0.20.0",
                  "source": format!("git+{git}?rev={rev}#{rev}"),
                  "manifest_path": "/checkout/style/Cargo.toml", "dependencies": [] }
            ],
            "resolve": null
        }))
        .unwrap();
        assert_eq!(
            pinned_git_patch_path(&metadata, "stylo", git, rev).unwrap(),
            PathBuf::from("/checkout/style")
        );
        assert!(
            pinned_git_patch_path(&metadata, "stylo", "https://github.com/servo/stylo", rev)
                .is_err()
        );
        assert!(
            pinned_git_patch_path(
                &metadata,
                "stylo",
                git,
                "0000000000000000000000000000000000000000"
            )
            .is_err()
        );
    }

    #[test]
    fn overlay_version_audit_reads_workspace_inheritance() {
        let root = test_dir("workspace-version");
        let member = root.join("style");
        fs::create_dir_all(&member).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"style\"]\n[workspace.package]\nversion = \"0.20.0\"\n",
        )
        .unwrap();
        let manifest = member.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"stylo\"\nversion.workspace = true\n",
        )
        .unwrap();
        assert_eq!(
            package_version(&manifest).unwrap().as_deref(),
            Some("0.20.0")
        );
        fs::remove_file(root.join("Cargo.toml")).unwrap();
        assert!(package_version(&manifest).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_external_workspace_materializes_package_and_dependency_inheritance() {
        let root = test_dir("external-workspace-inheritance");
        let app = root.join("app");
        let helper = root.join("crates/helper");
        let staged = root.join("stage/app/Cargo.toml");
        let work_dir = root.join("work");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(helper.join("src")).unwrap();
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::create_dir_all(staged.parent().unwrap().join("src")).unwrap();
        fs::create_dir_all(&work_dir).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"app\", \"crates/helper\"]\nresolver = \"2\"\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\nrust-version = \"1.85\"\n\n[workspace.dependencies]\nhelper = { features = [\"inherited\", \"shared\"], path = \"crates/helper\", default-features = false }\n",
        )
        .unwrap();
        let app_manifest = app.join("Cargo.toml");
        let source = "[package]\nname = \"external-app\"\nversion.workspace = true\nedition.workspace = true\nrust-version.workspace = true\n\n[dependencies]\nhelper = { workspace = true, features = [\"shared\", \"requested\"] } # caller feature request\n";
        fs::write(&app_manifest, source).unwrap();
        fs::write(&staged, source).unwrap();
        fs::write(
            staged.parent().unwrap().join("src/lib.rs"),
            "pub fn app() {}\n",
        )
        .unwrap();
        fs::write(
            helper.join("Cargo.toml"),
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\ndefault = [\"unwanted\"]\nunwanted = []\ninherited = []\nrequested = []\nshared = []\n",
        )
        .unwrap();
        fs::write(helper.join("src/lib.rs"), "pub fn value() {}\n").unwrap();

        materialize_staged_workspace_package_fields(&app, &staged).unwrap();
        materialize_staged_workspace_dependencies(&app, &work_dir, &staged, &[]).unwrap();
        ensure_standalone_manifest_workspace(&staged).unwrap();

        let staged_text = fs::read_to_string(&staged).unwrap();
        assert!(staged_text.contains("edition = \"2024\""));
        assert!(staged_text.contains("rust-version = \"1.85\""));
        assert!(!staged_text.contains("edition.workspace"));
        assert!(!staged_text.contains("rust-version.workspace"));

        let metadata = Command::new("cargo")
            .arg("metadata")
            .arg("--manifest-path")
            .arg(&staged)
            .arg("--format-version")
            .arg("1")
            .arg("--offline")
            .output()
            .expect("run cargo metadata on staged external app");
        assert!(
            metadata.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
        let packages = metadata["packages"].as_array().unwrap();
        assert!(
            packages
                .iter()
                .any(|package| package["name"] == "external-app")
        );
        let helper_package = packages
            .iter()
            .find(|package| package["name"] == "helper")
            .expect("helper package in staged dependency graph");
        assert_eq!(
            helper_package["manifest_path"].as_str().unwrap(),
            fs::canonicalize(helper.join("Cargo.toml"))
                .unwrap()
                .to_str()
                .unwrap()
        );
        let helper_node = metadata["resolve"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == helper_package["id"])
            .expect("resolved helper dependency node");
        // Workspace options and caller features must survive staging without
        // silently enabling the helper's default feature set.
        assert_eq!(
            helper_node["features"],
            serde_json::json!(["inherited", "requested", "shared"])
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_workspace_member_preserves_lock_before_resolution_and_after_restage() {
        let root = test_dir("staged-workspace-lock");
        let app = root.join("member");
        let work = root.join("work");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::create_dir_all(app.join("target")).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"member\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        let manifest = app.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"locked-member\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(app.join("src/main.rs"), "fn main() {}\n").unwrap();
        let locked = "# Upstream resolution, never rewritten by the packer.\nversion = 4\n\n[[package]]\nname = \"locked-member\"\nversion = \"0.1.0\"\n";
        fs::write(root.join("Cargo.lock"), locked).unwrap();
        // Cargo ignores member-local locks inside a workspace. The staged copy
        // must use the owning workspace lock instead of this stale file.
        fs::write(app.join("Cargo.lock"), "stale member lock\n").unwrap();
        let settings = resolve_build_settings(&app, &manifest, &BuildTarget::Package).unwrap();
        for _ in 0..2 {
            reset_dir(&work).unwrap();
            let staged = staged_manifest_for_overlay(&app, &manifest, &work, &settings, &[], &[])
                .unwrap()
                .expect("entrypoint needs source staging");
            let staged_lock = staged.parent().unwrap().join("Cargo.lock");
            assert_eq!(fs::read_to_string(&staged_lock).unwrap(), locked);
            let output = Command::new("cargo")
                .arg("metadata")
                .arg("--manifest-path")
                .arg(&staged)
                .args(["--format-version", "1", "--offline", "--locked"])
                .output()
                .expect("resolve staged member using preserved lock");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            fs::write(staged_lock, "a later staged resolution\n").unwrap();
            assert_eq!(fs::read_to_string(root.join("Cargo.lock")).unwrap(), locked);
            assert_eq!(
                fs::read_to_string(app.join("Cargo.lock")).unwrap(),
                "stale member lock\n"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workspace_member_overlay_mismatches_use_the_seeded_workspace_lock() {
        let root = test_dir("workspace-overlay-lock");
        let app = root.join("member");
        let overlay = root.join("tokio");
        let staged = root.join("stage");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&overlay).unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"member\"]\n",
        )
        .unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"member\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            overlay.join("Cargo.toml"),
            "[package]\nname = \"tokio\"\nversion = \"1.54.1\"\n",
        )
        .unwrap();
        let workspace_lock = "version = 4\n[[package]]\nname = \"tokio\"\nversion = \"1.52.3\"\n";
        fs::write(root.join("Cargo.lock"), workspace_lock).unwrap();
        fs::write(
            app.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"tokio\"\nversion = \"1.54.1\"\n",
        )
        .unwrap();

        let patches = [CratePatch::new("tokio", overlay)];
        let mismatches = source_overlay_lock_mismatches(&app, &patches).unwrap();
        assert_eq!(mismatches.len(), 1);
        assert_eq!(mismatches[0].name, "tokio");
        assert_eq!(mismatches[0].locked_version, "1.52.3");
        assert_eq!(mismatches[0].overlay_version, "1.54.1");
        seed_staged_lockfile(&app, &staged).unwrap();
        assert_eq!(
            fs::read_to_string(staged.join("Cargo.lock")).unwrap(),
            workspace_lock
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn version_alignment_only_checks_the_selected_workspace_dependency_closure() {
        let root = test_dir("workspace-alignment-closure");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"selected\", \"unrelated\"]\nexclude = [\"shared\", \"host-helper\"]\nresolver = \"3\"\n",
        ).unwrap();
        for (name, version, dependencies) in [
            ("shared", "1.0.0", ""),
            (
                "selected",
                "0.1.0",
                "[dependencies]\nshared = { path = \"../shared\", version = \"1.0\" }\n",
            ),
            (
                "unrelated",
                "0.1.0",
                "[dependencies]\nshared = { path = \"../shared\", version = \"=1.0.0\" }\n",
            ),
            (
                "host-helper",
                "0.1.0",
                "[dependencies]\nshared = { path = \"../shared\", version = \"=1.0.0\" }\n",
            ),
        ] {
            let directory = root.join(name);
            fs::create_dir_all(directory.join("src")).unwrap();
            fs::write(directory.join("src/lib.rs"), "").unwrap();
            fs::write(
                directory.join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n{dependencies}"),
            ).unwrap();
        }
        let generate_lock = || {
            let output = toolchain::cargo_command()
                .arg("generate-lockfile")
                .arg("--offline")
                .arg("--manifest-path")
                .arg(root.join("Cargo.toml"))
                .current_dir(&root)
                .output()
                .expect("generate local workspace lockfile");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        generate_lock();
        let mismatches = [LockMismatch {
            name: "shared".to_owned(),
            locked_version: "1.0.0".to_owned(),
            overlay_version: "1.1.0".to_owned(),
        }];
        let selected = root.join("selected");
        let selected_manifest = selected.join("Cargo.toml");
        let report =
            source_overlay_version_alignment(&selected, &selected_manifest, &mismatches, &[])
                .unwrap();
        assert!(report.incompatible.is_empty());
        assert_eq!(report.compatible_edges, 1);

        let unrelated = root.join("unrelated");
        let report = source_overlay_version_alignment(
            &unrelated,
            &unrelated.join("Cargo.toml"),
            &mismatches,
            &[],
        )
        .unwrap();
        assert_eq!(report.incompatible.len(), 1);
        assert_eq!(report.incompatible[0].parent_name, "unrelated");

        // Host-side dependencies remain part of the selected package's audit.
        let mut manifest = fs::read_to_string(&selected_manifest).unwrap();
        manifest.push_str("\n[build-dependencies]\nhost-helper = { path = \"../host-helper\" }\n");
        fs::write(&selected_manifest, manifest).unwrap();
        generate_lock();
        let report =
            source_overlay_version_alignment(&selected, &selected_manifest, &mismatches, &[])
                .unwrap();
        assert_eq!(report.incompatible.len(), 1);
        assert_eq!(report.incompatible[0].parent_name, "host-helper");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn staged_standalone_lock_is_a_private_copy_even_when_source_is_a_symlink() {
        let root = test_dir("staged-private-lock");
        let app = root.join("standalone");
        let staged = root.join("stage");
        fs::create_dir_all(&app).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("Cargo.lock"), "unrelated outer workspace\n").unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"standalone\"\nversion = \"0.1.0\"\n[workspace]\n",
        )
        .unwrap();
        let lock = root.join("pinned.lock");
        fs::write(&lock, "standalone pins\n").unwrap();
        std::os::unix::fs::symlink(&lock, app.join("Cargo.lock")).unwrap();
        copy_app_tree(&app, &staged).unwrap();
        seed_staged_lockfile(&app, &staged).unwrap();
        assert!(
            !fs::symlink_metadata(staged.join("Cargo.lock"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(staged.join("Cargo.lock")).unwrap(),
            "standalone pins\n"
        );
        fs::write(staged.join("Cargo.lock"), "staged pins\n").unwrap();
        assert_eq!(fs::read_to_string(&lock).unwrap(), "standalone pins\n");
        assert_eq!(
            fs::read_to_string(root.join("Cargo.lock")).unwrap(),
            "unrelated outer workspace\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_relative_dependency_keeps_its_original_package_identity() {
        let root = test_dir("staged-path");
        let app = root.join("app");
        let engine = root.join("engine");
        let staged = root.join("staged/Cargo.toml");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&engine).unwrap();
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(
            engine.join("Cargo.toml"),
            "[package]\nname = \"engine\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let source = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nengine = { path = \"../engine\" }\n";
        let original = app.join("Cargo.toml");
        fs::write(&original, source).unwrap();
        fs::write(&staged, source).unwrap();

        canonicalize_staged_manifest_paths_from_original(&original, &staged).unwrap();

        let rewritten = fs::read_to_string(&staged).unwrap();
        let canonical = fs::canonicalize(engine).unwrap();
        assert!(rewritten.contains(&format!(
            "engine = {{ path = \"{}\" }}",
            canonical.display()
        )));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_external_table_path_dependencies_resolve_from_original_manifest() {
        let root = test_dir("staged-external-table-paths");
        let app = root.join("app");
        let staged_dir = root.join("stage/app");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::create_dir_all(staged_dir.join("src")).unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"external-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies.helper]\npath = \"../helper\"\n\n[dev-dependencies.dev_helper]\npath = \"../dev-helper\"\n\n[build-dependencies.build_helper]\npath = \"../build-helper\"\n\n[target.'cfg(unix)'.dependencies.target_helper]\npath = \"../target-helper\"\n",
        )
        .unwrap();
        fs::write(
            staged_dir.join("Cargo.toml"),
            fs::read(app.join("Cargo.toml")).unwrap(),
        )
        .unwrap();
        fs::write(app.join("src/lib.rs"), "pub fn app() {}\n").unwrap();
        fs::write(staged_dir.join("src/lib.rs"), "pub fn app() {}\n").unwrap();

        for name in ["helper", "dev-helper", "build-helper", "target-helper"] {
            let package = root.join(name);
            fs::create_dir_all(package.join("src")).unwrap();
            fs::write(
                package.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                    name.replace('-', "_")
                ),
            )
            .unwrap();
            fs::write(package.join("src/lib.rs"), "pub fn value() {}\n").unwrap();
        }

        canonicalize_staged_manifest_paths_from_original(
            &app.join("Cargo.toml"),
            &staged_dir.join("Cargo.toml"),
        )
        .unwrap();
        ensure_standalone_manifest_workspace(&staged_dir.join("Cargo.toml")).unwrap();
        let staged_text = fs::read_to_string(staged_dir.join("Cargo.toml")).unwrap();
        for name in ["helper", "dev-helper", "build-helper", "target-helper"] {
            let canonical = fs::canonicalize(root.join(name)).unwrap();
            assert!(
                staged_text.contains(&format!("path = \"{}\"", canonical.display())),
                "did not canonicalize {name}: {staged_text}"
            );
        }

        let metadata = Command::new("cargo")
            .arg("metadata")
            .arg("--manifest-path")
            .arg(staged_dir.join("Cargo.toml"))
            .arg("--format-version")
            .arg("1")
            .arg("--offline")
            .output()
            .expect("run cargo metadata for staged table dependencies");
        assert!(
            metadata.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
        let packages = metadata["packages"].as_array().unwrap();
        for name in ["helper", "dev_helper", "build_helper", "target_helper"] {
            assert!(packages.iter().any(|package| package["name"] == name));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_workspace_only_keeps_the_selected_root_package() {
        let root = test_dir("staged-workspace-members");
        let manifest = root.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = [\n    \".\",\n    \"crates/renderer\",\n]\ndefault-members = [\"crates/renderer\"]\nresolver = \"3\"\n\n[workspace.dependencies]\nserde = \"1\"\n",
        )
        .unwrap();

        isolate_staged_workspace_members(&manifest).unwrap();

        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = [\".\"]\ndefault-members = [\".\"]\nresolver = \"3\"\n\n[workspace.dependencies]\nserde = \"1\"\n"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod source_rewrite_tests {
    use super::*;

    #[test]
    fn rewrites_supported_collection_imports_without_touching_hash_map_internals() {
        let source = "\
use std::collections::HashMap;
use std::collections::{HashMap, HashSet};
use std::collections::{HashMap, HashSet, VecDeque};
use std::collections::HashMap as StdHashMap;
use std::collections::{HashMap, hash_map::{Iter, Keys}};
type Ordered = std::collections::BTreeMap<u8, u8>;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::time::Instant as StdInstant;
let start = std::time::Instant::now();
";

        let rewritten = rewrite_trueos_collection_imports_in_source(source);

        assert!(rewritten.contains("use trueos::collections::HashMap;"));
        assert!(rewritten.contains("use trueos::collections::{HashMap, HashSet};"));
        assert!(rewritten.contains(
            "use std::collections::{VecDeque, HashMap};\nuse trueos::collections::{HashSet};"
        ));
        assert!(rewritten.contains("use std::collections::HashMap as StdHashMap;"));
        assert!(rewritten.contains("type Ordered = trueos::collections::BTreeMap<u8, u8>;"));
        assert!(rewritten.contains("use std::collections::{HashMap, hash_map::{Iter, Keys}};"));
        assert!(rewritten.contains("use std::time::{Duration, SystemTime, UNIX_EPOCH};"));
        assert!(rewritten.contains("use trueos::clock::Instant;"));
        assert!(rewritten.contains("use std::time::Instant as StdInstant;"));
        assert!(rewritten.contains("let start = trueos::clock::Instant::now();"));
    }
}

#[cfg(test)]
mod rustc_payload_tests {
    use super::*;

    fn dependency(name: &str, package_id: &str, kind: Option<&str>) -> MetadataNodeDep {
        MetadataNodeDep {
            name: name.to_owned(),
            pkg: package_id.to_owned(),
            dep_kinds: vec![MetadataDepKind {
                kind: kind.map(str::to_owned),
                target: None,
            }],
        }
    }

    fn artifact(
        package_id: &str,
        crate_name: &str,
        file_name: &str,
    ) -> cargo_output::CargoTargetMetadataArtifact {
        cargo_output::CargoTargetMetadataArtifact {
            package_id: package_id.to_owned(),
            crate_name: crate_name.to_owned(),
            source_path: PathBuf::from(format!("/source/{crate_name}/lib.rs")),
            path: PathBuf::from(format!("/target/deps/{file_name}")),
        }
    }

    #[test]
    fn payload_selection_walks_normal_target_closure_by_package_id() {
        let metadata = CargoMetadata {
            packages: Vec::new(),
            resolve: Some(MetadataResolve {
                root: Some("root".to_owned()),
                nodes: vec![
                    MetadataNode {
                        id: "root".to_owned(),
                        features: Vec::new(),
                        deps: vec![
                            dependency("payload-alias", "payload", None),
                            dependency("host-tool", "host", Some("build")),
                        ],
                    },
                    MetadataNode {
                        id: "payload".to_owned(),
                        features: Vec::new(),
                        deps: vec![
                            dependency("same_v1", "same-1", None),
                            dependency("same_v2", "same-2", None),
                            dependency("build-helper", "build-helper", Some("build")),
                        ],
                    },
                    MetadataNode {
                        id: "same-1".to_owned(),
                        features: Vec::new(),
                        deps: Vec::new(),
                    },
                    MetadataNode {
                        id: "same-2".to_owned(),
                        features: Vec::new(),
                        deps: Vec::new(),
                    },
                ],
            }),
        };
        let artifacts = vec![
            artifact("build-helper", "build_helper", "libbuild_helper-a.rmeta"),
            artifact("host", "host_tool", "libhost_tool-a.rmeta"),
            artifact("payload", "payload_lib", "libpayload_lib-a.rmeta"),
            artifact("same-1", "same", "libsame-1111111111111111.rmeta"),
            artifact("same-2", "same", "libsame-2222222222222222.rmeta"),
        ];

        let selected =
            select_rustc_payload(&metadata, &["payload-alias".to_owned()], &artifacts).unwrap();

        assert_eq!(selected.direct_externs.len(), 1);
        assert_eq!(selected.direct_externs[0].alias, "payload_alias");
        assert_eq!(selected.direct_externs[0].crate_name, "payload_lib");
        assert_eq!(
            selected
                .artifacts
                .iter()
                .map(|artifact| artifact.package_id.as_str())
                .collect::<Vec<_>>(),
            vec!["payload", "same-1", "same-2"]
        );
    }

    #[test]
    fn payload_selection_rejects_alias_actual_name_collision() {
        let metadata = CargoMetadata {
            packages: Vec::new(),
            resolve: Some(MetadataResolve {
                root: Some("root".to_owned()),
                nodes: vec![
                    MetadataNode {
                        id: "root".to_owned(),
                        features: Vec::new(),
                        deps: vec![dependency("same", "payload", None)],
                    },
                    MetadataNode {
                        id: "payload".to_owned(),
                        features: Vec::new(),
                        deps: vec![dependency("transitive", "transitive", None)],
                    },
                    MetadataNode {
                        id: "transitive".to_owned(),
                        features: Vec::new(),
                        deps: Vec::new(),
                    },
                ],
            }),
        };
        let artifacts = vec![
            artifact("payload", "payload_lib", "libpayload_lib-a.rmeta"),
            artifact("transitive", "same", "libsame-a.rmeta"),
        ];

        let error = select_rustc_payload(&metadata, &["same".to_owned()], &artifacts).unwrap_err();

        assert!(error.contains("collides"));
    }

    #[test]
    fn isolated_payload_dependency_keeps_only_resolved_api_features() {
        let metadata = CargoMetadata {
            packages: vec![
                MetadataPackage {
                    id: "root".to_owned(),
                    name: "compiler".to_owned(),
                    version: "0.1.0".to_owned(),
                    source: None,
                    manifest_path: PathBuf::new(),
                    dependencies: vec![MetadataDependency {
                        name: "trueos".to_owned(),
                        rename: None,
                        req: "*".to_owned(),
                        path: Some(PathBuf::from("/sdk/api")),
                        kind: None,
                        target: None,
                    }],
                    features: BTreeMap::new(),
                },
                MetadataPackage {
                    id: "trueos".to_owned(),
                    name: "trueos".to_owned(),
                    version: "0.1.0".to_owned(),
                    source: None,
                    manifest_path: PathBuf::new(),
                    dependencies: Vec::new(),
                    features: BTreeMap::from([
                        ("default-global-allocator".to_owned(), Vec::new()),
                        ("tokio-runtime".to_owned(), Vec::new()),
                    ]),
                },
            ],
            resolve: Some(MetadataResolve {
                root: Some("root".to_owned()),
                nodes: vec![
                    MetadataNode {
                        id: "root".to_owned(),
                        features: vec!["host-compiler".to_owned()],
                        deps: vec![dependency("trueos", "trueos", None)],
                    },
                    MetadataNode {
                        id: "trueos".to_owned(),
                        features: vec![
                            "default-global-allocator".to_owned(),
                            "dep:internal-detail".to_owned(),
                        ],
                        deps: Vec::new(),
                    },
                ],
            }),
        };

        let dependencies = rustc_payload_dependencies(&metadata, &["trueos".to_owned()]).unwrap();

        assert_eq!(dependencies.len(), 1);
        assert_eq!(dependencies[0].alias, "trueos");
        assert_eq!(dependencies[0].package_name, "trueos");
        assert_eq!(dependencies[0].version, "0.1.0");
        assert_eq!(dependencies[0].path.as_deref(), Some(Path::new("/sdk/api")));
        assert_eq!(dependencies[0].features, vec!["default-global-allocator"]);
    }
}

#[cfg(test)]
mod version_alignment_tests {
    use super::{MetadataDependency, declared_dependency_for_resolved_edge};

    fn dependency(name: &str, rename: Option<&str>, req: &str) -> MetadataDependency {
        MetadataDependency {
            name: name.to_string(),
            rename: rename.map(str::to_string),
            req: req.to_string(),
            path: None,
            kind: None,
            target: None,
        }
    }

    #[test]
    fn resolved_dependency_name_selects_the_matching_compatibility_alias() {
        let dependencies = vec![
            dependency("mio", Some("mio-0_6"), "~0.6"),
            dependency("mio", Some("mio-0_7"), "~0.7"),
            dependency("mio", Some("mio-0_8"), "~0.8"),
            dependency("mio", Some("mio-1_0"), "1.0"),
        ];

        let selected = declared_dependency_for_resolved_edge(&dependencies, "mio_1_0")
            .expect("resolved mio compatibility edge");

        assert_eq!(selected.rename.as_deref(), Some("mio-1_0"));
        assert_eq!(selected.req, "1.0");
        assert!(declared_dependency_for_resolved_edge(&dependencies, "mio").is_none());
    }

    #[test]
    fn resolved_dependency_name_normalizes_unrenamed_hyphens() {
        let dependencies = vec![dependency("signal-hook", None, "~0.3")];

        let selected = declared_dependency_for_resolved_edge(&dependencies, "signal_hook")
            .expect("resolved signal-hook edge");

        assert_eq!(selected.name, "signal-hook");
    }
}

#[cfg(test)]
mod workspace_dependency_tests {
    use super::*;

    #[test]
    fn absolute_workspace_path_is_not_a_workspace_inherited_dependency() {
        let line = "trueos = { path = \"/home/build/workspace/trueos-blueprints/api\", features = [\"tokio-runtime\"] }";
        assert_eq!(workspace_dependency_name(line), None);
    }

    #[test]
    fn vendored_workspace_dependency_keeps_the_overlay_canonical_path() {
        let canonical = PathBuf::from("/sdk/vendor/hyper-1.10.0");
        let patches = [CratePatch::new("hyper", canonical.clone())];

        let resolved = workspace_dependency_vendor_path(
            &patches,
            Path::new("/staging/work/package"),
            "hyper",
            Path::new("/fallback/vendor/hyper-1.10.0"),
        );

        assert_eq!(resolved, canonical);
    }

    #[test]
    fn trueos_workspace_dependency_uses_the_canonical_sdk_path() {
        let resolved = materialized_workspace_dependency(
            Path::new("/sdk/apps/example"),
            Path::new("/sdk"),
            Path::new("/staging/work/example"),
            &[],
            "trueos",
        )
        .expect("materialize trueos workspace dependency");

        assert_eq!(resolved, "trueos = { path = \"/sdk/api\" }");
    }

    #[test]
    fn direct_trueos_dependency_rewrite_preserves_options() {
        let line =
            "trueos = { path = \"../../api\", features = [\"tokio-runtime\"], optional = true }";
        let rewritten = dependency_with_rewritten_path(line, "trueos", Path::new("/sdk/api"))
            .expect("rewrite direct trueos dependency");

        assert_eq!(
            rewritten,
            "trueos = { path = \"/sdk/api\", features = [\"tokio-runtime\"], optional = true }"
        );
    }

    #[test]
    fn direct_blueprint_dependency_rewrite_supports_other_crates() {
        let line = "trueos-math = { path = \"../../crates/trueos-math\" }";
        let (dependency, _) = inline_dependency_name_and_path(line)
            .expect("recognize direct Blueprint crate dependency");
        assert_eq!(
            dependency_with_rewritten_path(line, dependency, Path::new("/sdk/crates/trueos-math"),),
            Some("trueos-math = { path = \"/sdk/crates/trueos-math\" }".to_string())
        );
    }
}

#[cfg(test)]
mod terminal_platform_vendor_tests {
    use super::*;

    #[test]
    fn terminal_stack_uses_the_pinned_shared_vendor() {
        for (package, vendor_dir) in [
            ("crossterm", "crossterm-0.29.0-trueos"),
            ("rustix", "rustix-1.1.4-trueos"),
            ("signal-hook-mio", "signal-hook-mio-0.2.5-trueos"),
        ] {
            assert!(BLUEPRINT_VENDOR_PATCHES.contains(&(package, vendor_dir)));
            assert!(
                blueprint_vendor_path(Path::new(env!("CARGO_MANIFEST_DIR")), vendor_dir)
                    .join("Cargo.toml")
                    .is_file()
            );
        }
    }

    #[test]
    fn crossterm_0_28_overlay_forwards_to_the_shared_backend() {
        let root = env::temp_dir().join(format!("trueos-crossterm-overlay-{}", std::process::id()));
        let staged = stage_crossterm_0_28_overlay(&root).unwrap();
        let manifest = staged.join("Cargo.toml");
        assert_eq!(
            package_version(&manifest).unwrap().as_deref(),
            Some("0.28.1")
        );
        let manifest = fs::read_to_string(manifest).unwrap();
        assert!(manifest.contains(r#"package = "crossterm", version = "=0.29.0""#));
        assert_eq!(
            fs::read_to_string(staged.join("lib.rs")).unwrap(),
            "pub use crossterm_trueos::*;\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn terminal_platform_forks_use_persistent_mio_eventflow() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let crossterm = fs::read_to_string(
            blueprint_vendor_path(root, "crossterm-0.29.0-trueos")
                .join("src/event/source/unix/mio.rs"),
        )
        .unwrap();
        let signal_hook = fs::read_to_string(
            blueprint_vendor_path(root, "signal-hook-mio-0.2.5-trueos").join("src/lib.rs"),
        )
        .unwrap();

        assert!(crossterm.contains("trueos_set_nonblocking(tty_raw_fd)?;"));
        assert!(crossterm.contains("trueos_cabi_blueprint_terminal_surface_snapshot_v1"));
        // Retained TTY readability is drained without blocking; ordinary waits
        // still use the caller's remaining timeout on the persistent Mio poll.
        let compact = crossterm.split_whitespace().collect::<String>();
        assert_eq!(crossterm.matches("Poll::new()?").count(), 1);
        assert!(compact.contains(concat!(
            "self.poll.poll(&mutself.events,",
            "ifpending_tty_readable{Some(Duration::ZERO)}",
            "else{timeout.leftover()},)",
        )));
        assert!(!crossterm.contains("SURFACE_POLL_SLICE"));
        assert!(!crossterm.contains("crossterm-resize-probe"));
        assert!(!crossterm.contains("trueos_mio_selector"));
        assert!(!crossterm.contains("mio::io"));
        assert!(signal_hook.contains("type Error = MioIoError;"));
        assert!(!signal_hook.contains("mio::io"));
    }
}

#[cfg(test)]
mod shared_vendor_tests {
    use super::*;

    #[test]
    fn shared_vendor_sources_exist_and_have_no_local_duplicates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (name, relative) in SHARED_VENDOR_PATHS {
            assert!(
                root.join(relative).join("Cargo.toml").is_file(),
                "missing {relative}"
            );
            assert!(!root.join("vendor").join(name).exists(), "duplicate {name}");
            assert_eq!(
                find_blueprint_vendor_dir(&root.join("apps/Frog"), name),
                Some(root.join(relative)),
            );
        }
    }

    #[test]
    fn absent_shared_source_does_not_select_a_local_copy() {
        let fixture =
            env::temp_dir().join(format!("blueprint-shared-vendor-{}", std::process::id()));
        reset_dir(&fixture).unwrap();
        let root = fixture.join("TRUEOS-Blueprints");
        fs::create_dir_all(root.join("vendor/mio-1.2.0")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"trueos-blueprint\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("apps.json"), "{}").unwrap();
        let selected = find_blueprint_vendor_dir(&root, "mio-1.2.0").unwrap();
        assert_eq!(selected, root.join("../TRUEOS/vendor/mio-1.2.0"));
        assert!(!selected.is_dir());
        assert!(add_blueprint_vendor_patches(&root, &mut Vec::new()).is_err());
        fs::remove_dir_all(fixture).unwrap();
    }
}
