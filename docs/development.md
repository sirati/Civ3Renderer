# Development setup

Civ3Renderer development uses Nix for pinned toolchains, MinGW cross-compilers, `spirv-tools`, and system libraries (`vulkan-loader`, `wayland`, `libxkbcommon`, `libGL`, `alsa-lib`).

## Prerequisites

- **Nix** with flakes enabled. If you do not have Nix yet, follow [Setting up Nix](nix-setup.md) first.
- A local **Civilization III: Complete** (with **C3X**) installation for running the game or layout/asset tests.

## Enter the development shell

Clone the repository and enter the Nix devShell:

```sh
git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
cd ~/Civ3Renderer
nix develop
```

`nix develop` puts `rustup`, `pkg-config`, `spirv-tools`, `python3`, `ripgrep`, and (on Linux) `gcc`, `procps`, 32-bit/64-bit MinGW (`i686-w64-mingw32-gcc`, `x86_64-w64-mingw32-gcc`), and runtime graphics/audio libraries on your environment. The Rust toolchain version is pinned in `rust-toolchain.toml` and downloaded automatically by `rustup` on first build.

All sibling repositories (`tilerenderer`, `tilerenderer-gameengine`, `glass-shader-rs`, `pointer-control-rs`, `wine-unixlib-rs`, `inproc-rs`, `WineWoW64onWindows`) are public on GitHub and referenced via HTTPS in `Cargo.toml` and `flake.nix`.

## Common checks and tests

Inside `nix develop`:

```sh
# Run UI and bridge unit tests
cargo test --locked -p civ3-ui --lib
cargo test --locked -p civ3-bridge --lib

# Cross-check the 32-bit Windows bridge DLL (default no-jgl.dll build)
cargo check --locked -p civ3-bridge --lib --target i686-pc-windows-gnu

# Cross-check the legacy jgl.dll opt-in build (laggy; debugging and comparison only)
cargo check --locked -p civ3-bridge --lib --target i686-pc-windows-gnu --features legacy-jgl

# Verify Nix flake outputs
nix flake show
```

See [Legacy jgl.dll mode](legacy-jgl.md) for details on the laggy legacy `jgl.dll` opt-in build.

Set `CIV3_INSTALL="/path/to/Civilization III Complete"` before entering `nix develop` if you want `TEST_FONT` exported automatically for glyph tests.

## Project boundaries and tools

- [Architecture and workspace crates](architecture.md) explains the single-process WoW64 dual-stack layout and sibling repositories.
- [Generic crate boundaries](generic-crates.md) documents the rules keeping `tilerenderer` and `tilerenderer-gameengine` free of Civilization III or glass dependencies.
- `tools/gen-civ3-layout` regenerates `crates/civ3-sys/src/layout.rs` and `crates/civ3-sys/src/c3x_layout.rs` from C3X headers using 32-bit MinGW.
- [Diagnostics, profiling, and testing](diagnostics.md) covers logging flags, frame profiling, audio debugging, and launcher tests.
