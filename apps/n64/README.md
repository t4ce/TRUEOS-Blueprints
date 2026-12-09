# N64 headless boot

This on-demand Blueprint embeds the homebrew cartridge used for the earlier
trace and initializes an adapted Gopher64 CPU, memory, PIF boot and RSP core.
It validates the ROM's SHA-256, executes the boot code with a 50-million CPU
instruction limit, then runs the game for up to another 100 million CPU
instructions, stopping at its first nonempty RDP submission. It logs the entry
and submission, and leaves the machine paused with those commands pending.
It does not open a window or render the game yet.

There are no controls, audio output, live RDP rendering or persistent saves.
RDP command submission before entry stops boot with an error; attempted save
writes and cartridge RTC calendar reads abort explicitly. The core requires
x86-64 SSSE3 and SSE4.1. Cartridge entry was verified on TRUEOS hardware;
execution through the first RDP submission has so far only been tested on the
host.

The previously demonstrated native line renderer remains in
[renderer.rs](src/renderer.rs) for later integration; the Blueprint no longer
plays the recorded trace. The separate Ubuntu-only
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
