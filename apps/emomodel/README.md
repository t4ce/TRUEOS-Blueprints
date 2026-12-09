# emomodel

On-demand Blueprint that displays a humanoid mesh and can prepare Model2Vec
data for Lily's expression selector. Registered in `apps.json`; this is not a
buildin.

## TRUEOS

Build from the Blueprint repository:

```sh
cargo bp apps/emomodel
```

The existing SDK build command also publishes the resulting `dist/emomodel.bp`
to its configured app catalog. Install/launch using the normal Blueprint flow.
The Blueprint uses argv-v1 and TRUEOSFS scope. Commands:

```sh
emomodel
emomodel show
emomodel skin
emomodel skin --eyes nebula
emomodel reel
emomodel greeting
emomodel butterfly
emomodel base-color
emomodel status
emomodel mesh
emomodel setup
emomodel setup 8m
emomodel setup 32m
emomodel setup 4m
```

On TRUEOS, explicit `show` displays the GLB's body, face, and short hair in
their rest pose through the built-in flat-color vGPU pipeline. The app redraws
when UI4 delivers a final window extent. The avatar stays centered at its
original pixel size, with any overflow clipped by the frame.

Bare launch through `§§emomodel` opens the skin study. It loops the motion reel
when the seven retargeted files `motions/01.glb` through `motions/07.glb` are
installed. With only `motions/02.glb` available, Greeting plays once and holds
the landing pose. A clean install opens a still avatar.
Roughness is fixed at 100%. The key azimuth and the baked 2K sky rotate with
the observer camera. Sky diffuse and view-dependent sheen shade the skin
through a 64 × 32 color lookup in the reel atlas. White is the default. Sunrise uses the Long path color
from the [offline sunlight study](studies/sky/emomodel-sunlight-study.html).
Kelvin ranges from 9,000 K (cool) to 2,200 K (warm) and uses an equal-luminance
blackbody color curve.

Sky starts at **8** and Sheen at **6**, with **Live** cycling enabled. Each
rises by one level over four seconds and eases back over four seconds, with
a new sample every half-second. The selected levels stay fixed, and level 9
stays at the maximum. Click **Live** or press `g` to toggle cycling.

The **skin** row selects Light, Default, Dark, or Deep for the shaded skin.
Default is the original color. **Face texture** still shows the authored face
PNG when enabled.

Use **Hair** in the Shell3 controls, or press `h` in that terminal, to toggle
the procedural back hair. The live reel draws 225 simulated guides and two
interpolated followers per guide. The two-tone lines round the launch and ease
the first few bends. The widths hold at 3 px through the first half of each
strand, grow to 8 px in the face and rear hair close-ups, and taper to 1 px
in every view.
The last five links fade through reduced stroke coverage in the native depth pass.
The solver samples at 10 Hz with 130% guide spread, on a TRUEOS worker lane
when one is available. Side-to-side spread reaches full weight 65% down each
strand along the avatar's local X axis. The scalp and launch follow the exact
rendered head pose. The next three links ease into world-space interpolation,
so a quick head turn leaves the free lengths moving with the solved drape.
The avatar keeps its 45 Hz render target between 100 ms physics updates.
Off pauses sampling and skips the hair draw.
The two tones share a dark first link, then fade to their assigned colors. A
lavender band from the original atlas sweeps across the strands. Shoulder
fillets use the skinned body's clearance. After 1.5 seconds of quiet the hair
holds the spread pressure and fades out follower sway. Angular damping
cycles through five levels at seven-second intervals.
The body collision surface follows the animated hips' heading through spins.
The neck and shoulder contact shapes follow the posed upper chest and let
strands fan out across the shoulders.
Rotation speed adds rearward airflow with slight lift. It angles the hair's
launch rearward and reduces sideways lag during the turn.
The eight side curls, four hairband ribbons, and front locks `shc1–shc7` and
`hc1–hc8` flex with that airflow and lag slightly behind the animated head.
The front locks bend independently, with 33% more left–right flex and pinned
joins to static hair. The dangling star moves with its ribbon.
In palette mode, the cap, front locks, and even-numbered curls use the purple
hair-root color. Curl1, Curl3, Curl5, and Curl7 use the lighter procedural-hair
shade. The hairband starts with its dark fabric color. Press top-row `7` in the
avatar window to switch both to their authored textures and back. The textured
hairband shows its painted pattern and clasp. The hair texture includes the
projected crown and the original source texels for the curls and front locks.
The top-right FPS readout counts frames presented by UI4 over roughly one
second and starts a fresh sample when Hair, the hair texture, or active MSAA
changes.
On wider terminals it also shows the MSAA mode used by the presented frames.
The frame budget rows average CPU preparation, buffer upload, and the native
draw call over the same sample window. The CPU row breaks out pose sampling,
skin shading, render-side hair work, and clip lighting.

Turn **Dress** on in the Shell3 controls to show AvatarSample_B's original
pink skirt. A 128 × 128 normal map derived from the original skirt texture
adds fold detail to the bind normals. The skirt follows the avatar's pose and
uses a pink plastic finish with 0.55 roughness in the existing atlas draw.
The same draw includes a polished gold wire heart made from the authored
Blender curve and rigidly mounted to the posed waistband.

Press number-row `4` in the `skin`, `reel`, or `greeting` window for the
light-sword scene. The camera glides to Full Pose, she reaches for the dark hilt
on the floor, and it arcs into her hand. After she closes her grip, a yellow blade
extends from one end. Press `4` again to resume playback and restore the previous
camera view. The prop adds up to 26 triangles to the existing avatar draw.

Press number-row `5` in the avatar window to cycle the experimental Singularity
from Glass to Poké Ball to Off. From regular playback the camera glides to Full
Pose. The glass marble has 2.5 times the Poké Ball's radius. It circles the avatar
at about arm's length
every 4.5 seconds, rising from near her feet to her head. Its clear center
magnifies scene geometry viewed through it, and its rim and glints reflect the
sky lighting. The experiment approximates refraction by shifting projected
vertices in the existing depth-tested draw.

Use `Shift+5` from regular playback for the spinning Poké Ball variant, which
uses the original base colors and the hair crosses' glossy plastic finish. Her
eyes follow either prop in front of her. After 10 seconds, the pull strengthens
and draws her in while the prop keeps orbiting. The Poké Ball turns its button
toward her during capture and release. Three seconds after she disappears, she
returns in her current pose. The pull cycle repeats every 15 seconds and
continues when switching props. Off restores the previous camera view. Another
scene key also exits the experiment.

A second red-and-white sphere orbits half a turn away throughout both
Singularity variants. Two rational Bézier arcs define its meridian, and the
renderer evaluates the surface and its normals analytically before drawing it
after the warp. The standalone study gives a closer view of the control points
and both hemispheres. [Vector sphere study](studies/forms/vector-sphere.html).

Press `Space` in the avatar window to roll a plain white shirt, gloves, and socks.
Both arms share a rolled center and width for the strip of bare skin between
the sleeve and glove cuffs. Near either end of the sleeve range, the gap shifts
inward to keep its width while preserving the shortest sleeve and the
wrist-length glove. A zero-width gap joins the sleeve and glove. The shirt hem
rolls independently and the neckline stays fixed. The socks roll one of eleven
cuff heights from 11.5 to 78 cm above the bind-pose floor. All three use the
posed body normals and the same matte white finish. Each roll applies immediately.

When **Saiyajin** mode is enabled, number-row `2` starts it in the avatar
window. The observer sweeps around the avatar for seven seconds, rising behind
her before settling front-on. At 4.5 seconds, as the camera sweeps around her
side, the opaque display backdrop starts fading to sky blue and her socks
turn navy. She keeps the rolled length or wears a temporary mid-length pair
if she has no socks yet. On exit, rolled socks turn white and keep any
length chosen with `Space` during the scene. The temporary pair disappears.
The blue backdrop stays after the flight until the display color changes
again. After the orbit, an updraft lifts the hair as it turns two shades of
yellow and the headband fixation eases to zero. The avatar rises into a V
stance, curls both fists, then lowers her arms while hovering.
In the idle hover, both arms sway between 5° and 10° farther out, easing
through both turnarounds. Every 2–4 seconds, they pause for 0.5–1 second or
sway at half speed for two seconds. The opening updraft gives four pulses at
3 Hz up to 125 m/s². Subsequent bursts give three pulses at 3 Hz up to
62.5 m/s². Each burst is followed by a random 0.5–1 second calm. The direction
snaps to a new random angle within 15° of vertical every half-second.
As the avatar powers up, a yellow-white aura fades in behind her. The outline
alternates large and small upward zigzags, with one extra tiny point on the
right and every other large point 50% bigger. Groups of three translucent
dry-brush stamps sweep from the inner yellow fade out past the rim, with one
larger stroke in each group. Neighboring groups ease between sizes and
overlap at their soft edges. The center forms a clear oval, and the two
sides fade out separately near her feet.
The aura plays at 30 fps from a single embedded 80-frame 180 × 272 R8 sprite.
After 7.5 seconds in the final hover, a gold cloud curls in and parks beneath
her feet. Over 2.6 seconds she eases into the opening Greeting crouch as the
aura fades. The wind and transformed hair carry through the ride. She turns
as the cloud flies out of view, curves back near center, then jumps back into
her hover. The sequence restores the previous playback after the landing.
Press `2` again at any point to exit early.

In the normal `skin`, `greeting`, or `reel` scene, press top-row `6` in the
avatar window to loop the bundled Plask motion capture in a full-body view.
Press `6` again to resume the previous playback and camera preset. The loop
skips the export's calibration pose and blends the end back to the start.

**Face light** and **Hair shadow** start enabled in Shell3. Use `Tab` in the
avatar window to select the face close-up. **Face light** (`l`) adds a skin sheen
using the posed vertex normals and the existing palette. **Hair shadow** (`b`) builds a
CPU depth map from the posed fringe and face, then shades the face and nearby
skin under the chin at the mesh vertices. **Shadow drift** (`v`) slowly shifts
the shadow direction while Hair shadow is on.

**Window light** (`w`) places a panel with a rectangular cutout beside the
avatar. A warm point light moves behind the panel and adds light where its
rays reach the skin vertices through the opening. Use the wide view to see the
panel and source, then the face close-up to inspect the sweep.

**Face texture** (`x`) independently displays the raw, authored face skin
colors for comparison, using the original skin texels from the bundled
4096 × 4096 PNG. The mouth interior keeps its separate materials. Turn Face
texture off to see the face with regular per-vertex shading and the selected
lighting effects. The scalp beneath the back hair keeps the hair-root color
and receives the same lights as the body, including Hair shadow and Window
light where they reach.

Keep the view, drawable size, and MSAA setting fixed when comparing lighting
combinations or the authored texture. Shell3 starts a new frame-time sample
after each switch. The **Light ms** row shows the shadow-map time under **Map**.

The host preview uses OpenCL and Pillow to compare the bundled avatar's face
normals under a fixed light and a moved light in the rest pose.

```sh
python3 apps/emomodel/tools/lighting-opencl/preview.py /tmp/emomodel-face-light.png
```

The Combined selective contour defaults to level 4 for the normal scene and
firefly lighting, and level 5 for Saiyajin. In Shell3's **Outline** row, choose
**Off** to hide the contour across scenes, or choose a level from 2 through 5
to re-enable it.

The native motion reel starts with single-sample rendering.
In the Shell3 TUI, click **Off** or **4x**, or press `m` to switch between them.
Off uses single-sample rendering.
Use `--msaa 2` or `--msaa 4` to request multisampling at launch.
In the avatar window, press `M` to toggle 2× MSAA or `Shift+M` to toggle 4×.
Both modes support drawables up to the full 2560×1440 panel. Larger drawables
use single-sample rendering until resized back within the limit.

The [offline MToon study](studies/mtoon/emomodel-mtoon-study.html) compares
the isolated shade-map difference, a directional toon ramp on flat skin, and
mapped outlines under one key light.
Open the texture inspector in the study to view and download the source maps.

The [offline firelight study](studies/sky/emomodel-fire-study.html) compares a
low-light reference with a moving light pattern. Strength, speed, mask scale,
contrast, and two colors can be tuned independently.

When the drawing animation is enabled, Firefly is on by default in Shell3.
During the top-row `1` sketch, the
direct key fades toward the rolled butterfly's colors. The lead butterfly
drives the key from its flight position and wingbeat. The previous key returns
when the leader leaves, and the lead from the next completed sketch takes over.
Firefly uses the same moving mask as the study at 136% scale and 10% contrast,
with a soft distance fade toward half strength.

Running a patch in Lico switches EmoModel into graph-driven dance. Lico
publishes a `DanceClueSnapshot` with the active DSP connections and scheduled
cues. EmoModel uses that information to shape its
steps, weight shifts, and upper-body gestures. Lico Stop blends back to where
the previous motion paused.

`reel` loops Greeting, Nod, Squat, Spin, Model Pose, Show Full Body, Shoot, and
Peace Sign with a smooth diffuse key. Two short steps lead back into Greeting.
`greeting` plays the opening once with the same lighting. The crouch aligns
both feet and fingertips with the floor. The contact correction eases out
during takeoff, and a smaller height adjustment settles the landing.
Knee support rounds the deep bend, and a calf inset ramps in over 15 degrees.
Install the retargeted clips privately from the official VRMA Motion Pack
under `motions/`, relative to `/apps/emomodel` or `--root`. Greeting uses
`motions/02.glb` from VRMA_02.
To regenerate all seven clips from a locally obtained motion pack:

```sh
python3 apps/emomodel/tools/retarget_vrma.py /path/to/VRMA_MotionPack.zip /path/to/new-motions
```

The output directory must not already contain any of `01.glb`–`07.glb`.
Keep the clips private in accordance with the motion pack's terms.
Animation credits to pixiv Inc.'s VRoid Project.

Live playback uses the iGPU for skeletal positions on Intel ADL-S `8086:4680`
revision `0x0c` with the updated kernel. The body and stable face and hair vertices
use the live joint palette. Blinks, expressions, and mouth shapes update
their affected vertices in the same frame, with the existing materials and
lighting controls. Other adapters use the CPU skinning backend.

`butterfly` opens a front-on preview of the gesture. Top-row `1`
rolls one of the two `bfly` Key 5 wing shapes and traces it in the current
camera view. The fingertip trail and live outline share the rolled color, with
a white spark at the end of the active stroke. When drawing ends, the
observer pulls back to show 25% more space above the fixed bottom edge. Each
butterfly appears at the drawn size, waits 1.5 seconds, and clears the avatar
before turning. As one takes off, the next appears at the drawing. The leader
takes the largest flight tier and each follower takes the next smaller tier
in Bfly's half-area panel layout. The camera holds the wider view through
the third takeoff. The butterflies recede through the background tiers at
two thirds of the former speed and sometimes orbit with slow, nearly closed
wingbeats.
When the first butterfly appears, EmoModel reads the current opaque display
color and uses Bfly's easing to settle on the nearest palette swatch. White
and gray ease toward green. The transparent avatar surface reveals the solid
display color.

The separate `base-color` study can load `AvatarSample_B_Greeting.glb` under
`/apps/emomodel` or `--root`. It bakes positions and authored skin normals at
45 Hz and interpolates 10 Hz hair samples. The live opening samples its current
pose and reuses one set of draw buffers.
The Picasso draws include body skin, face skin, eyes, mouth, and hair. The
face follows the head joint during playback. Each frame draws lit skin and
flat-color parts from the same retained pose with shared depth and back-face
culling. The skin samples a
generated 64 × 64 lookup that refreshes with the camera and sky levels. Two
1024 × 1024 RGB normal atlases from AvatarSample_B add face and body detail.
Startup decodes them to RGBA8 and samples them at the original skin UVs in
bind space. Playback skins the adjusted vertex normals through the existing
diffuse pass. The live mouth uses the authored parts in the Blender `mouth`
collection. The cavity uses burgundy with matte skin lighting, the teeth use
ivory with a small highlight, and the tongue uses the dominant color sampled
from its UVs in the original face atlas. The native draw skips the 224
triangles marked `eventual remove`.
The headband and clasp sample the packed accessory atlas. The three crossed
pins follow the authored [Bézier paths](assets/hair-cross-curves.bin) in gold
and silver. In the live scene they share the nails' glossy plastic response
to the scene lights. The large pin follows curl `hc4` and the two small pins
follow `shc5`.
The three star clips use the authored [wire curves](assets/hair-star-curves.bin)
with the same metal shading as the skirt heart and a silver base color.
The two front clips follow the short lock beneath them. Star3 follows the
outer ribbon at its attachment.
Each isolated vertex in Blender's `buttons` collection places a silver ear
bead with the same diameter and shading as the star wire. The beads follow
the head and share the star clips' draw.

The animated previews pair AvatarSample_B's eye decorations with one embedded
[Lily iris atlas](assets/lily-eyes-clean.png). The crossed and uncrossed Lily
portraits supplied the baseline eye shape and violet palette. The cleaned atlas
has three square RGBA cells, one for each iris style in the order below.
Gaze slides the iris artwork across the authored `EyeR` and `EyeL` NURBS
surfaces, which follow the head. One iris is mirrored in the renderer. On an
animated launch, TRUEOS picks one style at random for both eyes.
Pass `--eyes` to pick a specific style.

| `--eyes` | Style |
| --- | --- |
| `amethyst` | Electric violet and magenta fibers |
| `nebula` | Indigo and cyan with a prismatic lower arc |
| `doll` | Soft lavender, pink, and glassy reflections |

Three ellipse seeds shape each style's pupil at neutral, halfway, and full
expansion. The pupil pulls the original dark gradient outward and compresses the
surrounding iris while the outer eye stays fixed. It eases between the animation
cues in the motion reel, built-in Nod, Greeting, Butterfly, and Lico Dance.
Both eyes use the same Lily artwork. A soft upper-lid cast shades the white and
the iris together, with opposite tilts on the two eye surfaces. The cast stays
fixed as the iris moves underneath it. Three small white catchlights are
composited over the cast and follow gaze. The renderer mirrors the viewer's
right-eye layout onto the left. Each catchlight grows from 0.8× its
base radius at neutral to 1.375× at full pupil expansion. The live preview
caches the finished eye tiles in its existing material atlas and uses one
texture lookup per eye fragment. Authored eyelid strokes and lower lashes
sit in front of the eyes.

Serve the [eye highlight study](studies/eyes/eye-highlights.html) over local HTTP
to preview catchlight placement, gaze, and pupil expansion.

Open the [pupil warp editor](studies/eyes/pupil-warp.html) to position the ellipse
center, edit the three seeds, and scrub or play the expansion. Download the
shapes, replace `assets/eye-pupil-shapes.js` with that file, then rebuild Emomodel
to use the updated shapes.
The eyebrow strokes follow the authored `EyeLCurve` and `EyeRCurve` paths
and share the short-hair color. `EyeLTriSmallBrow` and `EyeRTriSmallBrow`
add half-width strokes that follow the selected Outline color.
`EyeLPink`, `EyeRPink`, `EyeLBlack`, and `EyeRBlack` define the colored eyelid
strokes. Each Bézier supplies the centerline of a flat, tapered strip, up to
2.1 mm wide for pink and 2.6 mm for black. The strip stays perpendicular to
the centerline as the lid moves during a blink or expression.
Each eye's five lower lash marks use the authored black triangles from
`EyeLTri` and `EyeRTri` and follow the nearby skin during blinks.
The five marks in Blender's `face-stars` collection use the same face
attachment and flat draw. The pink and blue swatches come from the packed
`Hair` image on `Short Hair but not`.
In live scenes the eyes rest at their authored center. After a 3–6 second
pause they glance briefly to one side with a small vertical variation and
ease back to center.
Scenes can supply a head-relative target in Follow mode. Target changes use
an ease-in-out transition, normally 180 ms. A zero duration applies the
target immediately, so animation code can drive a moving target directly.
The lids blink every 5–10 seconds. The blink closes in 51 ms and uses a
shortened version of AvatarSample_B's closed-eye shape, with four outer
upper-lid vertices per eye reaching slightly farther down.
The upper and small brow curves inherit 75% of the blink displacement from
the nearest face skin. Export their offsets with
`tools/build_eye_highlight_curves.py -- --brow-blink-output assets/eye-brow-blink.bin`
using Blender.
Click the live avatar to play a facial reaction. Happy, Angry, Sad, Relaxed,
and Surprised each ease in and out two or three times. The next automatic
reaction starts after a random 5–10 second pause. An expression blends
toward its own gaze target in either gaze mode and takes over at its peak.
Brow and lid curves follow the expression, and a blink blends the lids
toward the closed shape.
The mouth follows live PTTS speech automatically during scene playback,
including Codex read-aloud. The lips, chin, teeth, and mouth interior use
AvatarSample_B's stock closed and A, E, I, O and U shapes. Timing starts from
the text and adjusts to the measured audio duration as PTTS generates it.
The mouth closes at speech pauses and the end of playback.
Press top-row `3` to alternate between five seconds of walking and five
seconds of running in place. The camera switches to Full Pose. Press `3`
again to return to the previous playback and camera view.
To regenerate the mouth offsets, run `python3 tools/build_mouth_motion.py`
with the original baked AvatarSample_B VRM used to derive the embedded mesh.
Run `python3 tools/build_mouth_vowels.py /path/to/official-AvatarSample_B.vrm`
to regenerate the extra speech vowel offsets.
`tools/build_face_expressions.py` transfers the five emotions from the same
baked VRM. `tools/build_expression_curves.py` uses Blender and the original
VRM 1.0 to adapt them to the replacement brows and lid strokes.
To regenerate the mouth part assignments, run this from `apps/emomodel`.

```sh
blender -b --disable-autoexec source/AvatarSample_B.blend \
  --python-exit-code 1 --python tools/build_mouth_parts.py
```

The lit avatar gets its ear color from the skin mesh. The
[ear height map](assets/AvatarSample_B-ear-height.png) adds soft folds to the
front ear normals. Both ears sample the same texture, using reflected UVs on
the opposite side.

Skin, Reel, and Butterfly shade the face through the shared skin-light lookup.
The white tint starts at the inner and outer corners of each eye. It fades
along five upper-lid and ten lower-lid segments with a 3.72 mm falloff into
the skin. The tint follows the eyelids during blinks.
The [eye corner tint study](studies/eyes/eye-rim-tint.html) compares those
settings with the former full-rim tint and lets you adjust the three values.
The native renderer and eye studies follow the hand-shaped Face Skin eye
openings, with 48 edges per eye. Blink and expression offsets cover the
added eyelid vertices.
Step through the [blink study](studies/eyes/eye-blink.html) and toggle the lid
strokes and lash triangles individually. Its Upper brow follow slider scales
the motion sampled from the face skin under the two upper brow curves.
The Matched outer edges option compares a mirrored outer-lid correction with
the current blink at the same time and head angle.

The default skin preview also samples a [32 × 32 belly normal crop](assets/AvatarSample_B-belly-normal.png)
from the authored body atlas. It adds the original navel relief to the nearby
vertex normals with two short folds and fades into the surrounding skin.
Skin and Butterfly sample a [24 × 24 pelvis normal crop](assets/AvatarSample_B-pelvis-normal.png).
The lit preview samples [body tint masks](assets/AvatarSample_B-body-tint.png)
on the original body UVs. An 18 × 32 mask shades the navel, and a mirrored
grayscale reference crop shades the two chest details on exposed skin. The lighting
study uses the full body normal atlas and the same two folds.
The [64 × 64 body marks atlas](assets/AvatarSample_B-body-marks.png)
places the same beauty spot at three sizes and repeats the brown, pink, and
pale marks at two sizes each. The marks follow the body UVs and show on
exposed skin.

`base-color` previews the original 4096 × 4096 RGBA face and body atlases
on the animated avatar. It reads `AvatarSample_B-face-base-color-4096.png` and
`AvatarSample_B-body-base-color-4096.png` from `--root`, which defaults to
`/apps/emomodel`. This optional preview samples the painted skin and mouth per
fragment through the unlit retained shader and uses 128 MiB of texture residency.

The animated previews draw the long back hair procedurally from the Hair Blueprint.
The 225 bending-rod guides start at the authored anchor surface, follow the
animated head, and settle under gravity against the posed body. Crossed strips
carry the atlas-derived purple palette and taper into one- and two-pixel tip
strokes with staggered lengths and an extra high offshoot. The scalp and bangs
use their original geometry with a matching root color. The masked scalp
triangles under the strands use the hair-root base color with scene lighting.
The original hair colors are still in the body atlas.

Skin, Reel, Greeting, and Butterfly render all guides live. Base Color bakes
the motion at 45 Hz and draws a distributed sample of 29 guides to bound retained
mesh memory. Reverse Greeting shares forward body poses, and idle wind frames
share their settled body pose.

In `skin`, `reel`, and `greeting`, the observer starts in a straight-on face
close-up and follows the avatar's head through the current motion. Press `Tab`
in the avatar window to glide through these views in order while playback
continues.

- Full pose frames the avatar, including raised and outstretched hands. Butterfly
  and Lico Dance use their own full-pose framing. Once the camera settles, the
  limiting window axis leaves at least four pixels of clearance around the
  motion bounds.
- Portrait follows the upper body from straight ahead and 15° below.
- Face close-up follows the head.
- Rear hair close-up follows the back hair at the same scale as the face close-up.
  Move the pointer up or down within the avatar window to inspect from roots to tips.

The live avatar starts with the **VRoid** lens. Use **Camera [c]** in the Shell3
terminal to compare lenses while keeping the current view and focus target.
Press `c` to cycle, or click a preset name on a wide terminal. On a narrow
terminal, click the active preset to cycle. The perspective presets adjust
camera distance to keep the focus plane similarly framed, within the close-up
and far-distance limits.

| Preset | Projection |
| --- | --- |
| Default | The existing orthographic camera. |
| Blender | Perspective matched to the 50 mm Blender viewport reference, about 72° horizontal at 16:9. [Blender viewport code](https://github.com/blender/blender/blob/main/source/blender/editors/space_view3d/view3d_utils.cc) |
| VRoid | 30° vertical perspective, as in Pixiv's [three-vrm reference viewer](https://github.com/pixiv/three-vrm/blob/dev/packages/three-vrm/examples/basic.html#L40-L48). |
| Human | Moderate central-view perspective, 60° horizontal at 16:9. |
| Webcam | 78° diagonal perspective, using the [Logitech C920](https://support.logi.com/hc/en-gb/articles/17368441997847-C920-Technical-Specifications) as a reference. |
| Cinematic | 100° horizontal perspective in a centered 2.39:1 frame. |

Soft black contact marks show nearby heels, toes, and fingertips. Each pose
projects contacts onto the ground plane and composites overlaps from one R8
brush into the material atlas. In the lighting study, reverse playback reuses
the baked contact masks. The reel's opening crouch registers one fingertip on
each hand.
After UI4 commits a resize, the full-pose camera can ease along a shallow arc.
The observer zooms in as the frame grows and zooms out as it shrinks. Each
resize starts from the last drawn camera pose, so a large downsize can briefly
crop the avatar as the camera zooms out. Orthographic framing keeps the avatar
proportional. The trace records confirmed camera frames per resize alongside
the existing timing reports.

`shaders/retained-unlit.bundle` combines the stock `churn-forward`,
`helio-retained-transform`, and `picasso-textured` packages from
`TRUEOS-Picasso/shaders/trueos`, in package ID order.

On the host, bare launch defaults to `status`, which reports installed bundles
without network or filesystem writes. Run `setup` to prepare an expression
model. It defaults to `auto`, which reuses a valid bundle or tries 8m, 32m, and
4m in order. An explicit ID tries only that model.

## Blender source

Open [AvatarSample_B.blend](source/AvatarSample_B.blend) to edit the avatar.
The file contains its textures and Geometry Nodes groups. The scripts in
`tools/` export the authored eye details, hair ornaments, skirt heart, and
toenails for the native renderer.

## Embedded humanoid

The Blueprint embeds [AvatarSample_B.glb](assets/AvatarSample_B.glb). `emomodel
mesh` installs it from the executable without network access. `setup` also
installs it before preparing the expression model. Both use `--root` when
provided. The default path is `/apps/emomodel/AvatarSample_B.glb`.

The GLB contains 22,412 triangles in three meshes and six material sections.
The `csurface` shell contributes 230 opaque triangles, including small rim
faces that follow the original outline at the curl joins. The 15 front curls
contribute 693 triangles with authored UVs for their alpha cutouts. The
retained bind positions pin the curls while they flex and keep the hair
compatible with installed motion clips.
Body skin uses the welded `AvatarSample_B-Hair-body-weld-review.blend` as its
base geometry, with the spine, upper-leg, upper-torso, and neck edits from
`source/AvatarSample_B.blend`. New control vertices take their skin weights
from the corresponding surface in the native rig. The GLB preserves separate
render vertices where UVs, normals, or skin weights differ. The renderer
compacts the vertices referenced by each draw. The 54 humanoid node mappings
are in `extras.humanoidBones`. The GLB stores the rig hierarchy, joint weights,
and inverse bind matrices. TRUEOS reads that rig and applies joint poses at
runtime. The authoring `.blend` contains the modeling meshes and curves. The
GLB uses plain materials and carries no textures, morph targets, or animation
clips. Blink and mouth morphs ship as separate vertex-offset assets. The body
and face sections total 13,752 triangles and can be selected
for a body-only preview. The twenty authored `SurfCircle` outlines have a white
base color and receive the live scene lights. The fingernails follow their
fingertip joints, and the toenails follow their foot's ToeBase joint.
The toe outlines are `F1/12` through
`F5/12` with `.001` for the right foot and `.002` for the left.
The Blender script `tools/build_toe_nails.py` exports these outlines into the
embedded GLB.
The live reel selects 6, 12, or 24 fan triangles independently for each nail
based on its projected span. Static and baked previews use 24 triangles per
nail.

The source is [AvatarSample_B by VRoid Project](https://hub.vroid.com/en/characters/7939147878897061040/models/2292219474373673889).
The extracted asset is distributed under the [VRoid sample terms](https://vroid.pixiv.help/hc/en-us/articles/4402394424089-VRoidPreset-A-Z).

## Expression model bundles

| ID | Pinned model | Complete bundle bytes | Role |
| --- | --- | ---: | --- |
| 8m | minishlab/potion-base-8M | 30,920,628 | Original working default |
| 32m | minishlab/potion-base-32M | 130,703,808 | Larger alternative |
| 4m | minishlab/potion-base-4M | 15,802,292 | Smaller fallback |

These are compatible static embedding models; larger does not guarantee a
better Lily choice, and 4m is not claimed to have equal general accuracy.
All three returned the same expected five labels in the small host check below.

## Files and consumer handoff

Data lives under the app's own TRUEOSFS root:

```text
/apps/emomodel/
  active.json
  AvatarSample_B.glb
  setup.lock
  8m/<pinned-revision>/
    config.json
    tokenizer.json
    model.safetensors
    ready
```

The other options have their own revision directories. `active.json` contains
the selected ID, repository, pinned revision, directory, and the three filenames.
Consumers read this manifest and load that directory, without fetching from
Hugging Face or relying on a host cache. Each model requires all three files;
weights alone are insufficient. The existing selector still separately needs
its expression examples (`lily2Vec/emotions.json`).

`models.json` pins upstream revisions, file sizes, and SHA256 digests. Native HTTPS uses the kernel bounded HTTP/TLS fetch service (90 seconds,
a body limit of at least 1 MiB for redirect responses, with exact artifact
size and SHA256 verification afterward), matching Apps. Host HTTPS uses reqwest/Hyper/rustls
with bounded redirects.
Each response is limited to its expected size, then checked before publication.
Verified files can be reused after interruption; the `ready` marker is written
last. Status rechecks the file hashes rather than accepting file existence.
An exclusive setup lock prevents concurrent installers. TRUEOSFS uses its
whole-file write path, without depending on replacement rename semantics.
The old active manifest is only updated after a complete bundle succeeds.

Downloads buffer one artifact at a time: allow memory for the largest weights
file (about 129 MB for 32m), plus network/runtime overhead. This installer is
short lived. It is not the resident inference footprint.

## Local shader preview

From the Blueprint repository, build a standalone WebGL 2 preview from your
installed retargeted motions.

```sh
cargo run --release --manifest-path apps/emomodel/tools/animation-preview/Cargo.toml -- /path/to/motions /tmp/emomodel-animation-preview.html
```

Open the HTML in a browser. The shared mesh and joint palette upload once.
The preview loops the reel, shows both drawing variants, and plays Saiyajin's
orbit, power-up, and hover. The bake compares every pose with the app's CPU
skinning. The generated HTML contains the motion data and stays local.
TRUEOS uses the existing native playback renderer for these modes.

For the seated jump at the start of Greeting, generate the hip inspection
preview from the same motion directory. It only needs `02.glb`.

```sh
cargo run --release --manifest-path apps/emomodel/tools/animation-preview/Cargo.toml -- --opening-hips /path/to/motions /tmp/emomodel-opening-hips.html
```

The preview opens paused at the lowest pelvis position. Drag the preview left
or right to circle the hips, and choose **Front view** to reset the angle.
Scrub or step through the 45 Hz samples and turn on **Mesh edges** to inspect
the waist, hip crease, and upper legs. The marked low frames are the
contiguous samples within 1 mm of the lowest pelvis height.

In the bundled Greeting, **Hip fold** rounds the hip-to-thigh transition based
on each leg's bend. **Center length** shortens the central projection as the
pelvis lowers. **Rear curve** rounds out the underside of the rear pelvis and
upper thighs. **Rear spread** widens this area from the center seam and
highlights it in blue while adjusting. **Frame 86** jumps to the reference pose,
where all correction strengths have zero effect.

The opening hip preview starts with the authored frame-63 Blender sculpt and
**Center length** at 100%, matching the sculpt's Basis. Toggle **Authored
shape** to compare at the same frame and slider settings. The edited vertices
hold their frame-63 shape relative to the pelvis from the start through frame
65. They ease back into the skinned motion as she rises, with the correction
gone at frame 86. The mapped Body Skin offsets are stored in
`assets/AvatarSample_B-opening-hips.bin`. The same correction runs by default
in native Greeting and the reel opening, including the loop back to Greeting.
Both the original and the regenerated Greeting are recognized: their baked
correction rows and samples are identical, despite different motion signatures.
To rebuild and inspect the track without replacing the original, append
`--native-hips /tmp/opening-hips-native.bin` to the command above. If changing
the avatar or motion, compare the rebuilt track and update the supported
signatures before using it.

To preview the local Awesome Dog dance FBXs on the current avatar, run these
commands from the Blueprint repository and open the generated HTML in a WebGL 2
browser. The preview groups the original 60 fps clips and UE 30 fps clips and
supports orbiting, scrubbing, frame stepping, and body mesh edges.

```sh
blender --background --factory-startup --python-exit-code 1 --python apps/emomodel/tools/animation-preview/bake_dance.py -- apps/emomodel/assets/dance /tmp/emomodel-dance-tracks.json
cargo run --release --manifest-path apps/emomodel/tools/animation-preview/Cargo.toml -- --dance /tmp/emomodel-dance-tracks.json /tmp/emomodel-dance.html
```

## Host verification

Build without publishing, and use a host directory instead of `/apps`:

```sh
cargo build --release --manifest-path apps/emomodel/Cargo.toml
target/x86_64-unknown-linux-gnu/release/emomodel --root /tmp/emomodel status
target/x86_64-unknown-linux-gnu/release/emomodel --root /tmp/emomodel setup 8m
cargo test --manifest-path apps/emomodel/Cargo.toml
cargo clippy --manifest-path apps/emomodel/Cargo.toml -- -D warnings
```

Use the printed directory with the original experiment:

```sh
/home/t4ce/Repositories/lily2Vec/target/release/lily2vec \
  --model /tmp/emomodel/8m/bf8b056651a2c21b8d2565580b8569da283cab23 \
  --scores "i love you"
```

Verified locally: all three bundles downloaded and passed integrity checks;
each loaded with `lily2Vec` and returned `wave`, `sad`, `affection`,
`disapprove`, `agree` for `hi`, `i dont feel well`, `i love you`, `NO`,
`yes that will do`. Repeated setup reused valid files without downloads.
A deliberately corrupted tokenizer was reported invalid and repaired by setup.
Unit tests and Clippy passed. The native Blueprint packaged successfully
(2,155,452 bytes) and passed SDK loader/CABI compatibility checks. Native execution was attempted over SSH on 192.168.178.94. The original
reqwest path stalled fetching weights; it was stopped and replaced by the
kernel fetch service. After switching native network requests to the kernel fetch service, using
`?download=true` for Hugging Face downloads, and publishing files with
`trueos::async_fs::write_file`, setup completed on that machine: 8m ready
in 7.806 seconds. Weights and tokenizer were downloaded and hash-verified;
the native completion marker and active manifest were published.

Single host runs, cached files, five short inputs (not a quality benchmark):

| Model | Model + example load | Warm embedding + selection per input |
| --- | ---: | ---: |
| 8m | 43.8 ms | 0.005–0.007 ms |
| 32m | 127.2 ms | 0.009–0.011 ms |
| 4m | 24.3 ms | 0.004–0.007 ms |

## Inference placement

The existing selector performs CPU vector lookup/pooling and a tiny similarity
scan. The SDK can package this setup utility in its own VMX/Hull; no persistent
VMX is needed for data preparation. Bringing inference to TRUEOS is a separate
integration: the host Model2Vec/tokenizer dependencies have not been ported by
this change.

Codex can eventually load the selected data in its own Hull, keeping one warm
model per process, or a separate on-demand inference Blueprint can share one
warm model among clients. SQLite remains a database service.

The current `probes/xerj_service` launches the engine with no Potion model or
emotion-selector configuration. XERJ supports lexical/neural embedding modes,
but we found no Model2Vec/Potion implementation in the engine crates searched.
No XERJ inference latency, memory sharing, or semantic benefit was measured
here, so this change does not move expression inference into xerj. A measured
comparison and a compatible embedding/selection interface would precede that
decision. No engine or SQLite code was changed.
