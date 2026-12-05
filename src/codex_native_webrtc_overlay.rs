//! Adapt the pinned upstream voice transport to native TRUEOS sockets.
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn stage_rtc_shared(work: &Path) -> Result<PathBuf, String> {
    let staged = stage(work, "rtc-shared-0.20.3")?;
    rewrite(
        &staged.join("Cargo.toml"),
        &[(
            "[target.\"cfg(not(windows))\".dependencies.nix]",
            "[target.'cfg(all(not(windows), not(target_os = \"trueos\")))'.dependencies.nix]",
        )],
    )?;
    // The guest supplies its actual native bind address. Skip libc's
    // getifaddrs backend, including its non-TRUEOS sockaddr layouts.
    rewrite(
        &staged.join("src/ifaces/ffi/mod.rs"),
        &[
            (
                "#[cfg(target_family = \"unix\")]",
                "#[cfg(all(unix, not(target_os = \"trueos\")))]",
            ),
            (
                "#[cfg(not(any(target_family = \"windows\", target_family = \"unix\")))]",
                "#[cfg(any(target_os = \"trueos\", not(any(windows, unix))))]",
            ),
        ],
    )?;
    Ok(staged)
}

pub(crate) fn stage_quinn_udp(work: &Path) -> Result<PathBuf, String> {
    let staged = stage(work, "quinn-udp-0.6.1")?;
    rewrite(
        &staged.join("src/lib.rs"),
        &[
            (
                "#[cfg(unix)]",
                "#[cfg(all(unix, not(target_os = \"trueos\")))]",
            ),
            (
                "#[cfg(any(unix, windows))]\nmod cmsg;",
                "#[cfg(any(all(unix, not(target_os = \"trueos\")), windows))]\nmod cmsg;",
            ),
            (
                "// No ECN support\n",
                "#[cfg(target_os = \"trueos\")]\n#[path = \"trueos.rs\"]\nmod imp;\n\n// No ECN support\n",
            ),
            (
                "#[cfg(not(wasm_browser))]\npub struct UdpSockRef<'a>(socket2::SockRef<'a>);",
                "#[cfg(not(any(wasm_browser, target_os = \"trueos\")))]\npub struct UdpSockRef<'a>(socket2::SockRef<'a>);\n\n\
          #[cfg(target_os = \"trueos\")]\npub struct UdpSockRef<'a>(core::marker::PhantomData<&'a ()>);",
            ),
        ],
    )?;
    // This state exposes the portable UDP types. The WebRTC Tokio adapter
    // does the actual I/O without a Unix file descriptor.
    fs::write(
        staged.join("src/trueos.rs"),
        include_str!("../vendor/quinn-udp-0.5.14/src/trueos.rs").replace(
            "use Quinn's TRUEOS Tokio UDP runtime",
            "use the native Tokio UDP runtime",
        ),
    )
    .map_err(crate::io_string)?;
    Ok(staged)
}

pub(crate) fn stage_webrtc(work: &Path) -> Result<PathBuf, String> {
    let staged = stage(work, "webrtc-0.20.3")?;
    rewrite(
        &staged.join("src/runtime/tokio.rs"),
        &[
            (
                "        let batch = ::quinn_udp::UdpSocketState::new",
                "        #[cfg(not(target_os = \"trueos\"))]\n        let batch = ::quinn_udp::UdpSocketState::new",
            ),
            (
                "            batch: Arc::new(batch),",
                "            #[cfg(not(target_os = \"trueos\"))]\n            batch: Arc::new(batch),",
            ),
            (
                "#[derive(Clone)]\nstruct UdpSocket",
                "#[derive(Clone)]\n#[cfg_attr(target_os = \"trueos\", derive(Debug))]\nstruct UdpSocket",
            ),
            (
                "    batch: Arc<::quinn_udp::UdpSocketState>,",
                "    #[cfg(not(target_os = \"trueos\"))]\n    batch: Arc<::quinn_udp::UdpSocketState>,",
            ),
            (
                "impl std::fmt::Debug for UdpSocket",
                "#[cfg(not(target_os = \"trueos\"))]\nimpl std::fmt::Debug for UdpSocket",
            ),
            (
                "impl AsyncUdpSocket for UdpSocket",
                "#[cfg(not(target_os = \"trueos\"))]\nimpl AsyncUdpSocket for UdpSocket",
            ),
            (
                "#[derive(Debug)]\nstruct TcpListener",
                "#[cfg(target_os = \"trueos\")]\ninclude!(\"trueos_udp.rs\");\n\n#[derive(Debug)]\nstruct TcpListener",
            ),
        ],
    )?;
    fs::write(
        staged.join("src/runtime/trueos_udp.rs"),
        include_str!("webrtc_udp_trueos.rs"),
    )
    .map_err(crate::io_string)?;
    Ok(staged)
}

pub(crate) fn stage_opus(work: &Path) -> Result<PathBuf, String> {
    let staged = stage(work, "opusic-sys-0.7.5")?;
    // Keep Opus's assertions, but avoid the host stack guard, stdio and
    // allocation imports. TRUEOS supplies allocation inside the Blueprint.
    rewrite(
        &staged.join("build.rs"),
        &[(
            "    configure_cpu_features(&mut cmake);",
            r#"    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("trueos") {
        cmake.define("OPUS_STACK_PROTECTOR", "OFF")
            .define("OPUS_FORTIFY_SOURCE", "OFF")
            .cflag("-DTRUEOS_NATIVE_OPUS")
            .cflag("-Dmalloc=trueos_blueprint_c_malloc")
            .cflag("-Dfree=trueos_blueprint_c_free")
            .cflag("-fno-math-errno");
    }

    configure_cpu_features(&mut cmake);"#,
        )],
    )?;
    rewrite(
        &staged.join("opus/celt/arch.h"),
        &[(
            r#"   fprintf (stderr, "Fatal (internal) error in %s, line %d: %s\n", file, line, str);"#,
            r#"#ifndef TRUEOS_NATIVE_OPUS
   fprintf (stderr, "Fatal (internal) error in %s, line %d: %s\n", file, line, str);
#endif"#,
        )],
    )?;
    Ok(staged)
}

fn stage(work: &Path, crate_id: &str) -> Result<PathBuf, String> {
    let source = crate::find_cargo_registry_crate(crate_id)
        .ok_or_else(|| format!("missing upstream Codex voice dependency {crate_id}"))?;
    let staged = work.join("source-overlay-crates").join(crate_id);
    crate::reset_dir(&staged)?;
    crate::copy_app_tree(&source, &staged)?;
    Ok(staged)
}

fn rewrite(path: &Path, replacements: &[(&str, &str)]) -> Result<(), String> {
    let mut source = fs::read_to_string(path).map_err(crate::io_string)?;
    for (from, to) in replacements {
        if !source.contains(from) {
            return Err(format!(
                "upstream voice source {} has no {from:?}",
                path.display()
            ));
        }
        source = source.replace(from, to);
    }
    fs::write(path, source).map_err(crate::io_string)
}
