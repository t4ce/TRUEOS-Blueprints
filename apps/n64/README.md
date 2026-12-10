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

## Where the time goes (`n64-perf`)

On the rig `lines` and `tris` hold 60 fps and `tex` costs more. The record's
fields name the stages in microseconds per refresh: `emulation` (includes the
RSP vertex stage and texture decode), `geometry` (frame hand-off plus the
packer), `upload` (buffer writes), `submit_wait` (waiting for the GPU) and
`publish`. For `tex`, `tex_tris`, `tex_packs`, `tex_draws` and `pack_us` add the
triangles emitted, packs and draws per window and the average pack time, and
`detail_pct` is the geometry detail the packer is allowed. Measured so far:
about 12 ms `geometry` at 42 fps in the castle grounds, and 61 ms `submit_wait`
(10.8 fps) in the first course. The app now packs and draws only when the game
built a new frame (SM64 builds one about every other refresh) and refreshes an
unchanged frame every sixth loop; `detail_pct` falls when a draw waits over
14 ms and recovers below 6 ms, thinning cutout runs and perspective cuts.

## Filled triangles from the Fast3D display list

Enter `tris` in the minishell to draw filled, depth-tested triangles instead of
RDP outlines; `lines` returns to outlines. The app starts in `tex` (below) and
falls back to outlines when the textured package is unavailable. In `tris` mode the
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
Textures, fog, blending, texture rectangles, fill-rectangle effects, decal
depth and the combiner beyond choosing shade, primitive or environment color are
not modeled; textured surfaces draw as their shade or a flat gray. Triangles
whose alpha would come from a texture (cutouts such as clouds and leaves) or
that use a translucent depth mode are left out, because without the texture they
would draw as opaque plates. Triangles drawn without the RDP depth compare
(backdrops and overlays) keep their painter order through a remapped depth: a
single depth test covers the whole draw, so backdrops sit at the far plane in
draw order and overlays at the near plane in draw order. Without that, a
backdrop drawn first at a near depth hides everything after it. The lighting
model is a plain ambient plus diffuse sum. Against the
triangles the RDP really receives on Super Mario 64, the covered-pixel overlap
is 0.80 on average (median 0.84, 90th percentile 0.94) and about 75% of the
triangles agree with an RDP triangle within one pixel, so treat it as a close
approximation, not a verified renderer. The first rig attempts lost the device
(see below) and then ended the app on non-finite vertices (fixed: a vertex load
used the wrong cache slot, and triangles are now also filtered for non-finite
positions, because the kernel rejects such a draw with `unsupported -95` and the
app then exits). Later aborts after several minutes of play with no panic
message were an unbounded RSP DMA trace left in the emulator, which copied about
100 MB per 1,000 frames; it is now off unless `Machine::trace_rsp_dma` turns it
on.

### Command coverage

Measured on 4,347 graphics tasks and 15.07 million display-list commands of Super
Mario 64 (`hle_opcode_histogram`; `Config::count_opcodes`). By command count, 80%
are fully followed, 12% partly, 7.5% are syncs that need nothing, and 0.4% are
ignored. The share says nothing about visual weight: a few rare ignored commands
paint pixels.

| Command | Share | Status | What is and is not respected |
| --- | ---: | --- | --- |
| `G_TRI1` 0xbf | 46.6% | handled | Index decode, near-plane and guard-band clip, back-face culling, scissor. F3D has no `G_TRI2`; `G_QUAD` 0xb5 only counted (SM64 never uses it) |
| `G_VTX` 0x04 | 7.4% | handled | Matrix, lighting (ambient plus diffuse), cache slots. Ignored: texgen, fog, the flag word |
| `G_DL` 0x06, `G_ENDDL` 0xb8 | 11.3% | handled | Call and branch through the segment table, depth-limited |
| `G_MTX` 0x01, `G_POPMTX` 0xbd | 2.8% | handled | Load, multiply, push, projection, pop |
| `G_SETTIMG` 0xfd, `G_SETTILE` 0xf5, `G_SETTILESIZE` 0xf2, `G_LOADBLOCK` 0xf3 | 11.2% | handled | Source in RDRAM, tile size, format and size, clamp/mirror/wrap. TMEM is not modeled: the decode reads the loaded RDRAM bytes |
| `G_LOADTILE` 0xf4, `G_LOADTLUT` 0xf0 | 0% | handled, unexercised | SM64 never issues them, so the palette path is only unit-tested |
| `G_SETPRIMCOLOR` 0xfa, `G_SETENVCOLOR` 0xfb, `G_SETSCISSOR` 0xed | 0.4% | handled | Used as combiner inputs and as the clip rectangle |
| `G_TEXRECT` 0xe4, `G_TEXRECTFLIP` 0xe5 | 0.2% | handled | Two triangles; copy-mode steps and the extra pixel. Needs `Config::textures` |
| `G_MOVEMEM` 0x03 | 3.3% | partial | Viewport and light slots yes; look-at and other targets ignored |
| `G_SETCOMBINE` 0xfc | 2.2% | partial | Only which source colors the triangle (shade, primitive, environment, texture). No combiner arithmetic, no alpha combine, no second cycle |
| `G_TEXTURE` 0xbb | 2.1% | partial | Scales, tile, enable. Mipmap level and detail ignored |
| `G_SETGEOMETRYMODE` 0xb7, `G_CLEARGEOMETRYMODE` 0xb6 | 2.6% | partial | Cull front/back, lighting, smooth vs flat shading respected. Texgen, fog and the z-buffer bit are not |
| `G_SETOTHERMODE_L` 0xb9 | 0.7% | partial | Depth compare, alpha compare, coverage-times-alpha and the translucent depth mode. The blender is ignored, so there is no blending |
| `G_SETOTHERMODE_H` 0xba | 0.6% | partial | Cycle type and texture-LUT type only. Filtering, perspective correction and dither are ignored |
| `G_MOVEWORD` 0xbc | 0.5% | partial | Segment base and light count; fog, clip ratio and other words ignored |
| `G_FILLRECT` 0xf6, `G_SETFILLCOLOR` 0xf7 | 0.2% | **ignored** | Screen clears, letterboxes and flat backdrops. The background stays black instead of the clear color |
| `G_SETBLENDCOLOR` 0xf9 | 0.0% | **ignored** | Blender input; there is no blender |
| `G_SETCIMG` 0xff, `G_SETZIMG` 0xfe | 0.1% | **ignored** | Framebuffer and depth targets. A game that renders to a texture or copies its framebuffer shows nothing of that |
| `G_RDPHALF_1` 0xb4 | 0.2% | **ignored** | Second word of the branch commands |
| `G_RDPPIPESYNC`, `G_RDPLOADSYNC`, `G_RDPTILESYNC`, `G_RDPFULLSYNC` 0xe7, 0xe6, 0xe8, 0xe9 | 7.5% | not needed | Ordering barriers on hardware |

The biggest visible gaps are therefore not in this table's heavy rows: fill
rectangles (clear colors), blending, the combiner's arithmetic and framebuffer
targets (the paused 3D scene is a framebuffer the game does not redraw). Texgen
and fog never occur in the scenes measured; other games will differ.

### Textures (host-verified, not on the GPU yet)

`f3d_texture` follows the commands that decide what a tile holds
(`G_SETTIMG`, `G_SETTILE`, `G_SETTILESIZE`, the loads, `G_LOADTLUT`, the
texture-LUT mode and `G_TEXTURE`) and decodes the bound tile to RGBA8 straight
from the RDRAM the load read, without modeling TMEM. It handles RGBA16/32, CI4/8
through the loaded palette, IA4/8/16 and I4/8. Textured triangles carry unwrapped
texture coordinates; `Frame::textures` holds each distinct texture once per
frame with a content hash, and `Frame::mesh_texture` names the texture of each
triangle, so an uploader can keep textures resident and only write new ones.
Decoding is off unless `Config::textures` is set (about 0.3 ms a frame on the
host) because nothing on the GPU consumes it yet. Host renders of Super Mario 64
with the decoded textures (`N64_DUMP=1200,3000 ... hle_render`, which writes
`/tmp/hle_frame_N.ppm`; set `N64_UNTEXTURED` to compare) show Peach's letter, the
castle bricks and roof, sky, water and the courtyard correctly.

Texture rectangles (`G_TEXRECT`, `G_TEXRECTFLIP`) become two textured triangles
with the start coordinates and per-pixel steps of the two words that follow the
command (copy mode includes the last pixel and steps four pixels per texel step).
Glyphs, the HUD icons and the PAUSE text are drawn this way, and the drop
shadows of Mario and the trees are textured two-triangle quads whose alpha comes
from the texture, so a bound texture also lifts the exclusion of
translucent-mode and texture-alpha triangles. The host render discards texels
below half alpha; blending is not modeled. While the game is paused it does not
redraw the 3D scene, so only the PAUSE text appears on a blank background: the
real console keeps showing the last framebuffer.

What the kernel's textured Voxy shader (package 1, nearest-clamp RGBA8, up to
4096x4096, one buffer with only the MAP_WRITE usage, kernel validation limited to
ADL-S 8086:4680 rev 0C) leaves open for the GPU step: it samples the texture and
does not modulate by vertex color, so N64 lighting on textured surfaces is lost;
there is no repeat or mirror addressing, so tiled textures must be expanded or
split on the CPU; and texels with alpha 0 cannot be discarded, so cutouts need
the alpha-aware approach. A resident atlas keyed by content hash fits its
"updates retired in place" contract: one atlas buffer created once, new textures
written into free tiles, UVs remapped per triangle.

#### `tex`: first GPU texture step (untested on the GPU)

`tex` is the default renderer; `tris` and `lines` leave it and `tex` returns. It draws through that
textured package with one 1024x1024 atlas (`atlas.rs`, 4 MB). It follows the
contract of the `trueos-wgpu` reference consumer: one atlas buffer with only the
MAP_WRITE usage, one complete write before the first draw, then writes of only the changed row ranges (kept as separate ranges, so a new flat color at the bottom and a new texture at the top never merge into one write across the atlas),
nearest-clamp sampling, one depth-tested draw. Textures are placed once by
content hash on shelves; an overflow empties the atlas and places the frame again.
Wrap and mirror are expanded by cutting each triangle along the integer
texture-coordinate grid (at most 16 cells per axis, else clamp). A triangle
without a texture samples a flat-color texel from a static 5-bit-per-channel
table in the bottom 32 rows, using the average of its vertex colors.

Consequences of the package, all visible in the host render
(`hle_atlas_render`, which rasterizes the packed stream with nearest-clamp
sampling): the package takes no vertex color, so shading is one color per
triangle (Mario and other smooth-shaded geometry is flat shaded), and it cannot
draw alpha. Nine things stand in for what it lacks:

- Rectangle fills (`G_FILLRECT` in fill cycle) onto the color image are drawn as
  flat rectangles in `tex` mode (`Config::fills`): screen clears and flat
  backgrounds that were ignored before. Fills of the depth image (the same
  command, aimed at the Z buffer's address) are never drawn. The sampled SM64
  frames only clear to black, so this changes nothing there; it is the step
  for scenes whose background is a fill.

- A combiner that blends texel and shade by the texel's own alpha
  (`(TEXEL0 - SHADE) * TEXEL0 alpha + SHADE`, how the Mario cap's emblem sits on
  its red panel) leaves the shade where the texture is clear. The cutout path
  fills the triangle with the shade and draws the opaque texel runs over it,
  `RUN_DEPTH_BIAS` nearer (`Combiner::uses_texel_alpha`, `eval_with_alpha`).

- Triangles without a texture also go through the combiner (a dialog box is
  `shade * environment color`, not the raw vertex shade). When the render mode
  blends by alpha (force blend, memory color, one minus alpha) the flat surface
  is drawn as one-pixel horizontal stripes in a 4-row pattern whose coverage
  matches the combined alpha, since the package cannot blend: dialog boxes and
  the pause screen's dimmed world (`emit_stripes`, `blend_alpha` in `atlas.rs`).
- Decal-mode triangles (z-mode 3: the carpet in front of the castle, parts of
  Mario's face) lie exactly on the surface below them, so they are drawn
  `DECAL_DEPTH_BIAS` nearer to avoid flicker between the two.

- The package interpolates texture coordinates linearly across the screen (its
  vertex shader gives `w=1`), so a receding triangle makes the texture swim as
  the view moves. The geometry stage keeps 1/w per vertex, and sampled
  triangles whose 1/w varies by more than 12% are cut into a grid of at most 8x8
  cells whose corners carry perspective-correct coordinates
  (`split_for_perspective` in `atlas.rs`). This adds triangles (about 4K in the
  SM64 castle grounds); the split shrinks as the frame nears the cap.

- Shade-modulated textures (the title logo's colored letters, lit ground) are
  uploaded as tinted copies: the combiner's tint for the triangle, quantized to
  4 bits per channel, multiplies the texels once into the atlas
  (`Atlas::tinted`). Each texture gets up to 16 variants and none are made once
  the atlas is three-quarters full; after that the nearest existing tint is used.

- The RDP combiner (`f3d_combiner.rs`, `(A-B)*C+D` over two cycles) is evaluated
  per triangle, except in the RDP's copy cycle, which bypasses the combiner and
  outputs the raw texel: texture rectangles in copy mode (the HUD icons and
  digits) use a plain decal, so they keep their own colors. Plain textures and modulate-by-shade combiners sample the atlas;
  forms the package cannot express (for example the shine pass on Mario's face,
  `shade + texel`) get a flat color from the texture average instead of a wrong
  sample. A triangle with no texture in its combiner is flat colored.
- Textures with non-opaque texels (tree foliage, glyphs, shadows) are drawn as
  flat-colored runs of opaque texels, averaged in blocks that adapt to the
  on-screen texel density (`MIN_BLOCK_PIXELS`, `MAX_BLOCK_TEXELS` in `atlas.rs`).
  This costs geometry, up to the 32,768-triangle cap; the host SM64 samples stay
  around 11-14K and are not truncated.
- Anything still over budget is dropped and counted: `tex_cutouts` (drawn as
  runs) and `PackStats::cutouts_dropped`/`truncated` in the host probes, plus
  `tex_flat`, `tex_textured` and `mode=tex` in the `n64-perf` records.

If the kernel refuses the draw the app ends with its
error in the host log, as for any other render error. The kernel's textured
package is validated only on ADL-S 8086:4680 rev 0C, which is the rig.

Kernels before the fixed-size triangle stream created it exactly as large as its
first draw and reallocated it whenever a later draw needed more. Every such reallocation seen so far faults the GPU
(`physical-context-fault=memory-cat`, then `device-lost -32`, then
`eject rejected reason=vgpu-storage-quarantined` until reset). The kernel now sizes
the triangle stream from the whole buffer budget like the line stream. For older
kernels the app also stays clear of it: the first `tris` draw is an
all-degenerate frame of 98,304 vertices that creates the stream at full size,
and later frames are truncated to 32,768 triangles so none can grow it.

Telltale in the rig log (strip ANSI, search `voxy-wgpu: phase=stream-resident`):
a healthy device logs one allocation per topology (`capacity=1048578` for
lines, `capacity=98304` for triangles). A failing one logs a small
`capacity=N`, then `capacity=N+3` (the next multiple of three) with a new
`vb_gpu` address, followed within a few lines by `phase=failed`,
`resident-scene-geometry-incomplete` and the `memory-cat` fault. The same
signature occurred in lines mode before the line stream was made fixed-size
(`capacity=1536`, then `1539`).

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

At startup the app lists the `.z64` files under the app directory and boots the
first one, as `list` and `1` would; the embedded homebrew is the fallback when
none is found or the first cannot be loaded. In the attached VMX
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
