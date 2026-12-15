# macOS runtime notes

Civ3Renderer runs on macOS (Apple Silicon ARM64 and Intel x86_64) as a single-process deployment. Wine loads the 32-bit Windows game, `IFC23.dll`, `sound.dll`, and the builtin `i386-windows/civ3r_native.dll`, which calls the native macOS Mach-O unixlib (`aarch64-unix/civ3r_native.so` or `x86_64-unix/civ3r_native.so`). The renderer attaches to Wine's `NSApplication` on the main thread and renders through Metal.

On Apple Silicon, native ARM64 Wine runs with FEX translating the 32-bit x86 game instructions without Rosetta.

## Building and running

Compile the macOS bundle with Nix:

```sh
nix run .#build-macos
```

Start Civilization III (with C3X already installed):

```sh
nix run .#play -- "/path/to/Civilization III Complete"
```

If Wine is not on `PATH` or in `/Applications/Wine Stable.app`, pass `--wine /path/to/wine` or set `CIV3R_WINE`.

## Private game directory and isolation

`civ3-play-macos` never modifies your original Civilization III installation. It links game assets into a private directory under `CIV3R_HOME` (default `~/Library/Application Support/civ3r/game`) and keeps `IFC23.dll`, `sound.dll`, `civ3r_native.dll`, `conquests.ini`, saves, histories, logs, and the Wine prefix there. It initializes the 32-bit Wine install registry entries automatically so a fresh prefix works out of the box.

Only one launcher runs per `CIV3R_HOME` (guarded by `flock` on `launch.lock`). Pass `--remove-lock` to clear a stale lock and stop an orphaned game process.

Closing the viewer window ends the game process cleanly (`TerminateProcess` avoids a `sound.dll` detach deadlock during `ExitProcess`). If the game does not exit within 5 seconds, the launcher stops its process group.

## Apple Silicon FEX tuning

`civ3-play-macos` sets two environment defaults on Apple Silicon unless you override them:

- `FEX_X87REDUCEDPRECISION=1`: uses 53-bit x87 precision (matching Windows) instead of FEX's slow 80-bit software emulation, preventing MP3 audio stalls.
- `HADRON_HARDWARE_TSO=1`: enables Apple Silicon hardware x86 memory ordering instead of FEX's software TSO emulation.

The first launch after compiling a new `IFC23.dll` may take a few minutes while FEX populates its disk cache (`FEX_DISKCACHE=1`). Later launches start in seconds.

## Multiplayer needs native DirectPlay

Civ III's LAN and Direct IP games use DirectPlay 8 (`dpnet.dll`). Wine's builtin `dpnet` stubs `Host`, `EnumHosts`, and `Connect`, so hosted games fail to show players or join.

`nix run .#build-macos` includes Microsoft's eight redistributable 32-bit DirectPlay files (`nix/directplay.nix`) in `dist/macos/directplay/`. On first launch, `civ3-play-macos` copies them into the prefix's `syswow64`, configures `HKCU\Software\Wine\DllOverrides`, and registers `dplayx.dll`, `dpnet.dll`, `dpnhpast.dll`, and `dpnhupnp.dll` with 32-bit `regsvr32`.

## Optional Finder / Spotlight app bundle

You can create `~/Applications/Civilization III.app` from a compiled installation root using `civ3-app-macos`:

```sh
./dist/macos/bin/civ3-app-macos bundle \
  --root "$HOME/Library/Application Support/civ3r" \
  --icon ./dist/macos/icon.png
```

Add `--fullscreen` to omit `--window`, or `--out DIR` to choose another destination folder. To stop a running bundle launch from Terminal:

```sh
"$HOME/Applications/Civilization III.app/Contents/MacOS/civ3-app-macos" stop
```

## Optional font glyph cache

Outlines from `LSANS.TTF` render text automatically. To use pre-generated Windows GDI ClearType glyph sheets instead, set `CIV3R_FONT_CACHE` to a directory containing `Lucida_Sans-*.png` and `Lucida_Sans-*.toml` (generated with `tools/gen-civ3-fonts`).
