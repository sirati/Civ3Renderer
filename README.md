# Civ3Renderer

A GPU-driven replacement renderer and native audio engine for Civilization III: Conquests (with [C3X](https://github.com/maxpetul/C3X)). Civ3Renderer runs in a single process without `jgl.dll`.

## Working features

- Windowed mode
- Arbitrary screen ratio
- Renderer is 100% GPU controlled
- World and UI updates by the game are processed 100% async
- Interturn information popups no longer stop the calculation until confirmed
- Scale World, Shell UI, and Menu UI independently
- Split screen
- Mousepad 2D world scrolling and flicking
- Civ VI style world panning and unit movement
- Experimental unit + mouse locked splitscreen
- Experimental snap mouse to UI accessibility (`ALT` toggles it)
- Visual accessibility features

## Broken

- Steam multiplayer (LAN works)
- Windows detecting that you are missing the DirectPlay library (if multiplayer works without Civ3Renderer it will work with it)

## Wishlist (all very close to done)

- Co-op mode multiplayer
- Multi-monitor aligned views
- Modular or scripted graphics overrides for modpacks (for example, each civilization or individual cities using different graphics)

## Prerequisites

- An existing **Civilization III: Complete** (Conquests) installation with **C3X** already installed.
- **Nix** (for manual builds and development). If you do not have Nix yet, see [Setting up Nix](docs/nix-setup.md).

## Installation and development

- **Easy guided installation (recommended):** follow the [Civ3Renderer-installer README](https://github.com/sirati/Civ3Renderer-installer#readme) (sets up Podman or Docker automatically, launches the shared [Rust installer TUI](https://github.com/sirati/Civ3Renderer-installer-tui), supports local and remote SSH installs, and remembers your choices for updates).
- **Manual compilation and installation:** see [Manual installation](docs/manual-install.md) (requires [Nix](docs/nix-setup.md)).
- **Development environment:** see [Development setup](docs/development.md) (requires [Nix](docs/nix-setup.md)).

## Documentation

- [Setting up Nix](docs/nix-setup.md) (Windows NixOS-WSL/Docker, Linux, NixOS, macOS, single-user / BubbleWrap)
- [Manual installation](docs/manual-install.md)
- [Development setup](docs/development.md)
- [Features and controls](docs/features.md)
- [Architecture and crates](docs/architecture.md)
- [macOS runtime notes](docs/macos.md)
- [Windows WoW64 runtime](docs/wow64-windows.md)
- [Diagnostics, profiling, and testing](docs/diagnostics.md)
- [Legacy jgl.dll mode (laggy)](docs/legacy-jgl.md)
- [Full documentation index](docs/README.md)
