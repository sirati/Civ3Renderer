# Setting up Nix

Civ3Renderer is compiled with Nix flakes. Nix provides the pinned compilers, cross-compilation toolchains, shader tools, and runtime libraries needed for every target.

## Windows (WSL2)

Windows builds are compiled inside Windows Subsystem for Linux (WSL2).

1. Open PowerShell as Administrator and install WSL2 with a Linux distribution (Ubuntu is the default):

   ```powershell
   wsl --install
   ```

   Reboot if prompted, then open your Linux distribution from the Start menu.

2. Enable `systemd` inside WSL2 so the Nix daemon can run. Inside WSL, edit `/etc/wsl.conf`:

   ```sh
   sudo tee /etc/wsl.conf >/dev/null <<'EOF'
   [boot]
   systemd=true
   EOF
   ```

   From PowerShell on Windows, restart WSL:

   ```powershell
   wsl --shutdown
   ```

3. Reopen WSL and install Nix. The Determinate Nix Installer enables flakes automatically and includes an uninstaller:

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
   ```

   Alternatively, use the official Nix installer and enable flakes manually (see [Enabling flakes](#enabling-flakes)):

   ```sh
   sh <(curl -L https://nixos.org/nix/install) --daemon
   ```

4. Keep this repository on the native WSL Linux filesystem (for example `~/Civ3Renderer`), not under `/mnt/c/`. Linux file locking, permissions, and sandboxing break or run slowly on Windows DrvFS mounts.

If you cannot enable `systemd` in WSL, see [Single-user Nix](#single-user-nix) below.

## Linux (non-NixOS)

Install the Nix package manager with the Determinate Nix Installer (flakes enabled by default):

```sh
curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
```

Or use the official multi-user installer:

```sh
sh <(curl -L https://nixos.org/nix/install) --daemon
```

Open a new shell so `nix` is on `PATH`. If you used the official installer, follow [Enabling flakes](#enabling-flakes).

## NixOS

Nix is already installed. Enable `nix-command` and `flakes` in `/etc/nixos/configuration.nix`:

```nix
nix.settings.experimental-features = [ "nix-command" "flakes" ];
```

Then rebuild your system (`sudo nixos-rebuild switch`). To try it without editing system configuration, pass `--extra-experimental-features 'nix-command flakes'` to any `nix` command.

## macOS

1. Install Apple's Command Line Tools:

   ```sh
   xcode-select --install
   ```

2. Install Nix with the Determinate Nix Installer:

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
   ```

   Or use the official macOS installer:

   ```sh
   sh <(curl -L https://nixos.org/nix/install)
   ```

Modern macOS has a read-only root filesystem, so Nix creates a dedicated APFS volume mounted at `/nix` and runs in multi-user daemon mode. Official single-user (`--no-daemon`) installation is not supported on current macOS releases.

Open a new terminal window after installation. If you used the official installer, follow [Enabling flakes](#enabling-flakes).

## Single-user Nix

On Linux and WSL, you do not have to run the multi-user `nix-daemon` service. There are two single-user options.

### Official single-user install (`--no-daemon`)

This creates `/nix` owned by your user (requires `sudo` once during installation) and runs Nix directly in your user account without `systemd` or a background daemon:

```sh
sh <(curl -L https://nixos.org/nix/install) --no-daemon
```

Source the profile script printed by the installer (or open a new shell), then enable flakes in `~/.config/nix/nix.conf`.

If builds fail inside WSL or a restricted container with sandbox errors, add `sandbox = false` (or `filter-syscalls = false`) to `~/.config/nix/nix.conf`.

### Rootless single-user Nix (`nix-portable`) and BubbleWrap

If you cannot create `/nix` or do not have root access on Linux or WSL, use [`nix-portable`](https://github.com/DavHau/nix-portable). It keeps the entire Nix store inside your home directory (`~/.nix-portable`) and maps it to `/nix` using a user-space container runtime:

```sh
curl -L https://github.com/DavHau/nix-portable/releases/latest/download/nix-portable-$(uname -m) -o ~/nix-portable
chmod +x ~/nix-portable
```

Run Nix commands through it, for example:

```sh
~/nix-portable nix run .#build-linux
```

`nix-portable` supports two containerization backends: BubbleWrap (`bwrap`, using Linux unprivileged user namespaces) and `proot` (user-space syscall interception). On some distributions and WSL setups, automatic runtime detection picks a backend that fails, crashes, or hangs. If the default runtime does not work, switch explicitly with `NP_RUNTIME`:

```sh
# Force BubbleWrap (fast; requires unprivileged user namespaces)
NP_RUNTIME=bwrap ~/nix-portable nix run .#build-linux

# Or force proot (slower; works when user namespaces are blocked)
NP_RUNTIME=proot ~/nix-portable nix run .#build-linux
```

Troubleshooting single-user containerization:

- **Inspect which runtime failed.** Prefix the command with `NP_DEBUG=1` (or `NP_DEBUG=2` for full shell tracing).
- **Ubuntu 24.04+ AppArmor restriction.** Newer Ubuntu releases restrict unprivileged user namespaces for unconfined binaries, which breaks `bwrap`. Install BubbleWrap (`sudo apt install bubblewrap`) and add an AppArmor profile for it:

  ```sh
  printf 'abi <abi/4.0>,\ninclude <tunables/global>\nprofile bwrap %s flags=(unconfined) {\n  userns,\n}\n' "$(command -v bwrap)" \
    | sudo tee /etc/apparmor.d/bwrap >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/bwrap
  ```

- **WSL filesystem mount.** Always keep both `nix-portable` and the Civ3Renderer checkout on the native Linux ext4 filesystem (for example under `$HOME`), never under `/mnt/c/`.

## Enabling flakes

If you installed Nix with the official installer (not the Determinate installer), enable the `nix-command` and `flakes` features in `~/.config/nix/nix.conf`:

```sh
mkdir -p ~/.config/nix
printf 'experimental-features = nix-command flakes\n' >> ~/.config/nix/nix.conf
```

## Verify and build notes

Confirm Nix and flakes work from inside your checkout:

```sh
nix --version
nix flake metadata
```

Build notes:

- **Public Git dependencies.** All sibling repositories (`tilerenderer`, `tilerenderer-gameengine`, `glass-shader-rs`, `pointer-control-rs`, `wine-unixlib-rs`, `inproc-rs`, `WineWoW64onWindows`) are public on GitHub. `nix run .#build-*` uses SSH when a GitHub SSH key is loaded and falls back to public HTTPS automatically otherwise.
- **First build time.** The first build downloads the Rust toolchain listed in `rust-toolchain.toml` and compiles the `rust-gpu` SPIR-V codegen backend. This takes several minutes and is cached per user for subsequent builds.
- **Unfree DirectPlay package.** The flake includes Microsoft's redistributable DirectPlay 8 DLLs (`nix/directplay.nix`) for LAN and Direct IP multiplayer, allowed by name inside `flake.nix` with a fixed SHA-256 hash. No global `NIXPKGS_ALLOW_UNFREE` override is needed.
