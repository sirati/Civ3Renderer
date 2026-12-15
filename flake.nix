{
  description = "Civ3Renderer: modern GPU tile and UI renderer for Civilization III: Conquests";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Intel macOS remains supported via the 26.05 Darwin branch.
    nixpkgs-darwin.url = "github:NixOS/nixpkgs/nixpkgs-26.05-darwin";
    wine-wow64-windows.url = "github:sirati/WineWoW64onWindows";
  };

  outputs = { self, nixpkgs, nixpkgs-darwin, wine-wow64-windows }:
    let
      systems = [ "x86_64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

      pkgsFor = system:
        import (if system == "x86_64-darwin" then nixpkgs-darwin else nixpkgs) {
          inherit system;
          config.allowUnfreePredicate = p: nixpkgs.lib.getName p == "directplay-redist";
        };
    in
    {
      # Microsoft's 32-bit DirectPlay files for LAN and Direct IP multiplayer
      # (tools/install-directplay). Unfree but redistributable; allowed by name only.
      packages = forAllSystems (system:
        let
          pkgs = pkgsFor system;
        in
        {
          directplay = pkgs.callPackage ./nix/directplay.nix { };
          setup-tui = pkgs.runCommandCC "civ3r-setup" {
            nativeBuildInputs = [ pkgs.rustc ];
          } ''
            mkdir -p "$out/bin"
            rustc --edition 2024 -O ${./crates/civ3r-setup/src/main.rs} -o "$out/bin/civ3r-setup"
          '';
        });

      devShells = forAllSystems (system:
        let
          pkgs = pkgsFor system;
          linux = pkgs.stdenv.hostPlatform.isLinux;
          mingw64 = pkgs.pkgsCross.mingwW64;
          mingw32 = pkgs.pkgsCross.mingw32;
          runtimeLibs = pkgs.lib.optionals linux (with pkgs; [
            vulkan-loader
            wayland
            libxkbcommon
            libGL
            alsa-lib
          ]);
        in
        {
          default = pkgs.mkShell ({
            # The Rust toolchain comes from rustup (rust-toolchain.toml); the
            # shader build pulls rust-gpu's pinned nightly into the user's cache.
            nativeBuildInputs = with pkgs; [
              git
              openssh
              rustup
              pkg-config
              python3
              ripgrep
              spirv-tools
            ] ++ pkgs.lib.optionals linux [
              pkgs.gcc
              mingw64.stdenv.cc
              mingw32.stdenv.cc
            ];
            buildInputs = runtimeLibs;

            shellHook = ''
              export PATH="$HOME/.cargo/bin:$PATH"
              if [ -z "''${GIT_CONFIG_COUNT:-}" ] && ! ssh -T -o BatchMode=yes -o ConnectTimeout=5 git@github.com 2>&1 | grep -q "successfully authenticated"; then
                export CARGO_NET_GIT_FETCH_WITH_CLI=true
                export GIT_CONFIG_COUNT=2
                export GIT_CONFIG_KEY_0=url.https://github.com/.insteadOf
                export GIT_CONFIG_VALUE_0=ssh://git@github.com/
                export GIT_CONFIG_KEY_1=url.https://github.com/.insteadOf
                export GIT_CONFIG_VALUE_1=git@github.com:
              fi
            '' + pkgs.lib.optionalString linux ''
              export CC=gcc CXX=g++
              export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
              export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
              export CC_i686_pc_windows_gnu=i686-w64-mingw32-gcc
              export CXX_i686_pc_windows_gnu=i686-w64-mingw32-g++
              export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER="$PWD/tools/wine-run"
              export CARGO_TARGET_I686_PC_WINDOWS_GNU_RUNNER="$PWD/tools/wine-run"
              if [ -n "''${CIV3_INSTALL:-}" ] && [ -z "''${TEST_FONT:-}" ]; then
                export TEST_FONT="$CIV3_INSTALL/LSANS.TTF"
              fi
            '';
          } // pkgs.lib.optionalAttrs linux {
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = "x86_64-w64-mingw32-gcc";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-L native=${mingw64.windows.pthreads}/lib";
            CARGO_TARGET_I686_PC_WINDOWS_GNU_LINKER = "i686-w64-mingw32-gcc";
            CARGO_TARGET_I686_PC_WINDOWS_GNU_RUSTFLAGS =
              "-L native=${mingw32.windows.pthreads}/lib "
              + "-L native=${mingw32.windows.mcfgthreads}/lib "
              + "-C link-arg=-Wl,-Bstatic -C link-arg=-lmcfgthread "
              + "-C link-arg=-Wl,-Bdynamic -C link-arg=-lkernel32 -C link-arg=-lntdll";

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
          });
        });

      apps = forAllSystems (system:
        let
          pkgs = pkgsFor system;
          linux = pkgs.stdenv.hostPlatform.isLinux;
          darwin = pkgs.stdenv.hostPlatform.isDarwin;
          mingw64 = pkgs.pkgsCross.mingwW64;
          mingw32 = pkgs.pkgsCross.mingw32;
          directplay = self.packages.${system}.directplay;
          runtimeLibs = pkgs.lib.optionals linux (with pkgs; [
            vulkan-loader
            wayland
            libxkbcommon
            libGL
            alsa-lib
          ]);

          mingwEnv = ''
            export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
            export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
            export CC_i686_pc_windows_gnu=i686-w64-mingw32-gcc
            export CXX_i686_pc_windows_gnu=i686-w64-mingw32-g++
            export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
            export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=${mingw64.windows.pthreads}/lib"
            export CARGO_TARGET_I686_PC_WINDOWS_GNU_LINKER=i686-w64-mingw32-gcc
            export CARGO_TARGET_I686_PC_WINDOWS_GNU_RUSTFLAGS="-L native=${mingw32.windows.pthreads}/lib -L native=${mingw32.windows.mcfgthreads}/lib -C link-arg=-Wl,-Bstatic -C link-arg=-lmcfgthread -C link-arg=-Wl,-Bdynamic -C link-arg=-lkernel32 -C link-arg=-lntdll"
          '';

          buildTools = with pkgs; [
            bash
            coreutils
            findutils
            git
            gnugrep
            gnused
            openssh
            pkg-config
            python3
            rustup
            spirv-tools
            mingw32.stdenv.cc
            mingw64.stdenv.cc
          ] ++ pkgs.lib.optionals linux [ pkgs.gcc ];

          mkBuildApp = desc: variant: extraEnv: {
            type = "app";
            meta.description = desc;
            program = "${pkgs.writeShellScript "civ3r-build-${variant}" ''
              set -euo pipefail
              export PATH="${pkgs.lib.makeBinPath buildTools}:$HOME/.cargo/bin:$PATH"
              ${pkgs.lib.optionalString linux ''
                export CC=gcc CXX=g++
                export PKG_CONFIG_PATH="${pkgs.lib.makeSearchPathOutput "dev" "lib/pkgconfig" runtimeLibs}''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
                export LIBRARY_PATH="${pkgs.lib.makeLibraryPath runtimeLibs}''${LIBRARY_PATH:+:$LIBRARY_PATH}"
              ''}
              ${mingwEnv}
              export CIV3R_DIRECTPLAY_DIR="${directplay}"
              ${extraEnv}
              exec bash ./tools/build-variant ${variant} "$@"
            ''}";
          };

          playTools = with pkgs; [
            bash
            coreutils
            findutils
            gawk
            gnugrep
            gnused
          ];

          deployTools = with pkgs; [
            bash
            coreutils
            gnutar
            gzip
            openssh
            python3
          ];

          debTools = with pkgs; [
            bash
            binutils
            coreutils
            findutils
            gawk
            gnutar
            gzip
          ];
        in
        {
          setup-tui = {
            type = "app";
            meta.description = "Interactive Civ3Renderer setup and compilation TUI";
            program = "${self.packages.${system}.setup-tui}/bin/civ3r-setup";
          };

          build-windows = mkBuildApp "Build the Windows single-process Civ3Renderer bundle" "windows" (
            pkgs.lib.optionalString (system == "x86_64-linux") ''
              export CIV3R_WOW64_RUNTIME="''${CIV3R_WOW64_RUNTIME:-${wine-wow64-windows.packages.x86_64-linux.default}}"
            ''
          );

          deploy-windows = {
            type = "app";
            meta.description = "Deploy a compiled Windows Civ3Renderer bundle over SSH";
            program = "${pkgs.writeShellScript "civ3r-deploy-windows" ''
              set -euo pipefail
              export PATH="${pkgs.lib.makeBinPath deployTools}:$PATH"
              exec bash ./tools/deploy-windows-ssh "$@"
            ''}";
          };

          play = {
            type = "app";
            meta.description = "Run Civilization III locally with the compiled single-process Civ3Renderer";
            program = "${pkgs.writeShellScript "civ3r-play" ''
              set -euo pipefail
              export PATH="${pkgs.lib.makeBinPath playTools}:$PATH"
              ${pkgs.lib.optionalString linux ''
                export CIV3R_WINE="''${CIV3R_WINE:-${pkgs.wineWow64Packages.waylandFull}}"
                export CIV3R_RUNTIME_LIBS="''${CIV3R_RUNTIME_LIBS:-${pkgs.lib.makeLibraryPath runtimeLibs}}"
                export CIV3R_WAYLAND_INFO="''${CIV3R_WAYLAND_INFO:-${pkgs.wayland-utils}/bin/wayland-info}"
              ''}
              exec bash ./tools/play "$@"
            ''}";
          };
        }
        // pkgs.lib.optionalAttrs linux {
          build-linux = mkBuildApp "Build the Linux single-process Civ3Renderer bundle" "linux" "";

          build-linux-deb = {
            type = "app";
            meta.description = "Package the compiled Linux Civ3Renderer bundle into a Debian .deb package";
            program = "${pkgs.writeShellScript "civ3r-build-linux-deb" ''
              set -euo pipefail
              export PATH="${pkgs.lib.makeBinPath debTools}:$PATH"
              exec bash ./tools/build-linux-deb "$@"
            ''}";
          };

          install-wsl = {
            type = "app";
            meta.description = "Copy and install a Windows Civ3Renderer build out of WSL into Windows";
            program = "${pkgs.writeShellScript "civ3r-install-wsl" ''
              set -euo pipefail
              export PATH="${pkgs.lib.makeBinPath playTools}:$PATH"
              exec bash ./tools/install-windows-wsl "$@"
            ''}";
          };
        }
        // pkgs.lib.optionalAttrs darwin {
          build-macos = mkBuildApp "Build the macOS single-process Civ3Renderer bundle" "macos" "";
        });
    };
}
