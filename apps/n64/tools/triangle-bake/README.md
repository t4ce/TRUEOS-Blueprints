# Triangle shader bake lane

Reproducible, GPU-free bake of the N64 triangle shader's Intel EU code on this
host's stock Mesa Vulkan driver. It replaces the pinned, instrumented Mesa
tree and glslang bootstrap that older bakes used, neither of which is present
here.

```text
triangle.wgsl --naga--> SPIR-V --Mesa anv (RPL-S a780)--> EU code --IGA--> verified
```

```sh
python3 bake.py            # artifacts in apps/n64/target/triangle-bake/artifacts
```

Needs `iga64` (found on `PATH`, `IGA64`, or the OBS snap), a Vulkan loader and
the Intel ICD, `gcc`, Vulkan headers (`/usr/include`, `VULKAN_INCLUDE` or
`--vulkan-include`) and the cargo registry with naga 30 (the helper builds
offline, outside this repository so its `build-std` config does not apply).

What it does and checks:

* Compiles the vertex and fragment entry points of [triangle.wgsl](triangle.wgsl)
  to SPIR-V and creates one graphics pipeline with
  `VK_KHR_pipeline_executable_properties` capture. Nothing is submitted.
* Cuts the driver's EU binaries out of the Vulkan pipeline cache. The SIMD8 and
  SIMD16 fragment kernels are separated by matching instruction counts.
* Decodes every kernel with IGA (`-p=12p1`, as earlier bakes did) and requires
  the opcode sequence and instruction count to equal the driver's own assembly
  and statistics. Trailing padding is recorded as `cache_tail_hex`.
* Compiles twice and requires byte-identical kernels.
* Writes `.bin`, `.asm` and a `manifest.json` with source, SPIR-V and kernel
  hashes, driver statistics, the vertex push map and tool versions.

What it does not do: it does not admit a shader into any kernel, run on a GPU,
or prove that the fixed-function state a TRUEOS draw programs matches. The ISA
comes from an RPL-S device ID; earlier bakes treated `a780` and ADL-S `4680`
as the same ISA target, but the TRUEOS kernel check for ADL-S hardware has not
been repeated for these kernels.

## Facts the kernel contract needs

Taken from the decoded kernels of the current shader, not guesses:

* Vertex stage, SIMD8: `r1` holds the URB handle, `r2`–`r4` the 96-byte push
  range (one uniform block: `mat4` then `vec4` tint), `r5`–`r11` the fetched
  vertex inputs (position x/y/z, then color r/g/b/a), one register per
  component. No scratch, no spills.
* The vertex stage writes a zeroed 16-byte header at VUE slot 0, the clip
  position at slot 1 and the color at slot 2: the same layout the existing
  Voxy headless and UV-texture pipelines use (position slot 1, attribute slot 2).
* Fragment stage: one smooth (non-flat) varying (color) delivered as plane
  equations in `r6`–`r7`, a single full-precision render target write; SIMD8
  and SIMD16 kernels are both produced. The RT format used for the compile was
  `R8G8B8A8_SRGB`.
* The push constants carry one transform for the whole draw. Per-limb Fast3D
  matrices therefore need one draw (or one push range) per matrix.
