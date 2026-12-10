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
With the matching kernel, the colored path reserves its entire 524,288-line
budget once: about 36 MiB of system DRAM for the two upload buffers and about
36 MiB for their Render0-resident copy. The kernel maps the resident allocation
on the first nonempty draw and keeps its GPU addresses fixed for the lifetime of
the source buffers. Frames write only their live geometry; a larger frame does
not resize either allocation. The budget is a capacity, not a frame-rate or
allocation guarantee. Older kernels do not provide the fixed resident policy.
The packaged vertex-color shader is the existing authenticated Voxy headless
bake, recovered from TRUEOS commit `8f4ed4a2c` and verified against the
kernel's package-1 SHA-256 trust record. It uses clip-space positions, not the
Voxy camera transform.
RDP completion uses an adaptation of Gopher64's approximate timing model.
Slow frames are logged at most once every five seconds with emulation,
audio submission, composition and renderer-call timings and the line and
color-draw counts.
The renderer-call time includes uploads, submission, waits and publication;
it is not a measurement of hardware rasterization alone.

The `n64-perf` host log record reports all completed app frames in roughly
five-second windows. `fps` is app-frame throughput over the wall-clock window,
not displayed FPS. The `avg_us` values are per-frame averages:

| Field | Work measured |
| --- | --- |
| `input` | Shell commands, resize and keyboard handling |
| `emulation` | Running the emulated frame, including RSP/RDP work |
| `audio` | Capturing, resampling and submitting audio |
| `composition` | Applying RDP commands to retained outlines |
| `geometry` | Selecting scanout and packing line vertices and indices |
| `upload` | Creating or writing GPU buffers |
| `submit_wait` | Beginning the GPU frame, acquiring a surface, submission and retries/waits |
| `publish` | Publishing the frame, including retries/waits |
| `active` | Total frame work through renderer return, excluding pacing |
| `sleep` | Actual pacing sleep, excluding retries measured above |

The report also gives the maximum active-frame time, average and maximum line
counts, average emulated instruction count, and whether the native colored
stream is in use. Timings depend on the clock resolution; stage values may not
sum exactly to `active`. Logging and loop bookkeeping also contribute to the
wall-clock window. Submission time is not GPU raster time, and asynchronous
display activity is not automatically included.

The Blueprint also measures the CPU it runs on, because emulation speed
follows the core's real clock. At startup one `n64: cpu-probe` line reports the
kernel placement (`kernel_slot`, `kernel_kind` P/E), the CPUID hybrid core type
and advertised MHz (zeros are common under virtualization), the measured clock
and dependent-load latency in picoseconds for 16 KiB, 1 MiB, 8 MiB and 64 MiB
working sets. The following `ROM reached game entry` line gives picoseconds per
emulated instruction for the boot. `add_mhz` is the effective clock from a chain
of dependent one-cycle adds. `imul_mhz` assumes the P-core multiply latency, so
it equals `add_mhz` on a P-core and reads about 60% of it on an E-core. Each
`n64-perf` record repeats the short clock probe and the placement as `imul_mhz`,
`add_mhz`, `cpu_slot` and `cpu_kind`, so power-limit throttling over time shows
up. `realtime_pct` is `fps` as a percentage of the 60 Hz emulated rate and is
also the fraction of real time at which game audio is produced.

## Filled triangles from the Fast3D display list

Enter `tris` in the minishell to draw filled, depth-tested triangles instead of
RDP outlines; `lines` returns to outlines (the default). In `tris` mode the
core observes the Fast3D display list each graphics task hands the RSP
(`Machine::observe_f3d`, off by default; `n64_headless_core::f3d` and
`f3d_geometry`) and performs the RSP's vertex stage itself: segments, calls,
matrix load/multiply/push/pop, viewport, lights, vertex cache, near-plane and
guard-band clipping, back-face culling and the scissor. The resulting
screen-space triangles replace the RDP stream: each graphics task rebuilds the
frame, so nothing accumulates and the upload is about 100 KB instead of the
retained-line stream. Emulation is unchanged (the LLE RSP and RDP still run).
The same colored-vertex package draws them as one depth-tested triangle list
(position, depth, color), so no new shader and no kernel change is involved.

Limits: it assumes the original Fast3D command set (Super Mario 64), not F3DEX
or libdragon ROMs, which show nothing and print a note after three seconds.
Textures, fog, blending, texture rectangles, fill-rectangle effects,
transparency, decal depth and the combiner beyond choosing shade, primitive or
environment color are not modeled; textured surfaces draw as their shade or a
flat gray. The lighting model is a plain ambient plus diffuse sum. Against the
triangles the RDP really receives on Super Mario 64, the covered-pixel overlap
is about 0.64 on average (median 0.69, 90th percentile 0.92), and only about a
quarter of the individual triangles agree within one pixel, so treat it as a
first approximation, not a verified renderer. It has not been run on the
TRUEOS GPU yet.

Four ignored probes need a user-supplied ROM and take seconds with `--release`.
Run them from a directory outside the repository, as for the other host tests:

```sh
N64_ROM=/path/game.z64 cargo test --release -p n64-headless-core --test f3d_probe -- --ignored --nocapture
N64_ROM=/path/game.z64 N64_FRAMES=6000 cargo test --release -p n64 --lib growth_probe -- --ignored --nocapture
N64_ROM=/path/game.z64 cargo test --release -p n64 --lib hle_ -- --ignored --nocapture
```

`f3d_probe` reports how much vertex and matrix data repeats between rendered
frames; `growth_probe` compares retained compositor lines with the triangles
actually drawn. The `hle_` probes compare the triangles above with the RDP's:
`hle_triangles_against_the_rdp` by position, `hle_coverage` by covered pixels,
`hle_overlay` writes `/tmp/hle_overlay.ppm`, and `hle_cost` times the observer.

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

Click the N64 frame to select its keyboard. Player one uses W/A/S/D for the
analog stick, Space for A (jump), Enter for Start, I for B, Z for the Z
trigger, U/O for L/R, and H/J/K/L for C-left/down/up/right. Short key presses
between frames are delivered for one emulated frame. The arrow keys are the
D-pad. Losing selection or the
keyboard releases its controls. Other controller ports are disconnected; no
controller accessory or multiplayer controls are supported.

To change Player 1 controls, edit [keybindings.json](keybindings.json) before
building the Blueprint. Each input takes one key; use `"None"` to leave it
unbound. Duplicate key assignments are allowed. Names are case-insensitive:
`A`–`Z`, `0`–`9`, `F1`–`F12`, `Space`, `Enter`, `Tab`, `Backspace`,
`ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `LeftCtrl`, `RightCtrl`,
`LeftShift`, `RightShift`, `LeftAlt`, `RightAlt`, `LeftGui`, and `RightGui`.
For other physical keyboard keys, use a two-digit USB HID keyboard-page usage
such as `"HID:0x2d"` (minus); usages `0x04`–`0xe7` are accepted except
`0x29` (Escape), which exits the app. These are physical key positions, not
characters translated by a keyboard layout; system shortcuts may intercept
some keys. Missing fields, unknown fields, or unsupported values stop the
build with an error. Rebuild and repack the Blueprint after editing: the map
is embedded at build time, not loaded from a runtime file.

The audio interface captures the game's signed stereo DMA samples, resamples
them to 48 kHz and submits them to the same TRUEOS audio sink as Lico and PTTS.
Sink failures are logged and playback retries; streams are bounded and
playback can have gaps when emulation cannot keep up or when a ten-second
stream segment rolls over. Audio has not yet been verified on TRUEOS hardware.

Cartridge RTC calendar reads abort explicitly and the emulator RNG uses a
fixed seed. The core requires x86-64 SSSE3 and SSE4.1. The earlier batched
colored wireframe was observed on TRUEOS hardware; EEPROM persistence has not
yet been verified there.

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
