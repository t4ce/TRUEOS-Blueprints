# N64 live wireframe

This on-demand Blueprint embeds the homebrew cartridge used for the earlier
trace and initializes an adapted Gopher64 CPU, memory, PIF boot and RSP core.
It validates the ROM's SHA-256, executes the boot code with a 50-million CPU
instruction limit, then continuously runs the game from one emulated video
update to the next (with a per-frame instruction limit). Live RDP triangle
edges feed the existing TRUEOS native GPU line renderer. Outlines are retained
per color-buffer address across VI updates, clipped to the RDP scissor, and
removed where fill-mode rectangles overwrite them. The VI origin selects the
displayed buffer. For reused buffers, a depth clear covering the subsequent
drawing scissor is treated as the start of a new outline pass; this is an
approximation, not a guarantee that the color buffer was cleared. The display
is still a wireframe, not an N64 framebuffer: fills themselves, textures,
depth, blending and other raster effects are not rendered or written to RDRAM.
Framebuffer aliasing, full VI scanout and interlaced scissor fields are not modeled.
For display, the VI ranges and scale registers estimate the source extent;
the outline image is centered and fitted to the UI4 frame without stretching.
Shaded triangles use their initial RDP shade color for the outline; triangles
without shade data remain gray. This is not a texture color or the final
color-combiner result. On kernels and Intel adapters advertising colored line
streaming, one ordered native line-list draw carries per-vertex color and
reuses resident storage after retirement. Other adapters and older kernels use
the existing ordered color batches and report that fallback in the shell.
The packaged vertex-color shader is the existing authenticated Voxy headless
bake, recovered from TRUEOS commit `8f4ed4a2c` and verified against the
kernel's package-1 SHA-256 trust record. It uses clip-space positions, not the
Voxy camera transform. The streaming line path has not yet been verified on
TRUEOS hardware.
RDP completion uses an adaptation of Gopher64's approximate timing model.
Slow frames are logged at most once every five seconds with emulation,
composition and renderer-call timings and the line and color-draw counts.
The renderer-call time includes uploads, submission, waits and publication;
it is not a measurement of hardware rasterization alone.

The embedded homebrew remains the startup default. In the attached VMX
minishell, enter `list` to show up to nine `.z64` files under the app directory
and its visible subdirectories, then enter a number `1` through `9` to load
that entry. Run `list` again to refresh the selection after files change. Files
are read from TRUEOSFS and are not embedded or published with the Blueprint.
Currently cartridge initialization supports the embedded homebrew, Super Mario
64's `NSM` cartridge ID, and EverDrive headers declaring no save, 4 Kbit EEPROM,
or 16 Kbit EEPROM. Other save configurations are rejected explicitly.

The current ROM's EEPROM is loaded from and saved to
`apps/n64/saves/<ROM SHA-256>/cartridge.eep` in the Blueprint's TRUEOSFS app
directory. A missing save starts erased; read, write and malformed-save errors
are reported. Writes are persisted when the cartridge requests them. This is
an EEPROM save, not a full emulator save state. Other cartridge save types are
not yet supported.

There are no game controls or audio output. Cartridge RTC calendar reads abort
explicitly and the emulator RNG uses a fixed seed. The core requires x86-64
SSSE3 and SSE4.1. The earlier batched colored wireframe was observed on TRUEOS
hardware; EEPROM persistence has not yet been verified there.

The Blueprint no longer plays the recorded trace. The separate Ubuntu-only
[host-gl experiment](host-gl/README.md) retains its trace and synthetic modes.

The ROM is from [N64brew Game Jam 2024 release 1.2.1](https://github.com/n64brew/N64brew-GameJam2024/releases/tag/1.2.1),
SHA-256 `6856206289fbfc9a79cae73c19f51fec9e383de550e058556e26dead925cfae1`.
Its MIT notice is in [assets/LICENSE-N64brew](assets/LICENSE-N64brew). The
headless core is adapted from Gopher64 and distributed under GPLv3; see its
[NOTICE](gopher64-core/NOTICE) and [LICENSE](gopher64-core/LICENSE).

Build without publishing or deploying, from the Blueprints repository root:

```sh
TRUEOS_BLUEPRINT_SKIP_APPS_PUBLISH=1 cargo run --bin trueos-blueprint -- n64
```

Run the host boot tests outside the repository so the TRUEOS-oriented
`build-std` configuration does not affect the host test harness:

```sh
BLUEPRINTS="$PWD"
(cd / && cargo test --manifest-path "$BLUEPRINTS/apps/n64/Cargo.toml" --target x86_64-unknown-linux-gnu --lib)
```
