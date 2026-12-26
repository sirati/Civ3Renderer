# Documentation

- [Setting up Nix](nix-setup.md): installing Nix with flakes on Windows (NixOS-WSL or Docker/Podman), Linux, NixOS, and macOS, plus single-user Nix (`--no-daemon`) and `nix-portable` with BubbleWrap.
- [Manual compilation and installation](manual-install.md): building bundles and Linux `.deb` packages, launching locally, installing from WSL2, and deploying to Windows over SSH.
- [Development setup](development.md): entering `nix develop`, running unit and cross-target tests, and working across sibling crates.
- [Features and controls](features.md): GPU rendering, split screen, zoom views, mouse/keyboard input, accessibility, native audio, and multiplayer.
- [Architecture and crates](architecture.md): single-process WoW64 dual-stack layout, crate map, sibling repositories, and renderer design.
- [macOS runtime notes](macos.md): Apple Silicon / Intel runtime details, native launcher options, and `.app` bundle setup.
- [Windows WoW64 runtime](wow64-windows.md): how Civ3Renderer runs natively on x64 Windows via `WineWoW64onWindows`.
- [Diagnostics, profiling, and testing](diagnostics.md): runtime environment variables, tracing, shader profiling, and test suites.
- [Legacy jgl.dll mode (laggy)](legacy-jgl.md): how to opt in to the legacy `jgl.dll` build for debugging or comparison.
- [Civilization III map rendering](civ3-map-rendering.md): reverse-engineered terrain, fog, unit, city, and label drawing rules.
- [Generic crate boundaries](generic-crates.md): keeping `tilerenderer` and `tilerenderer-gameengine` free of game-specific code.
- [Smooth lists](smooth-lists.md): pixel-scrolled list views in the bridge and viewer.
- [Native audio design](audio-engine.md#5-implementation-architecture): lock-free audio engine and `sound.dll` shim design.
- [Audio hooks and exports](audio-engine.md#2-exports-and-loading-protocol-x-pcgames-sounddll): `sound.dll` exports, object vtables, and DirectSound contracts.
- [Audio installation and recovery](audio-engine.md#53-installation-and-recovery): installing, verifying, and troubleshooting native audio.
- [DirectPlay](wow64-windows.md#multiplayer-directplay-in-every-install): DirectPlay 8 packaging and registration for LAN/Direct IP multiplayer.
