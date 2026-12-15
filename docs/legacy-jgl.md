# Legacy `jgl.dll` mode (laggy)

> **Warning: Legacy `jgl.dll` mode is laggy and unsupported for normal play.**
> Default Civ3Renderer builds replace `jgl.dll` completely (no-jgl mode) so the game performs no legacy CPU canvas rasterization. Legacy `jgl.dll` mode keeps the original `jgl.dll` loaded and hooks its methods, which adds heavy CPU overhead and frame stalls, especially under Wine and FEX. Use it only for debugging or pixel-by-pixel comparison against the game's original renderer.

Normal Nix build commands (`nix run .#build-linux`, `nix run .#build-macos`, `nix run .#build-windows`) only build the no-jgl version and ignore `CIV3R_JGL=original`.

## Compile the legacy `jgl.dll` bridge

Build `civ3-bridge` inside `nix develop` with the opt-in `legacy-jgl` Cargo feature:

```sh
nix develop -c cargo build --locked --release \
  -p civ3-bridge --lib --features legacy-jgl \
  --target i686-pc-windows-gnu
```

This writes the legacy-capable bridge to `target/i686-pc-windows-gnu/release/ifc23.dll`.

## Install

First build a normal bundle for your platform (`nix run .#build-linux`, `nix run .#build-macos`, or `nix run .#build-windows`), then overwrite its `IFC23.dll` with the `legacy-jgl` build:

- **Linux:** copy `target/i686-pc-windows-gnu/release/ifc23.dll` to `dist/linux/bin/IFC23.dll`.
- **macOS:** copy `target/i686-pc-windows-gnu/release/ifc23.dll` to `dist/macos/bin/IFC23.dll`.
- **Windows:** copy `target/i686-pc-windows-gnu/release/ifc23.dll` to `dist/windows/IFC23.dll`, then re-run `nix run .#install-wsl` or `nix run .#deploy-windows` (or copy it directly over `Conquests\IFC23.dll`).

## Run

Set `CIV3R_JGL=original` when starting the game so the bridge loads the original `jgl.dll` instead of standing in for it:

- **Linux or macOS:**

  ```sh
  CIV3R_JGL=original nix run .#play -- "/path/to/Civilization III Complete"
  ```

  Append `--compare` to show the game's original window beside the renderer for side-by-side comparison.

- **Windows:**

  ```cmd
  set CIV3R_JGL=original
  "C:\Games\Civilization III Complete\civ3r-wow64\Play Civilization III (Civ3Renderer).cmd"
  ```

  Pass `--compare` to show the original game window next to the renderer.
