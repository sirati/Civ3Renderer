# Manual compilation and installation

If you prefer not to use the guided [Civ3Renderer-installer](https://github.com/sirati/Civ3Renderer-installer#readme), you can compile and install Civ3Renderer directly with Nix.

## Prerequisites

- An existing **Civilization III: Complete** (Conquests) installation with **C3X** already installed.
- **Nix** with flakes enabled. If you do not have Nix yet, follow [Setting up Nix](nix-setup.md) first (Windows via NixOS-WSL or Podman/Docker, Linux, NixOS, or macOS).

## Clone

```sh
nix shell nixpkgs#git -c git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
cd ~/Civ3Renderer
```

Using `nix shell nixpkgs#git` works on fresh NixOS-WSL images and containers where `git` is not preinstalled (if `git` is already installed, plain `git clone` works as well). On Windows WSL2, keep the clone on the native Linux filesystem (`~/Civ3Renderer`), never under `/mnt/c/`.

## Compile

Run the Nix command for your target platform from the repository root:

- **Linux (x86_64, Wayland + Vulkan):**

  ```sh
  nix run .#build-linux
  ```

  Outputs the bundle to `dist/linux/`. To also package a Debian `.deb` installer (`dist/civ3renderer_0.1.0_amd64.deb` installing `/usr/bin/civ3renderer` and an application menu entry):

  ```sh
  nix run .#build-linux-deb
  sudo apt install --reinstall ./dist/civ3renderer_0.1.0_amd64.deb
  ```

  Running `civ3renderer` from the `.deb` requires Wine 10+ with 64-bit WoW64 and Wayland support (such as WineHQ `winehq-stable` / `winehq-devel`); stock Ubuntu 24.04 `wine` 9.0 lacks WoW64, so install WineHQ or launch via `nix run .#play`.

- **macOS (Apple Silicon or Intel, Metal):**

  ```sh
  nix run .#build-macos
  ```

  Outputs the bundle to `dist/macos/`.

- **Windows (x86_64, compiled from WSL2, Docker/Podman, Linux, or macOS):**

  ```sh
  nix run .#build-windows
  ```

  Outputs the bundle to `dist/windows/`. Building on x86_64 Linux, WSL2, or a Linux container bundles `WineWoW64onWindows` automatically; on native macOS, pass `CIV3R_WOW64_RUNTIME=/path/to/runtime` if you want it included.

To restrict CPU usage during compilation, pass `--max-jobs N --cores N` and set `CARGO_BUILD_JOBS=N`.

All commands above build the default single-process, no-`jgl.dll` version. If you need the legacy `jgl.dll` build for debugging or comparison (note: it is laggy), see [Legacy jgl.dll mode](legacy-jgl.md).

## Run and install

### Run locally on Linux or macOS

After compiling for your host, start Civilization III by passing your Civilization III installation directory (with C3X already installed):

```sh
nix run .#play -- "/path/to/Civilization III Complete"
```

Your original game directory is left untouched; the launcher links assets into a private runtime directory and sets up Wine and DirectPlay automatically. Pass `--window` for windowed mode, or `--help` for all options.

### Install on Windows from WSL2

After running `nix run .#build-windows` inside WSL2, copy the compiled files out of WSL into your Windows Civilization III (with C3X) installation:

```sh
nix run .#install-wsl -- "C:\Games\Civilization III Complete"
```

Then start Civilization III on Windows by running `civ3r-wow64\Play Civilization III (Civ3Renderer).cmd` inside your Civilization III folder.

### Deploy to a Windows machine over SSH (from Linux or macOS)

After running `nix run .#build-windows` on Linux or macOS, deploy directly to a Windows machine with OpenSSH enabled, specifying the SSH target and the Windows path to Civilization III (with C3X already installed):

```sh
nix run .#deploy-windows -- user@windows-host "C:\Games\Civilization III Complete"
```

Pass `--help` for SSH port, identity key, jump host, and custom runtime directory options.
