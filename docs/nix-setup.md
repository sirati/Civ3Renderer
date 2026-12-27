# Setting up Nix

Civ3Renderer is compiled with Nix flakes. Nix provides the pinned compilers, MinGW cross-toolchains, shader tools, and runtime libraries needed for every target.

Every section below gives exact commands you can copy and paste in order.

## Windows

You can use the interactive PowerShell setup script (which explains every action upfront, asks whether you have administrator privileges, builds inside a Podman or Docker container, shows live TUI progress, and optionally creates Desktop and Start Menu shortcuts), or follow one of the manual procedures below.

### Guided PowerShell installer (Podman / Docker container + Rust TUI)

In PowerShell, download and run the guided bootstrapper from [Civ3Renderer-installer](https://github.com/sirati/Civ3Renderer-installer):

```powershell
curl.exe -fL "https://raw.githubusercontent.com/sirati/Civ3Renderer-installer/main/install.ps1" -o "$env:TEMP\civ3r-install.ps1"
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\civ3r-install.ps1"
```

What this script does:
1. Explains its planned actions and asks whether you have Administrator privileges.
2. Checks for Podman (preferred) or Docker, offers installation via `winget` or GitHub releases if missing, and starts a persistent `docker.io/nixos/nix:latest` build container.
3. Launches the shared Rust installer TUI from [Civ3Renderer-installer-tui](https://github.com/sirati/Civ3Renderer-installer-tui) (remembering your last settings, supporting local or remote SSH installs, and self-updating on future runs).
4. Copies the compiled bundle out, installs into your Civilization III (with C3X) folder, optionally creates Desktop and Start Menu shortcuts, reports disk usage, and lets you keep (~100x faster updates) or delete the container.

If you prefer not to run the script, follow one of the manual setups below.

### Manual Option A: NixOS-WSL (recommended manual WSL setup)

1. Open PowerShell as Administrator and enable WSL2 without installing Ubuntu:

   ```powershell
   wsl --install --no-distribution
   ```

   If Windows 11 prints `The Windows Subsystem for Linux is not installed` (this happens on fresh Windows 11 installs without the Microsoft Store WSL package yet), enable the Windows features and install Microsoft's official WSL `.msi` directly instead:

   ```powershell
   Enable-WindowsOptionalFeature -Online -FeatureName VirtualMachinePlatform -All -NoRestart
   Enable-WindowsOptionalFeature -Online -FeatureName Microsoft-Windows-Subsystem-Linux -All -NoRestart
   $msiUrl = ((Invoke-RestMethod "https://api.github.com/repos/microsoft/WSL/releases/latest").assets | Where-Object { $_.name -like "*x64.msi" } | Select-Object -First 1).browser_download_url
   curl.exe -fL $msiUrl -o "$env:TEMP\wsl.msi"
   Start-Process msiexec.exe -ArgumentList "/i `"$env:TEMP\wsl.msi`" /qn /norestart" -Wait
   ```

   Reboot Windows after enabling WSL2, then reopen PowerShell and verify `wsl --version` prints a WSL version.

2. Download the official NixOS-WSL image and import it as a WSL2 distribution:

   ```powershell
   New-Item -ItemType Directory -Path "$env:LOCALAPPDATA\Civ3Renderer\NixOS" -Force | Out-Null
   curl.exe -fL "https://github.com/nix-community/NixOS-WSL/releases/latest/download/nixos.wsl" -o "$env:LOCALAPPDATA\Civ3Renderer\nixos.wsl"
   wsl --import NixOS "$env:LOCALAPPDATA\Civ3Renderer\NixOS" "$env:LOCALAPPDATA\Civ3Renderer\nixos.wsl" --version 2
   ```

3. Start a shell inside NixOS-WSL:

   ```powershell
   wsl -d NixOS
   ```

4. Inside NixOS-WSL, enable Nix flakes:

   ```sh
   mkdir -p ~/.config/nix
   grep -q 'experimental-features' ~/.config/nix/nix.conf 2>/dev/null || printf 'experimental-features = nix-command flakes\n' >> ~/.config/nix/nix.conf
   ```

   If `nix store info` fails on the very first boot of NixOS-WSL, exit WSL (`exit`), run `wsl --terminate NixOS` in PowerShell, and re-enter with `wsl -d NixOS`.

5. Inside NixOS-WSL, clone Civ3Renderer onto the native Linux filesystem (`~/Civ3Renderer`, never under `/mnt/c/`):

   ```sh
   nix shell nixpkgs#git -c git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
   cd ~/Civ3Renderer
   ```

6. Compile the Windows bundle:

   ```sh
   nix run .#build-windows
   ```

7. Copy the compiled bundle out of WSL into your Windows Civilization III (with C3X) installation (replace the path with your actual folder):

   ```sh
   nix run .#install-wsl -- "C:\Games\Civilization III Complete"
   ```

8. Start Civilization III on Windows by running `civ3r-wow64\Play Civilization III (Civ3Renderer).cmd` inside your Civilization III folder.

9. Optional: check how much disk space NixOS-WSL uses (in PowerShell) and remove it if you do not want to keep it for fast future rebuilds:

   ```powershell
   Get-Item "$env:LOCALAPPDATA\Civ3Renderer\NixOS\ext4.vhdx" | Select-Object Name, @{Name="GB";Expression={[math]::Round($_.Length/1GB,2)}}
   # Only run the next command if you want to delete NixOS-WSL (keeping it makes updates much faster):
   wsl --unregister NixOS
   ```

### Manual Option B: NixOS Docker container (no new WSL distro, easy cleanup)

If Docker Desktop is installed, you can compile inside a fresh `nixos/nix` container without installing a NixOS-WSL distribution or requiring Administrator privileges for the build itself.

1. If you do not have Docker Desktop yet, install it and start it from the Start menu:

   ```powershell
   winget install -e --id Docker.DockerDesktop
   ```

   Verify Docker is running:

   ```powershell
   docker info --format "{{.ServerVersion}}"
   ```

2. Create a build volume and start a `docker.io/nixos/nix:latest` container (replace `docker` with `podman` if using Podman):

   ```powershell
   docker volume create civ3r-nix-work
   docker run -d --name civ3r-nix-builder -v civ3r-nix-work:/work docker.io/nixos/nix:latest sleep infinity
   ```

3. Enable flakes (with `sandbox = false` for unprivileged containers), clone Civ3Renderer, and compile:

   ```powershell
   docker exec civ3r-nix-builder sh -c 'mkdir -p /etc/nix /work/home /work/cargo /work/rustup && { echo experimental-features = nix-command flakes; echo sandbox = false; } >> /etc/nix/nix.conf'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup civ3r-nix-builder sh -c 'nix shell nixpkgs#git -c git clone https://github.com/sirati/Civ3Renderer.git /work/Civ3Renderer'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup -w /work/Civ3Renderer civ3r-nix-builder nix run .#build-windows
   ```

4. Copy the compiled bundle out to Windows and run the installer (replace the game path with your own):

   ```powershell
   New-Item -ItemType Directory -Path "$env:LOCALAPPDATA\Civ3Renderer\dist\windows" -Force | Out-Null
   docker cp "civ3r-nix-builder:/work/Civ3Renderer/dist/windows/." "$env:LOCALAPPDATA\Civ3Renderer\dist\windows"
   powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Civ3Renderer\dist\windows\install-windows.ps1" "C:\Games\Civilization III Complete"
   ```

5. Check disk usage and optionally remove the container and volume (keeping them makes future updates much faster):

   ```powershell
   docker exec civ3r-nix-builder du -sh /nix /work
   # Only run these if you want to delete the build container and volume:
   docker rm -f civ3r-nix-builder
   docker volume rm civ3r-nix-work
   ```

### Manual Option C: Existing Ubuntu or Debian WSL2

If you already use Ubuntu or Debian in WSL2:

1. Enable `systemd` inside WSL so `nix-daemon` can run:

   ```sh
   printf '[boot]\nsystemd=true\n' | sudo tee /etc/wsl.conf >/dev/null
   ```

2. From PowerShell on Windows, restart WSL:

   ```powershell
   wsl --shutdown
   ```

3. Reopen your WSL terminal and install Nix (Determinate Nix Installer enables flakes automatically):

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
   ```

4. Load Nix into your current shell (or open a new terminal):

   ```sh
   . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
   ```

5. Clone Civ3Renderer on the native Linux filesystem (not under `/mnt/c/`), compile, and install:

   ```sh
   git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
   cd ~/Civ3Renderer
   nix run .#build-windows
   nix run .#install-wsl -- "C:\Games\Civilization III Complete"
   ```

If you cannot enable `systemd` in your WSL distro, use [Single-user Nix](#single-user-nix) below.

## Linux (non-NixOS)

### Guided installer (Podman / Docker container or native Nix, optional `.deb` package)

```sh
curl -fsSL "https://raw.githubusercontent.com/sirati/Civ3Renderer-installer/main/install.sh" -o /tmp/civ3r-install.sh
bash /tmp/civ3r-install.sh
```

This script from [Civ3Renderer-installer](https://github.com/sirati/Civ3Renderer-installer) explains what it will do, asks whether you have `sudo` privileges, checks for Podman (preferred) or Docker (offering distro-aware installation via `apt`, `dnf`, `pacman`, `zypper`, or `apk` if missing), forwards your SSH agent into a `nixos/nix` container, launches [Civ3Renderer-installer-tui](https://github.com/sirati/Civ3Renderer-installer-tui), optionally packages and installs a `.deb` (`nix run .#build-linux-deb`), and lets you keep or delete the build container afterwards.

### Manual Option A: NixOS Docker / Podman container (easiest cleanup, optional `.deb`)

1. Start a `docker.io/nixos/nix:latest` container with a build volume (replace `docker` with `podman` if using Podman):

   ```sh
   docker volume create civ3r-nix-work
   docker run -d --name civ3r-nix-builder -v civ3r-nix-work:/work docker.io/nixos/nix:latest sleep infinity
   ```

2. Enable flakes inside the container, clone Civ3Renderer, compile, and package a `.deb`:

   ```sh
   docker exec civ3r-nix-builder sh -c 'mkdir -p /etc/nix /work/home /work/cargo /work/rustup && printf "experimental-features = nix-command flakes\nsandbox = false\n" >> /etc/nix/nix.conf'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup civ3r-nix-builder sh -c 'nix shell nixpkgs#git -c git clone https://github.com/sirati/Civ3Renderer.git /work/Civ3Renderer'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup -w /work/Civ3Renderer civ3r-nix-builder nix run .#build-linux
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup -w /work/Civ3Renderer civ3r-nix-builder nix run .#build-linux-deb
   ```

3. Copy the `.deb` package out and install it on Ubuntu/Debian (or copy `dist/linux` instead if you prefer a portable folder):

   ```sh
   docker cp civ3r-nix-builder:/work/Civ3Renderer/dist/civ3renderer_0.1.0_amd64.deb ./
   sudo apt install --reinstall ./civ3renderer_0.1.0_amd64.deb
   ```

   Running the `.deb` launcher (`civ3renderer`) requires Wine 10+ with 64-bit WoW64 and Wayland support (such as WineHQ `winehq-stable` / `winehq-devel`); stock Ubuntu 24.04 `wine` 9.0 lacks WoW64, so install WineHQ or launch via `nix run .#play`.

4. Check container disk usage and optionally remove it (keeping it makes future updates much faster):

   ```sh
   docker exec civ3r-nix-builder du -sh /nix /work
   # Only run these if you want to delete the build container and volume:
   docker rm -f civ3r-nix-builder
   docker volume rm civ3r-nix-work
   ```

### Manual Option B: Native Nix install

1. Install Nix with the Determinate Nix Installer (enables flakes automatically and includes an uninstaller):

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
   ```

   Or use the official multi-user installer:

   ```sh
   sh <(curl -L https://nixos.org/nix/install) --daemon
   ```

2. Load Nix into your current shell (or open a new terminal):

   ```sh
   . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
   ```

3. If you used the official installer, enable flakes:

   ```sh
   mkdir -p ~/.config/nix
   grep -q 'experimental-features' ~/.config/nix/nix.conf 2>/dev/null || printf 'experimental-features = nix-command flakes\n' >> ~/.config/nix/nix.conf
   ```

4. Clone and compile:

   ```sh
   git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
   cd ~/Civ3Renderer
   nix run .#build-linux
   ```

## NixOS

Nix is already installed.

- **Permanent configuration:** add the line below inside `/etc/nixos/configuration.nix` (inside the top-level `{ ... }:` attribute set):

  ```nix
  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  ```

  Then apply the configuration:

  ```sh
  sudo nixos-rebuild switch
  ```

- **Without editing `/etc/nixos/configuration.nix`:** enable flakes for your user only:

  ```sh
  mkdir -p ~/.config/nix
  grep -q 'experimental-features' ~/.config/nix/nix.conf 2>/dev/null || printf 'experimental-features = nix-command flakes\n' >> ~/.config/nix/nix.conf
  ```

Then clone and compile:

```sh
git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
cd ~/Civ3Renderer
nix run .#build-linux
```

## macOS

### Guided installer (Podman / Docker container or native Nix)

Download and run the guided bootstrapper from [Civ3Renderer-installer](https://github.com/sirati/Civ3Renderer-installer):

```sh
curl -fsSL "https://raw.githubusercontent.com/sirati/Civ3Renderer-installer/main/install.sh" -o /tmp/civ3r-install.sh
bash /tmp/civ3r-install.sh
```

The script explains upfront what it will do, asks whether you have administrator privileges, and lets you choose either a rootless Podman (preferred) or Docker container hybrid build or native macOS Nix. In hybrid mode, the Linux container cross-compiles the 32-bit Windows DLLs, shaders, and DirectPlay files (`build-macos-dlls`) while macOS compiles the native Metal launcher and renderer locally using Xcode Command Line Tools and Rust. The script runs [Civ3Renderer-installer-tui](https://github.com/sirati/Civ3Renderer-installer-tui), reports disk usage, and lets you keep or remove any container afterwards.

### Manual Option A: Native macOS Nix (all-in-one native macOS build)

Modern macOS has a read-only root filesystem, so native Nix creates an APFS volume at `/nix` and runs in daemon mode (requires macOS administrator privileges once during installation).

1. Install Apple's Command Line Tools (click Install in the dialog and wait until it finishes):

   ```sh
   xcode-select --install
   ```

2. Install Nix with the Determinate Nix Installer (enables flakes automatically and provides `/nix/nix-installer uninstall` for clean removal):

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
   ```

3. Load Nix into your current terminal (or open a new Terminal window):

   ```sh
   . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
   ```

4. Clone and compile for macOS:

   ```sh
   git clone https://github.com/sirati/Civ3Renderer.git ~/Civ3Renderer
   cd ~/Civ3Renderer
   nix run .#build-macos
   ```

5. Start Civilization III:

   ```sh
   nix run .#play -- "/path/to/Civilization III Complete"
   ```

### Manual Option B: NixOS Docker / Podman container on macOS (rootless, easy cleanup)

If you do not want to create a `/nix` APFS volume on macOS and already have a container runtime (Docker Desktop, OrbStack, Colima, or Podman), you can run Nix inside a fresh `docker.io/nixos/nix:latest` Linux container without root on macOS.

> Note: A Linux container can compile the **Windows** (`build-windows`) or **Linux** (`build-linux`) bundle without touching `/nix` on macOS. For native **macOS** Metal builds, the container can also cross-build the 32-bit Windows companion DLLs, shaders, and DirectPlay files (`build-macos-dlls`) while macOS compiles the native Metal binaries locally with Xcode Command Line Tools and Rust (the guided installer above automates this hybrid flow). Running everything in a single `nix run .#build-macos` command uses Native macOS Nix above.

1. Start a `docker.io/nixos/nix:latest` container with a build volume (replace `docker` with `podman` if using Podman):

   ```sh
   docker volume create civ3r-nix-work
   docker run -d --name civ3r-nix-builder -v civ3r-nix-work:/work docker.io/nixos/nix:latest sleep infinity
   ```

2. Enable flakes inside the container, clone Civ3Renderer, and compile the Windows bundle:

   ```sh
   docker exec civ3r-nix-builder sh -c 'mkdir -p /etc/nix /work/home /work/cargo /work/rustup && printf "experimental-features = nix-command flakes\nsandbox = false\n" >> /etc/nix/nix.conf'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup civ3r-nix-builder sh -c 'nix shell nixpkgs#git -c git clone https://github.com/sirati/Civ3Renderer.git /work/Civ3Renderer'
   docker exec -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup -w /work/Civ3Renderer civ3r-nix-builder nix run .#build-windows
   ```

3. Copy the compiled Windows bundle out to your Mac:

   ```sh
   mkdir -p ./dist/windows
   docker cp civ3r-nix-builder:/work/Civ3Renderer/dist/windows/. ./dist/windows/
   ```

4. Check disk usage and optionally remove the container and volume (keeping them makes future updates much faster):

   ```sh
   docker exec civ3r-nix-builder du -sh /nix /work
   # Only run these if you want to delete the build container and volume:
   docker rm -f civ3r-nix-builder
   docker volume rm civ3r-nix-work
   ```

## Single-user Nix (Linux and WSL without systemd)

On Linux and WSL, you do not need `systemd` or `nix-daemon`. There are two single-user options.

### Official single-user install (`--no-daemon`)

Creates `/nix` owned by your user (uses `sudo` once during install) and runs Nix directly without a background daemon:

```sh
sh <(curl -L https://nixos.org/nix/install) --no-daemon
. "$HOME/.nix-profile/etc/profile.d/nix.sh"
mkdir -p ~/.config/nix
printf 'experimental-features = nix-command flakes\n' >> ~/.config/nix/nix.conf
```

If builds fail inside WSL or a restricted container with sandbox errors, disable Nix sandboxing in `~/.config/nix/nix.conf`:

```sh
printf 'sandbox = false\n' >> ~/.config/nix/nix.conf
```

### Rootless single-user Nix (`nix-portable`) and BubbleWrap

If you do not have root access and cannot create `/nix` on Linux or WSL, use [`nix-portable`](https://github.com/DavHau/nix-portable). It keeps the entire Nix store in `~/.nix-portable` and maps it to `/nix` using a user-space container runtime:

```sh
curl -L "https://github.com/DavHau/nix-portable/releases/latest/download/nix-portable-$(uname -m)" -o ~/nix-portable
chmod +x ~/nix-portable
```

Run Nix commands through it, for example:

```sh
~/nix-portable nix run .#build-linux
```

`nix-portable` supports two containerization backends: BubbleWrap (`bwrap`, using unprivileged Linux user namespaces) and `proot` (user-space syscall interception). On some distributions and WSL setups, automatic detection picks a backend that fails or hangs. Switch explicitly with `NP_RUNTIME`:

```sh
# Force BubbleWrap (fast; requires unprivileged user namespaces)
NP_RUNTIME=bwrap ~/nix-portable nix run .#build-linux

# Or force proot (slower; works when user namespaces are blocked)
NP_RUNTIME=proot ~/nix-portable nix run .#build-linux
```

Troubleshooting `nix-portable`:

- **See which runtime failed:** prefix the command with `NP_DEBUG=1` (or `NP_DEBUG=2` for full tracing).
- **Ubuntu 24.04+ AppArmor userns restriction:** newer Ubuntu releases block unprivileged user namespaces for unconfined binaries, which breaks `bwrap`. Install BubbleWrap and add an AppArmor profile:

  ```sh
  sudo apt-get update && sudo apt-get install -y bubblewrap
  printf 'abi <abi/4.0>,\ninclude <tunables/global>\nprofile bwrap %s flags=(unconfined) {\n  userns,\n}\n' "$(command -v bwrap)" \
    | sudo tee /etc/apparmor.d/bwrap >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/bwrap
  ```

- **WSL filesystem mount:** always keep both `~/nix-portable` and `~/Civ3Renderer` on the native WSL Linux ext4 filesystem, never under `/mnt/c/`.

## Verify and build notes

Confirm Nix and flakes work from inside your checkout:

```sh
nix --version
nix flake metadata
```

Build notes:

- **Public HTTPS dependencies.** All sibling repositories (`tilerenderer`, `tilerenderer-gameengine`, `glass-shader-rs`, `pointer-control-rs`, `wine-unixlib-rs`, `inproc-rs`, `WineWoW64onWindows`) are public on GitHub and pinned over public HTTPS. No GitHub account or SSH key is required to build.
- **Container UID/GID mapping.** Multi-user `nix-daemon` requires a mapped range of `nixbld` UIDs/GIDs (`/etc/subuid` and `/etc/subgid`), which not all rootless Podman/Docker hosts configure. The `nixos/nix` container recipes above run single-user Nix with `sandbox = false`, which needs only a single UID inside the container namespace and works even without `/etc/subuid`/`/etc/subgid` ranges.
- **CPU core limiting.** Both guided installers ask how many CPU cores/jobs to use before compiling (passing `--max-jobs`, `--cores`, and `CARGO_BUILD_JOBS`), while prefetching and evaluating the Nix flake in the background. For manual builds, pass `--max-jobs N --cores N` and set `CARGO_BUILD_JOBS=N`.
- **First build time.** The first build downloads the Rust toolchain in `rust-toolchain.toml`, compiles the `rust-gpu` SPIR-V codegen backend, and (for Windows builds) builds `WineWoW64onWindows`. Subsequent builds reuse the Nix store and Cargo target cache and finish much faster.
- **Unfree DirectPlay package.** The flake includes Microsoft's redistributable DirectPlay 8 DLLs (`nix/directplay.nix`) for LAN and Direct IP multiplayer, allowed by name inside `flake.nix` with a fixed SHA-256 hash. No global `NIXPKGS_ALLOW_UNFREE` override is needed.
