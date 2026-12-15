# Documentation

## Getting started

- [Setting up Nix](nix-setup.md): install Nix on WSL, Linux, NixOS, or macOS, including single-user and BubbleWrap options.
- [Features and controls](features.md): layout, split views, zoom boxes, smooth list scrolling, Alt-mode button snapping, resolution scaling, accessibility, and keybindings.
- [macOS runtime notes](macos.md): single-process macOS setup, Apple Silicon Wine/FEX tuning, DirectPlay, and `.app` bundle creation.
- [Windows WoW64 runtime](wow64-windows.md): single-process Windows target via `WineWoW64onWindows` and DirectPlay registration.
- [Legacy jgl.dll mode (laggy)](legacy-jgl.md): how to compile, install, and run the opt-in legacy `jgl.dll` build for debugging or comparison.

## Architecture and internals

- [Architecture and crates](architecture.md): sibling repositories, workspace crates, GPU tile renderer internals, single-process dual-stack architecture, and Civilization III facts.
- [Diagnostics, profiling, and testing](diagnostics.md): `civ3-render-errors.log`, frame timing, profiling flags, `civ3-tool`, and test suites.
- [Concurrency model](concurrency.md): lock-free thread handoffs and actor boundaries.
- [Generic crate boundaries](generic-crates.md): separation between game-agnostic crates and Civilization III code.
- [Civilization III map rendering](civ3-map-rendering.md): reverse-engineered map, sprite, label, and terrain rules.
- [Audio engine](audio-engine.md): native `civ3-audio` engine and `sound.dll` replacement.

## Subsystem design notes

- [Independent camera](independent-camera.md) and [independent animations](independent-animations.md)
- [World input](world-input.md), [modal input](modal-input.md), and [smooth lists](smooth-lists.md)
- [Settings transactions](settings-transactions.md), [per-view layers](per-view-layers.md), and [clean map](clean-map.md)
- [Alt-mode recording](alt-mode-recording.md), [Alt setup controls](alt-setup-controls.md), [Alt status controls](alt-status-controls.md), and [native Alt sliders](native-alt-sliders.md)
- [Unit map notices](unit-map-notices.md)
- [JGL replacement](jgl-replacement.md), [JGL object semantics](jgl-object-semantics.md), [JGL contract audit](jgl-contract-audit.md), [JGL window contracts](jgl-window-contracts.md), [JGL mill icons](jgl-mill-icons.md), and [rerender roadmap](rerender-roadmap.md)
- [Steam multiplayer design](steam-multiplayer.md) and [Trade Net X native port notes](trade-net-x-native.md)
