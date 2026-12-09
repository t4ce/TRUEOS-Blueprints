# Ubuntu Intel OpenGL edge experiment

This is a host-only experiment, not the TRUEOS Blueprint renderer and not
paraLLEl-RDP. It uses the homebrew trace and its own stream reader, looping and
synthetic generator. The first 57 recorded frames have no triangle commands.

Each recorded triangle contributes its first eight setup words. A GLSL vertex
shader approximates its two edge segments with four conventional triangles;
one instanced draw submits the whole recorded frame. Gray values distinguish
primitives. This deliberately does **not** implement RDP coverage, scissor,
depth, texture, blending, framebuffer state or VI; it is a silhouette, not
an accurate replay or a representative measurement of full RDP rendering.
Non-triangle records are consumed, not applied. Edges are rounded differently
from real RDP rasterization.

For a continuously generated animated workload, add `--synthetic` after `--`
in the command below. It cycles through these stages until closed:

| Stage | Edge setups per frame | Additional synthetic operations |
| --- | ---: | --- |
| min | 512 | flat colored shapes |
| medium | 8,192 | scissor and checker texture sampling |
| stress | 65,536 | scissor, checker texture and depth test |

Positions are regenerated and rotate over time; nothing is recorded. Each
setup still expands to four hardware triangles. Texture coordinates here are
screen-based and depth is synthetic: neither implements the corresponding
N64 behavior. These stage timings are not directly comparable because both
the number of primitives and the enabled features change.

The shader runs through Mesa's native Intel OpenGL driver, without Vulkan or
Zink. The program rejects non-Intel and Zink renderers and prints the actual
OpenGL vendor, renderer and version. On this hybrid NVIDIA/Intel desktop,
the Intel image is read back and shown through SDL's software framebuffer on
X11/XWayland, because the Wayland compositor could not import Intel buffers.
This bridge is only for the Ubuntu demo; it is not a proposed TRUEOS path.
Mesa emits DRI3 warnings here even though offscreen rendering and the
software window work.

From the Blueprints repository root:

```sh
BP="$PWD"
(cd / && env DRI_PRIME=pci-0000_00_02_0 SDL_VIDEODRIVER=x11 \
  EGL_PLATFORM=x11 SDL_VIDEO_X11_FORCE_EGL=1 SDL_FRAMEBUFFER_ACCELERATION=0 \
  __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  cargo +nightly-2026-07-10 run --release \
  --manifest-path "$BP/apps/n64/host-gl/Cargo.toml" --)
```

Requires a running X11/XWayland session, SDL2 runtime and Mesa Intel OpenGL;
the PCI selection above is specific to this machine. It loops at up to 60 Hz.
Close the window or press Escape to stop.

Useful options after `--`:

* `--frames 120` exits after one capture; `--unpaced` removes the 60 Hz delay.
* `--synthetic` runs the three stages continuously. Each lasts 600 frames
  (about 10 seconds at 60 Hz); `--stage-frames N` changes that duration.
  For one short measured cycle, use
  `--synthetic --stage-frames 60 --frames 180`.
* Synthetic mode prints the first and every 60th frame plus a summary for
  every stage; `--timings` prints every frame instead.
* `--hidden` skips software presentation, for offscreen measurements.
* `--frames 120 --capture /path/frame.ppm` saves the last image.
* `--hidden --self-test` checks edges, scissor, texture sampling and depth. It
  also compares all 12 vertex outputs for up to 64 recorded edges and 64
  synthetic edges against an independent scalar reference, including instance
  colors and depth. It checks the Blueprint's line endpoints against those
  outputs and draws an indexed line fixture on the Intel GPU. The scalar
  reference is only a test oracle, not a CPU rasterizer. Transform feedback
  recompiles the vertex shader for that test: it establishes output semantics,
  not the machine-code or binding ABI for a TRUEOS package.

The CSV reports CPU trace decode or synthetic generation, GPU draw timer query, CPU time
through buffer upload and `glFinish`, readback, software presentation, and
end-to-end wall time excluding the pacing sleep, logging, title updates and
image-file writing. The GPU
query covers only the instanced draw. `glFinish` intentionally serializes
frames for measurement; presentation is submission to the desktop, not proof
of physical scanout. Capture readback is included in its frame's timing.
