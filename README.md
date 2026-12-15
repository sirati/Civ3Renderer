# Civ3Renderer

A GPU-driven replacement renderer and native audio engine for Civilization III: Conquests (with [C3X](https://github.com/maxpetul/C3X)). Civ3Renderer runs in a single process without `jgl.dll`.

## Prerequisites

- An existing **Civilization III: Complete** (Conquests) installation with **C3X** already installed.
- **Nix.** This project is compiled with Nix. If you do not have Nix yet, [click here to see how to set it up on your system](docs/nix-setup.md) (Windows via NixOS-WSL or Docker, Linux, NixOS, or macOS).

## Quick guided setup (Windows, Linux, and macOS)

All guided installers explain what they will do upfront, link to [docs/nix-setup.md](docs/nix-setup.md) if you prefer manual commands, ask whether you have admin privileges and prefer a container or native Nix, and launch the shared Rust progress TUI (`civ3r-setup`):

- **Windows (PowerShell, Docker `nixos/nix` or NixOS-WSL):**

  ```powershell
  curl.exe -fL "https://raw.githubusercontent.com/sirati/Civ3Renderer/master/tools/windows/build-civ3r-wsl.ps1" -o "$env:TEMP\build-civ3r-wsl.ps1"
  powershell -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\build-civ3r-wsl.ps1"
  ```

- **Linux & macOS (`setup.sh`, Docker/Podman `nixos/nix` or native Nix; supports Linux `.deb` packaging):**

  ```sh
  curl -fsSL "https://raw.githubusercontent.com/sirati/Civ3Renderer/master/tools/setup.sh" -o /tmp/civ3r-setup.sh
  bash /tmp/civ3r-setup.sh
  ```

## Compile

Clone this repository and run the Nix command for your target platform from the repository root:

- **Linux (x86_64, Wayland + Vulkan):**

  ```sh
  nix run .#build-linux
  ```

  Outputs the bundle to `dist/linux/`.

- **macOS (Apple Silicon or Intel, Metal):**

  ```sh
  nix run .#build-macos
  ```

  Outputs the bundle to `dist/macos/`.

- **Windows (x86_64, compiled from WSL2, Docker, Linux, or macOS):**

  ```sh
  nix run .#build-windows
  ```

  Outputs the bundle to `dist/windows/`. Building on x86_64 Linux, WSL2, or a Linux Docker container bundles `WineWoW64onWindows` automatically; on native macOS, pass `CIV3R_WOW64_RUNTIME=/path/to/runtime` if you want it included.

All commands above build the default no-`jgl.dll` version. If you need the legacy `jgl.dll` build for debugging or comparison (note: it is laggy), see [docs/legacy-jgl.md](docs/legacy-jgl.md).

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

Then start the game on Windows by running `civ3r-wow64\Play Civilization III (Civ3Renderer).cmd` inside your Civilization III folder.

### Deploy to a Windows machine over SSH (from Linux or macOS)

After running `nix run .#build-windows` on Linux or macOS, deploy directly to a Windows machine with OpenSSH enabled, specifying the SSH target and the Windows path to Civilization III (with C3X already installed):

```sh
nix run .#deploy-windows -- user@windows-host "C:\Games\Civilization III Complete"
```

Pass `--help` for SSH port, key, jump host, and custom runtime directory options.

## Documentation

- [Setting up Nix](docs/nix-setup.md) (Windows NixOS-WSL/Docker, Linux, NixOS, macOS, single-user / BubbleWrap)
- [Features and controls](docs/features.md)
- [Architecture and crates](docs/architecture.md)
- [macOS runtime notes](docs/macos.md)
- [Windows WoW64 runtime](docs/wow64-windows.md)
- [Diagnostics, profiling, and testing](docs/diagnostics.md)
- [Legacy jgl.dll mode (laggy)](docs/legacy-jgl.md)
- [Full documentation index](docs/README.md)
