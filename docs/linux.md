# Linux with an NVIDIA card (Wine + vkd3d-proton)

This fork's target is Windows on an RX 7900 XTX. On Linux it does not run
natively: the loader hands the title's Windows calls to the host's own
Windows, and the renderer is D3D12 all the way down. The way that works is
the Windows binary, cross-compiled from Linux, run under Wine with
vkd3d-proton turning D3D12 into Vulkan.

Tested so far (2026-11-27, Arch, RTX 3060 Ti 8 GB, driver 620.70, Wine 11.22,
Proton Experimental's vkd3d-proton): the build, `config`, and D3D12 device
creation on the card. **The title itself has not been run yet.**

## What you need

- Microsoft's `d3dcompiler_47.dll` (64-bit): the runtime compiles its own
  helper passes with it, and Wine's builtin fails on them. `setup` takes one
  from a game or tool already on the PC (or `VICTORY_D3DCOMPILER=<path>`),
  else runs `winetricks d3dcompiler_47`.
- Wine (`sudo pacman -S wine`) and Proton Experimental (or Hotfix / GE-Proton)
  installed through Steam: only its vkd3d-proton and DXVK DLLs are used.
- The pinned Rust toolchain (`rustup` installs it from `rust-toolchain.toml`)
  and `cargo install --locked cargo-xwin`. On its first build cargo-xwin
  downloads Microsoft's CRT and Windows SDK libraries, under Microsoft's license.
- A CPU with AVX2, an NVIDIA card with mesh shaders (RTX 20 series or later),
  a recent driver.
- Your own dump of the title, outside this folder.

## Steps

```bash
scripts/play-linux.sh setup      # Wine prefix in ~/.local/share/victory-wine, vkd3d-proton + DXVK's dxgi copied in
scripts/play-linux.sh build      # target/x86_64-pc-windows-msvc/diag/victory.exe
scripts/play-linux.sh check      # should print the card with vendor=0x10de and "host D3D12 device ready"
```

Point it at your dump, either with an environment variable (Linux path; the
script turns it into a Windows one):

```bash
export VICTORY_GAME_DIR=/path/to/your/dump
```

or in `victory.toml` (copied from `victory.example.toml`), with a Wine path:
`game_dir = 'Z:\path\to\your\dump'`. `scripts/play-linux.sh victory config`
shows what was picked up.

Before the first run (both can be stopped and go on later):

```bash
scripts/play-linux.sh victory shaders /path/to/your/dump     # every shader translated, minutes
scripts/play-linux.sh run /path/to/your/dump/<executable> --series-s
```

`run` takes the same choices as `play.ps1`: `--safe`, `--ray-tracing`,
`--fsr4k quality|balanced|performance`, `--release`, `--set K=V` for any
other `VICTORY_...` switch, and `-- <args>` for the title. Run `--safe` first
if something is wrong. After a first run, `scripts/play-linux.sh victory warm --used`
makes the pipelines ahead of time.

## Seeing it work without the game

```bash
scripts/play-linux.sh visual     # PNGs in ~/victory-visual
```

`crates/victory-shader/src/emit/visual_tests.rs` writes a pixel program in
RDNA2 code, as a title's would be (interpolated attributes, a normalize,
Lambert and Blinn-Phong light, a `v_sin_f32` pattern, `exp mrt0`),
translates it with the real translator, and draws a lit torus with it on
the card through vkd3d-proton. A second test draws flat triangles with known
attributes and compares every channel with the same math on the CPU (on the
RTX 3060 Ti they agree to about 1e-6). DXVK has no WARP, so the "WARP" frames
are the same card again.

## What the script changes compared with Windows

- **The card is reported as NVIDIA.** DXVK's `dxgi.dll` tells programs an
  NVIDIA card is an AMD one by default. This project takes AMD-only paths when
  it sees AMD's vendor id (the wide indirect budget in
  `crates/victory-gpu/src/indirect.rs`, the RDNA check in
  `crates/victory-shader/src/emit/host.rs`), so the script sets
  `DXVK_CONFIG="dxgi.hideNvidiaGpu = False"`.
- vkd3d-proton's pipeline cache is kept in the prefix
  (`VKD3D_SHADER_CACHE_PATH`), and NVIDIA's disk cache is made large enough
  for the title's pipelines.
- Linux paths given to `run` and `victory` are turned into `Z:\...` paths.

## What the test suite says under Wine (2026-11-27)

The unit tests, cross-compiled and run under Wine 11.22 + vkd3d-proton on the
RTX 3060 Ti: loader 56/56 and the stand-in title end to end, shader
translator 302/303 (shaders run on the card), HLE 160/162, GPU 392/396 with
Microsoft's d3dcompiler_47 and the placeholder fix (381/396 with Wine's
compiler and without the fix). What fails:

- **Placeholder detection** (`watch::placeholder`): Wine does not answer
  `NtQueryVirtualMemory(MemoryRegionInformationEx)` with the placeholder
  flag. Fixed here: the GPU side asks the host once whether it flags
  placeholders, and where it does not, the reservations `XMemVirtualAlloc`
  made as placeholders stand in (`title_memory_placeholder`), so "known
  holes" works under Wine too. Without it the write guards ask the OS about
  every hole under their lock (111 ms a frame of all threads' time on
  Windows, watch.rs). Windows is unchanged.
- Timing-sensitive write-guard tests (`no_write_is_lost_with_port_7`, and
  now and then another) fail some runs under Wine, with or without the fix.
- vkd3d-proton is more lenient than Microsoft's runtime: it accepts DXIL with
  a zero hash and unknown root signature flags, and refuses to make a
  pipeline library at all (the runtime then logs "pipelines are not kept"
  and relies on vkd3d-proton's and NVIDIA's own disk caches).
- Wine's `ws2_32` has no `WSAConnectByList`: a title that calls it stops
  with "the host lacks ws2_32.dll!WSAConnectByList".
- Hard-link limits differ from NTFS (a save-game edge case past 1023 links).

## Known risks

- **Descriptor heap size.** The title asks for view heaps of 4,194,304 and
  2,097,152 slots; vkd3d-proton allows 1,000,000. The runtime clamps, and a
  view past that reads the null slot: expect missing or black textures if the
  title uses them.
- **Speed on NVIDIA.** An RTX 3090 on Windows measured 530-545 ms a frame in
  Series S runs (README, "Reports from other GPUs"); the AMD tuning does not
  carry over, and the translation layers add their own cost.
- **Memory.** About 30 GB of private memory and 10 GB of VRAM were measured
  on the 7900 XTX. With 32 GB of RAM, keep swap or zram enabled; with 8 GB of
  VRAM use `--series-s` (and possibly `--set VICTORY_OUTPUT=1280x720`).
- **Resizable BAR.** With it off (BAR1 of 256 MiB in `nvidia-smi -q`) the card
  offers no GPU upload heap and the runtime takes its slower path; turn on
  Above 4G Decoding and Re-Size BAR in the firmware.
- **Write guards under Wine.** The runtime tracks the title's writes with
  page faults; Wine's exception path is slower than Windows'.
- **DRED** (`VICTORY_D3D12_DRED=light`, set for the diag build) is not
  implemented by vkd3d-proton; device-removed reports will be thin. Use
  `VKD3D_DEBUG=warn` (or `VKD3D_CONFIG=breadcrumbs`) and `WINEDEBUG=` to see more.
