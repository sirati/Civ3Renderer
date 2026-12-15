# Architecture

Civ3Renderer is a GPU-driven replacement renderer and native audio driver for Civilization III: Conquests (with C3X). It runs exclusively as a **single-process** deployment: the 32-bit Windows game and the 64-bit native renderer share one process through Wine's dual-stack WoW64 unixlib interface.

The renderer itself knows nothing about Civilization III. Everything game-specific is either data (TOML render descriptions plus the game's art files) or lives in the Civ III integration crates. Generic rendering, engine, glass, pointer, and interop libraries live in separate repositories:

- [tilerenderer](https://github.com/sirati/tilerenderer): GPU tile renderer (`tile-render`, `tile-render-shared`, `tile-render-shaders`), GPU text, and shader build helpers.
- [tilerenderer-gameengine](https://github.com/sirati/tilerenderer-gameengine): generic viewer (`tile-viewer`), scene protocol (`scene`), menus (`menu`), settings (`viewer-settings`), and render descriptions (`render-desc`).
- [glass-shader-rs](https://github.com/sirati/glass-shader-rs): glass lens effect and shaders selected by the Civ III application (`tile-viewer` has no glass dependency).
- [pointer-control-rs](https://github.com/sirati/pointer-control-rs): physical-pixel pointer capture, barriers, and platform backends.
- [wine-unixlib-rs](https://github.com/sirati/wine-unixlib-rs): safe Rust bindings to Wine's `__wine_unix_call` mechanism.
- [inproc-rs](https://github.com/sirati/inproc-rs): guarded Windows memory reads, hooks, and DLL entry helpers.
- [WineWoW64onWindows](https://github.com/sirati/WineWoW64onWindows): Wine's WoW64 layer ported to x64 Windows so 32-bit Civ III runs with our native 64-bit Windows renderer in one process.

See [generic crate boundaries](generic-crates.md) for the checks that keep the generic crates free of game-specific code.

## Workspace crates

| Crate | Purpose |
| --- | --- |
| `civ3-assets` | PCX, FLC, INI, and BIQ readers; game file lookup; `render-desc` image loader |
| `civ3-audio` | Native lock-free audio decoder, mixer, DSP, and output backend |
| `civ3-bridge` | In-game 32-bit DLL (`IFC23.dll`) that reads game state, hosts the `jgl` replacement, and drives the renderer |
| `civ3-shaders` | Application shader composition linking generic tile, marker, and glass shaders (`no_std`, rust-gpu) |
| `civ3-sound-dll` | 32-bit `sound.dll` shim forwarding audio RPC calls to the native audio engine |
| `civ3-spirv` | Compiles `civ3-shaders` to SPIR-V once per build and embeds the module (`CIV3_PRECOMPILED_SPV` supplies a prebuilt module) |
| `civ3-sys` | Civ III binary facts: build detection, addresses, and generated struct layouts |
| `civ3-ui` | Civilization III interface model, viewer plugin configuration, and default settings |
| `civ3-world` | Civilization III map and revealed-world scene translation |
| `civ3r-launcher` | Native macOS launcher (`civ3-play-macos`) and `.app` bundle entry (`civ3-app-macos`) |
| `civ3r-native` | Dual-stack native renderer module (`i386-windows/civ3r_native.dll` builtin plus host 64-bit unixlib) |
| `civ3r-process` | Process group and lifecycle helpers for the launcher |
| `gdi-text` | Safe wrapper for GDI text rasterization and glyph sheet generation |
| `jgl`, `jgl-ffi` | Safe state machine and 32-bit ABI replacement for the game's `jgl.dll` |

All `unsafe` interop is isolated to `inproc`, `wine-unixlib`, and `jgl-ffi`. `civ3-sys`, `civ3-audio`, `civ3-world`, `civ3-ui`, and `civ3r-launcher` forbid unsafe code; `civ3-bridge` denies it except for the exported DLL entry point.

## Single-process dual-stack layout

Every supported platform uses the same single-process architecture. The 32-bit Windows side (`IFC23.dll`, `sound.dll`, and the Wine builtin `i386-windows/civ3r_native.dll`) calls into the 64-bit native host library through `__wine_unix_call`.

| Platform | Runtime layer | 32-bit builtin | 64-bit native library |
| --- | --- | --- | --- |
| Linux (x86_64) | Wine WoW64 (Wayland + Vulkan) | `i386-windows/civ3r_native.dll` | `x86_64-unix/civ3r_native.so` (ELF) |
| macOS (Apple Silicon / Intel) | Native Wine WoW64 (AppKit + Metal; FEX on ARM64) | `i386-windows/civ3r_native.dll` | `aarch64-unix/civ3r_native.so` or `x86_64-unix/civ3r_native.so` (Mach-O) |
| Windows (x86_64) | `WineWoW64onWindows` (native Win32 + DX12/Vulkan) | `i386-windows/civ3r_native.dll` | `x86_64-native/civ3r_native.dll` (x64 PE) |

In default builds, `civ3-bridge` replaces `jgl.dll` directly so `jgl.dll` is never loaded and no legacy CPU canvas rasterization occurs. The game's own hidden window stays invisible (`CIV3R_GAME_WINDOW=hide`) while the native renderer owns the visible window. Plain pass-through launches without `CIV3R_VIEWER` forward directly to `ifc23_orig.dll` and `sound_orig.dll` without installing hooks.

## GPU tile renderer

The renderer draws layered tile worlds with rust-gpu shaders on wgpu:

- **Vertex pulling.** One instanced draw covers visible cells row by row, drawing every layer of a cell before moving to the next cell so tall isometric sprites overlap rows behind them. Passes can sweep right to left where required (such as Civ III units). Layers that store per-cell pixel offsets (moving units) widen the drawn cell window automatically.
- **Free sprites and views.** Effects, labels, and UI elements are drawn as anchored quads clipped to viewports. Multiple views share one world, each with its own camera, zoom, downscale factor, and screen-space overlay.
- **Quantized color model.** Worlds can compose in RGB555. Fog of war and shadow blend tables (`floor(c * k / den)`) run as premultiplied blends whose rounding lands on the exact floor after every sprite; a final pass expands channels to 8 bits.
- **Indexed and color sprites.** 8-bit game art stays indexed (one byte per texel) and resolves through palette rows plus named remap palettes (civilization colors), cutting atlas memory by 4x while sharing frames across civilizations.
- **Dirty updates and frame reuse.** Blank margins and isometric corners are trimmed during atlas compilation. Only changed cells, free sprites, and per-frame markers upload. Unchanged frames reuse the cached world image and redraw only overlay views (`TILE_RENDER_REUSE=0` disables reuse).
- **Incremental atlas growth.** Initial art compiles into an appendable atlas (`render_desc::Growing`). New unit animations, interface art, fonts, and districts stream in on background threads within a 4 MiB per-frame transfer budget, up to a 2 GiB (32-bit) or 4 GiB (64-bit) peak GPU allocation cap (`TILE_RENDER_ATLAS_PEAK_MIB`). Preloading (`CIV3R_PRELOAD=off`, `CIV3R_PRELOAD_MIB`) prioritizes on-screen units, then other present units, then the interface list in `assets/civ3/preload-art.txt`.

## Civilization III facts

- [docs/civ3-map-rendering.md](civ3-map-rendering.md) documents how the game draws terrain, fog, units, cities, labels, and targeting overlays.
- Struct offsets are generated, never typed by hand. `tools/gen-civ3-layout` compiles C3X's `Civ3Conquests.h` and `C3X.h` with 32-bit MinGW to generate `crates/civ3-sys/src/layout.rs` and `crates/civ3-sys/src/c3x_layout.rs`.
- C3X districts (`civ3_bridge::districts`) are read from C3X's runtime state and verified against `tools/district-oracle`.
- LAN and Direct IP multiplayer use DirectPlay 8 (`dpnet.dll`). Every install bundles Microsoft's redistributable x86 DirectPlay files (`nix/directplay.nix`) because Wine's builtin `dpnet` stubs `Host`, `EnumHosts`, and `Connect`.
