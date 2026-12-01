# Hair

Standalone Blueprint for studying procedural back hair and airflow around
AvatarSample_B. The bending-rod preview draws the simulated guides and their
followers as lines using a palette based on EmoModel's back-hair root color.
The cape-like source mesh supplies the resting length and appears with its
original texture in the airflow study. The white, half-opacity sphere shows
the head obstacle.
The translucent blue ellipsoids show five torso and neck obstacles and three
per arm, including the hands. The proxies are fitted to the static T-pose
and the outer clothing.
The outer wire sphere marks a 0.75 m evaluation radius from the head center.
It encloses the longest resting back hair at hip level. The camera fits this
sphere and the complete avatar as it orbits.

## Ubuntu

Build from the Blueprint repository using the local Cargo cache.

```sh
cargo build --offline --release --manifest-path apps/hair/Cargo.toml
target/x86_64-unknown-linux-gnu/release/hair
```

The viewer loads the system SDL2 runtime (`libSDL2-2.0.so.0`). The executable
embeds the mesh and texture atlases. The solver and raster shaders are local
and the demo makes no network requests.

The rod preview opens on a close-up of the hair, with room for the scalp
and tips. Hold `J` or `K` to spin the avatar around the vertical axis.
The spin ramps from 45° to 112.5° per second over 0.3 seconds.
Hold `A` or `D` to orbit the camera. Hold the left mouse button and drag
left or right to roll the avatar or up and down to tilt. Scroll down to pull
back and up to return to the starting close-up. Use the window close button
to exit.

Hair starts with Selective contour at level 3. In the Ubuntu and UI4 viewers,
`H` cycles between Selective contour, Soft silhouette, and no outline.
While Selective contour is active, `O` cycles its brightness from level 2
through 5. Press `I` to cycle Angle fade, Soft stroke, and Combined smoothing.
Angle fade eases the contour in as a face turns edge-on. Soft stroke uses
feathered, rounded ends. Combined applies both. Angle fade is the default.
The window title shows the outline mode, contour level, and smoothing.
Use `--outline none|hull|contour|silhouette` to choose a starting mode or
save it with a headless snapshot. Choose `--outline hull` to preview the
Inverted hull mode.

The hair lines use the same sky lighting as EmoModel's skin with a subtle
material response. Press `4` to step Sheen from 0 to 9. Press `6` to select
Kelvin and step the temperature by 400 K. The Sun orbit sweeps the
highlight band between its highest counterclockwise and lowest clockwise
settings, taking four seconds in each direction. The band follows the fixed
attachment heights and authored strand lengths. Hold `Shift` to step the
number controls backward.

On Ubuntu, use `--shoot-clip PATH` with a local `VRMA_04.vrma` or retargeted
`04.glb` to preview the Shoot gesture's neck and head motion above the
standing body. Press `Space` to replay and `8` to compare stabilized and
original hair interpolation. The gesture plays at its authored speed in
both modes. Animation credits to pixiv Inc.'s VRoid Project.

Add `--curls` for a close-up of the short-hair curls and hairband ribbons.
`9` switches between flex and the original silhouette. The bases follow
the head, and the tips bend with the wind from `1` and `2` or lag during
head motion. The dangling star follows its ribbon. The authored
`shc1`–`shc7` and `hc1`–`hc8` front locks flex independently from their
low tips, with 33% more side-to-side travel and their joins to the static
hair held in place.

Use `--spin-clip PATH` to play the hips turn from a local GLB or
VRMA clip once at its authored timing. The preview applies the rotation to
its fixed test pose. Press `Space` to replay. EmoModel's Spin comes from
`VRMA_05.vrma`. Animation credits to pixiv Inc.'s VRoid Project.
The bending rod is the default. Shorter guides use the existing length-based
resolution of eight links per 0.68 m, with a minimum of four. Above 87.5% of the
longest authored guide's rest length, resolution ramps up to twelve links.
The final link is split in two, giving the longest guides 13 simulated segments.
Rod motion runs at 90% of the original speed.

- Tip weight is fixed at 50%. The lower half retains more momentum when the hair
  brushes against the body.
- Headband fixation eases from 50% upright to 0% upside down, based on the
  headband's direction relative to gravity.
- Guide repulsion runs at 130% of its baseline strength. The solver estimates
  density at four points along each guide on each physics update.
  The spread weight tops out at 90% along each guide, stays at full weight
  through the tip, and falls off logarithmically toward the root. Side-to-side
  spread along the avatar's local X axis reaches full weight 65% down the strand.
- `1` cycles baseline wind strength from 0% to 100% in 10-point steps.
  A gust travels across the guides in world space about every 5.6 seconds,
  peaking at 70% above the baseline before settling back. `2` cycles eight
  horizontal world directions, 45° apart. Hold
  `Shift` to step backward. Wind starts at 0% with its heading toward +X/+Z.
- Spinning or rolling the avatar adds a rearward gust with a slight upward
  lift. It angles the first moving links back from the scalp and reduces the
  sideways lag during the turn. Its strength follows the turn speed even at
  0% ambient wind and fades as the avatar comes to rest.
- Physics runs at a fixed 10 Hz. Hairlines interpolate between solved guide
  poses at the 45 FPS render target with about 100 ms of display delay.
- Angular damping cycles through its five settings every seven seconds. The
  extra damping fades during larger swings, fast head movement, or strong wind.
- After 1.5 seconds of quiet, the solver holds the spread pressure and fades
  follower sway to zero. Avatar motion or wind resumes live spread updates.
- Strands start at 3 pixels wide, taper from halfway down, and finish at
  one pixel.
- The hair uses two-tone grouping. Every other guide and its followers use
  `#5C4E6F`, sampled from the visible midtones of the authored side locks,
  alongside the base `#2A203D`. The preview keeps both tones dark through the
  first guide link, then fades to the assigned tone over 5% of the
  strand. Same-color guides rank as half as far away
  when selecting neighbors by scalp position. Follower blend weights
  increase by 25% up to a cap below the midpoint between guides.
- The tip fade spans the last five links. Opacity falls gradually toward the
  tips, reaching 66% on the second-to-last link and 50% on the last.
- The rod preview simulates 225 guides and draws two follower lines per
  guide. Each follower interpolates between its guide and a nearby guide
  chosen by its scalp position. The followers start at fixed, staggered
  points near the headband and end at different positions along the final
  link, with a small independent sway at the tips.
- The line renderer uses up to three extra points to round each guide's
  launch turn at the scalp. Follower roots and tips use subtle midpoint
  rounding. The local preview also rounds the sharpest shoulder contact on
  each strand with two short pieces when they clear the collision shapes.
- The pale fringe swatch from the original atlas forms a gently curved band
  about 57% down the strands. The band covers 8% of each strand, with full
  color in the middle two-thirds and a fade on each side. Sheen controls the
  peak color.

The length falls off sharply at the outer sides, where guides are up to 20%
shorter for the same root-height layer. The upper root layers get a shorter
cut to stagger the tips.

The guide and follower lines are depth tested against the avatar and
neighboring strands.
The guide solver still runs with the hair layer hidden.

Use `--hide hair --show guides` to inspect the solved paths with the colored
diagnostic overlay.

`--motion 1`, `--motion 2`, and `--motion 3` select the loose rope, elastic
springs, and bending rod at launch.
`--motion flow` opens the original field-tracing study.
Use `--yaw 180 --hide body-obstacles` for a clear view of the guides behind the
avatar. Add `--hide jacket` to inspect the hair with the jacket hidden.

A headless run can write a PNG.

```sh
target/x86_64-unknown-linux-gnu/release/hair --frames 180 --snapshot /tmp/hair.png
```

Use `--roll 180` to start upside down or `--tilt -90` to start flat on her back.
Gravity and the original airflow study use world-down. The rod preview's wind
is horizontal in world space. Roots and obstacle proxies follow the avatar.
Use `--show sphere --show reach --show field` to include those overlays.

The UI4 frame entry shares the same renderer. Check the native target locally
with `CARGO_NET_OFFLINE=true cargo bp hair --check`.

## Solver and assets

The CPU solver adapts the D3Q19 single-relaxation-time model and streamline
sampling from the [t4ce FluidX3D fork][fork] by Dr. Moritz Lehmann. It uses two
buffers for the lattice populations. The lattice and incoming flow stay in
world space as the avatar spins. The head, torso, and arm obstacles move through
the lattice, and the incoming speed changes gently over time. The solver uses
these volumes even when their overlays are hidden. Streamlines sample local
velocities, with the fork's rainbow mapping in [the local raster shader](shaders/raster.rs).
The solver box surrounds the full hair-reach sphere. There are 44 optional
field seeds across an upstream cross-section. Each of the 150 vertices on the
authored `Back Hair AnkorSurf` mesh starts one guide. Blender coordinates
`(x, y, z)` map to Hair `(x, z, -y)`. The guides start straight down under the
headband and follow the world-space flow after clearing the head proxy.
Fluid traces stop at the reach boundary or a solid obstacle. Ubuntu guides stay visible
at lower flow speeds and use higher minimum opacity for low-contrast segments.
The tip-spread test adds a gentle sideways force to fluid cells behind the
avatar, starting halfway down the resting back hair and building toward the
tips. It follows the avatar during a roll. Use `--no-tip-spread` for baseline
snapshots with the force disabled.
The default color uses velocity differences between consecutive samples.
Speed mode uses velocity magnitude. Headless snapshots report the seed and
traced-segment counts. See [FluidX3D-LICENSE.md](FluidX3D-LICENSE.md).

The embedded [AvatarSample_B][avatar] is distributed under the [VRoid sample
terms][terms]. The back-hair texture crop preserves the original texels and
alpha, with UVs remapped to the crop. The short-hair accessories share the
original alpha-cutout texture crop. The outlined stars, including the dangling
star on the hairband, use a metallic finish. The colored crossed pins use rough
plastic. To regenerate the embedded GLB
from the original VRM,
run `python3 tools/prepare_avatar.py /path/to/AvatarSample_B.vrm` from this
directory with Pillow installed.

[fork]: https://github.com/t4ce/FluidX3D/blob/3d46aef9d4e67c1e84f41f7ae10e9573af4bf81b/src/kernel.cpp
[avatar]: https://hub.vroid.com/en/characters/7939147878897061040/models/2292219474373673889
[terms]: https://vroid.pixiv.help/hc/en-us/articles/4402394424089-VRoidPreset-A-Z
