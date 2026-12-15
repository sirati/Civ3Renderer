# Diagnostics, profiling, and testing

## Logs and render errors

Each game session writes two log files in the game's `Conquests` directory (or the launcher's private `Conquests` folder on Linux and macOS):

- `civ3-bridge.log`: startup, adapter selection, hooks, and first occurrences of errors (previous run kept as `civ3-bridge.previous.log`).
- `civ3-render-errors.log`: deduplicated render errors created fresh each run.

Every render error has a kind and a context (screen or surface plus asset class). Each unique `(kind, context)` pair is logged once with details of its first occurrence and the reporting side (`bridge` or `native`), and total counts are updated at the end of the file at most once per second. While errors occur, the viewer displays `"During the last second, N rendering errors happened."` below the top-left game messages.

| Kind | Meaning |
| --- | --- |
| `ArtDescription` | Failed to parse art TOML, unknown sprite/layer name, or invalid palette sets |
| `ArtImage` | Image file missing or unreadable across all art search folders |
| `ArtSheet` | Sprite sheet could not be cut |
| `Atlas` | Sprite too large, atlas page limit exceeded, or GPU upload failed |
| `ArtHandOver` | Failed to pass compiled art to the renderer |
| `ArtNotAdopted` | Out-of-order art adoption |
| `MissingSprite` | Scene or interface referenced an absent sprite |
| `MissingFont` | Font file or glyph sheet missing |
| `TextShape` | Characters not supported by the font |
| `UnsupportedDraw` | Unhandled game draw operation |
| `Gpu` | Adapter, surface, or texture limit failure |
| `SceneTransfer` | Failed to encode, decode, or deliver scene updates or input |
| `Viewer` | Viewer failed to start or exited with an error |
| `RenderWorker` | Render worker thread failed or refused a frame |
| `VisibleArtMissing` | Visible screen art did not arrive in time |
| `ViewsLeftOut` | Requested more views than the renderer supports |

## Frame timing and profiling

- Enable **Show FPS** and **Detailed FPS** in Preferences (Resolution tab) for live FPS, `CPU build` wall time, `GPU` render-pass duration, and `GPU gap ~` intervals.
- `TILE_VIEWER_PROFILE=1`: logs CPU step times, per-view GPU timestamps, and scene decode cadence every 5 seconds.
- `TILE_RENDER_GPU_TIMING=passes`: breaks GPU timing down per render pass.
- `CIV3R_PROFILE=1`: logs publisher snapshot timing on the bridge side.
- `TILE_VIEWER_LATENCY=1`: logs pointer-motion-to-present latency.
- `TILE_VIEWER_FRAME_TIMES=1`: logs frame intervals every 2 seconds.
- `TILE_RENDER_REUSE=0`: disables cached world-frame reuse so every frame renders in full.
- `TILE_VIEWER_LOOKS=off`: disables client-side hover/press looks for comparison.
- `TILE_VIEWER_LAYOUT=...`: overrides layout at startup for testing (for example `split=vertical,main=focus,pane=pointer,pane_zoom=2`).

## Verification tools

`civ3-tool` (`crates/civ3-bridge/src/bin/civ3-tool.rs`) inspects recorded traces offline:

- `civ3-tool drawdiff TRACE`: compares generated draw lists against a recorded trace.
- `civ3-tool pixeldiff TRACE GAME.png [DIFF.png]`: compares rendered output against a reference screenshot.
- `civ3-tool labels TRACE...`: compares generated city labels against recorded interface operations.
- `civ3-tool bench TRACE [--frames N] [--rebuild]`: benchmarks offscreen GPU rendering of a trace.
- `civ3-tool render TRACE OUT.png --reference`: renders using the CPU reference renderer for byte-for-byte comparison.
- `civ3-tool altrec ...`: replays recorded Alt-mode sessions (`alt-mode-*.altrec`).

Set `CIV3_INSTALL` to your Civilization III Complete directory when running tools or ignored tests that read original game assets.

## Running tests

Enter the Nix development shell and run tests with Cargo:

```sh
nix develop
cargo test
```

Additional checks:

```sh
# Cross-compiled Windows tests under Wine (tools/wine-run)
nix develop -c cargo test --target x86_64-pc-windows-gnu

# Linux launcher GPU and render-policy tests
nix develop -c python3 tools/test-civ3-play

# macOS launcher isolation and lifecycle tests (runs on Linux or macOS)
nix develop -c cargo build --locked -p civ3r-launcher
nix develop -c python3 tools/test-civ3-play-macos

# Accessibility visual fixture generator (requires CIV3_INSTALL)
nix develop -c cargo run -p civ3-bridge --example accessibility_shots
```
