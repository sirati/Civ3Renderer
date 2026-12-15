#!/usr/bin/env bash
# Thin Linux & macOS setup bootstrapper for Civ3Renderer.
#
# Explains what it will do, links to the manual Nix guide, asks about admin
# privileges and container vs native Nix mode, launches the shared Rust TUI
# (civ3r-setup) inside the chosen environment, and applies host-side actions
# emitted by the TUI (copying artifacts out, installing a Linux .deb, or
# removing the build container/volume).
set -euo pipefail

MANUAL_GUIDE_URL="https://github.com/sirati/Civ3Renderer/blob/master/docs/nix-setup.md"
REPO_URL="https://github.com/sirati/Civ3Renderer.git"
FLAKE_REF="github:sirati/Civ3Renderer"
BRANCH="master"
REPO_DIR="${HOME}/Civ3Renderer"
CONTAINER_NAME="civ3r-nix-builder"
DOCKER_VOLUME="civ3r-nix-work"
HOST_OS="linux"
[ "$(uname -s)" = "Darwin" ] && HOST_OS="macos"

MODE="auto"            # auto | docker | native
TARGET="auto"          # auto | linux | macos | windows
PACKAGE_FORMAT="auto"  # auto | bundle | deb
OUT_DIR=""
JOBS=""
INSTALL_DEB=0
YES=0
NO_TUI=0
DRY_RUN=0

detect_cpus() {
  if command -v nproc >/dev/null 2>&1; then nproc
  elif command -v sysctl >/dev/null 2>&1; then sysctl -n hw.ncpu
  else echo 4
  fi
}

usage() {
  cat <<'EOF'
Usage: setup.sh [options]

Guided setup bootstrapper for Linux and macOS. Boots a nixos/nix container (or
native Nix) and hands off to the shared Rust TUI (civ3r-setup).

Options:
  --mode docker|native       Use a nixos/nix container or native Nix
  --target linux|macos|windows  Build variant (default: current OS or windows in macOS container)
  --format bundle|deb        Linux output format: bundle (dist/linux) or Debian .deb
  --out DIR                  Host directory to copy compiled artifacts into (default: ./dist)
  --repo-dir DIR             Checkout directory for native Nix builds (default: ~/Civ3Renderer)
  --branch NAME              Git branch to build (default: master)
  --jobs N                   Restrict Nix, Cargo, and the TUI build to N CPU cores/jobs
  --yes                      Skip interactive prompts
  --no-tui                   Pass --no-tui to civ3r-setup
  --dry-run                  Preview every step without modifying system or building
  -h, --help                 Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --mode) MODE="${2:?--mode requires docker or native}"; shift ;;
    --mode=*) MODE="${1#--mode=}" ;;
    --target) TARGET="${2:?--target requires linux, macos, or windows}"; shift ;;
    --target=*) TARGET="${1#--target=}" ;;
    --format) PACKAGE_FORMAT="${2:?--format requires bundle or deb}"; shift ;;
    --format=*) PACKAGE_FORMAT="${1#--format=}" ;;
    --out) OUT_DIR="${2:?--out requires a path}"; shift ;;
    --out=*) OUT_DIR="${1#--out=}" ;;
    --repo-dir) REPO_DIR="${2:?--repo-dir requires a path}"; shift ;;
    --repo-dir=*) REPO_DIR="${1#--repo-dir=}" ;;
    --branch) BRANCH="${2:?--branch requires a name}"; shift ;;
    --branch=*) BRANCH="${1#--branch=}" ;;
    --jobs) JOBS="${2:?--jobs requires a positive integer}"; shift ;;
    --jobs=*) JOBS="${1#--jobs=}" ;;
    --yes|-y) YES=1 ;;
    --no-tui) NO_TUI=1 ;;
    --dry-run) DRY_RUN=1 ;;
    *) echo "setup.sh: unknown option '$1' (see --help)" >&2; exit 1 ;;
  esac
  shift
done

CTR_BIN=""
detect_container() {
  if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
    CTR_BIN="docker"; return 0
  fi
  if command -v podman >/dev/null 2>&1 && podman info >/dev/null 2>&1; then
    CTR_BIN="podman"; return 0
  fi
  CTR_BIN=""; return 1
}

detect_nix() {
  if command -v nix >/dev/null 2>&1; then return 0; fi
  for prof in /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh "$HOME/.nix-profile/etc/profile.d/nix.sh"; do
    if [ -r "$prof" ]; then
      # shellcheck disable=SC1090
      . "$prof"
      command -v nix >/dev/null 2>&1 && return 0
    fi
  done
  return 1
}

ask_yn() {
  local prompt="$1" def="${2:-y}" ans=""
  local hint="[Y/n]"
  [ "$def" = "n" ] && hint="[y/N]"
  printf '%s %s ' "$prompt" "$hint"
  read -r ans || ans=""
  ans=$(printf '%s' "$ans" | tr '[:upper:]' '[:lower:]')
  if [ -z "$ans" ]; then [ "$def" = "y" ]; return; fi
  [ "$ans" = "y" ] || [ "$ans" = "yes" ]
}

cat <<EOF

==============================================================================
  Civ3Renderer - Guided Setup (${HOST_OS})
==============================================================================

What this script will do:
  1. Ask whether you have administrator privileges and whether you prefer a
     rootless container (nixos/nix via Docker/Podman) or native Nix.
  2. Start the build environment and launch the shared Rust progress TUI
     (civ3r-setup), which clones ${REPO_URL} and compiles the default
     no-jgl.dll single-process build.
  3. Copy the compiled bundle (or Linux .deb package) out to your host,
     optionally install it, report build disk usage, and keep or delete the
     container according to your choice inside the TUI.

Prefer to follow the manual step-by-step commands instead?
  ${MANUAL_GUIDE_URL}

EOF

HAS_NIX=0
HAS_CTR=0
detect_nix && HAS_NIX=1 || true
detect_container && HAS_CTR=1 || true
HAS_ADMIN=1

if [ "$YES" = 0 ] && [ -t 0 ]; then
  if ask_yn "1. Do you have administrator (sudo) privileges on this machine?" y; then
    HAS_ADMIN=1
  else
    HAS_ADMIN=0
  fi

  if [ "$MODE" = "auto" ]; then
    nix_tag="will install Nix"
    [ "$HAS_NIX" = 1 ] && nix_tag="Nix already installed"
    ctr_tag="no running Docker/Podman detected"
    [ "$HAS_CTR" = 1 ] && ctr_tag="${CTR_BIN} running"

    if [ "$HAS_ADMIN" = 1 ]; then
      echo ""
      echo "2. Do you want a rootless container or a root-required native Nix install?"
      if [ "$HOST_OS" = "macos" ]; then
        echo "  [1] Rootless container  (nixos/nix via Docker/Podman; ${ctr_tag}; Windows cross-builds; easy cleanup)"
        echo "  [2] Native Nix          (${nix_tag}; supports native macOS Metal AND Windows builds)"
        def_mode="2"
      else
        echo "  [1] Rootless container  (nixos/nix via Docker/Podman; ${ctr_tag}; easiest cleanup)"
        echo "  [2] Native Nix          (${nix_tag}; builds directly on this host)"
        def_mode="1"
        [ "$HAS_CTR" = 0 ] && [ "$HAS_NIX" = 1 ] && def_mode="2"
      fi
      while true; do
        printf 'Select mode [1/2] (default: %s): ' "$def_mode"
        read -r pick || pick=""
        [ -z "$pick" ] && pick="$def_mode"
        case "$pick" in
          1) MODE="docker"; break ;;
          2) MODE="native"; break ;;
          *) echo "Enter 1 or 2." ;;
        esac
      done
    else
      echo ""
      if [ "$HAS_CTR" = 1 ]; then
        echo "Using rootless container (${CTR_BIN}) with no admin privileges needed."
        MODE="docker"
      elif [ "$HAS_NIX" = 1 ]; then
        echo "Nix is already installed; continuing in native mode without admin."
        MODE="native"
      else
        echo "Neither Nix nor a running Docker/Podman daemon was detected." >&2
        echo "See rootless options (such as nix-portable + BubbleWrap) in ${MANUAL_GUIDE_URL}" >&2
        exit 1
      fi
    fi
  fi

  if [ "$TARGET" = "auto" ]; then
    if [ "$HOST_OS" = "macos" ] && [ "$MODE" = "docker" ]; then
      TARGET="windows"
      echo ""
      echo "Note: Linux containers on macOS compile the Windows bundle (native macOS Metal builds require native Nix)."
    elif [ "$HOST_OS" = "macos" ]; then
      echo ""
      echo "Select build target:"
      echo "  [1] macOS (native Apple Silicon / Intel Metal bundle)"
      echo "  [2] Windows (cross-compiled bundle for SSH deploy)"
      while true; do
        printf 'Select target [1/2] (default: 1): '
        read -r tp || tp=""
        [ -z "$tp" ] && tp="1"
        case "$tp" in
          1) TARGET="macos"; break ;;
          2) TARGET="windows"; break ;;
          *) echo "Enter 1 or 2." ;;
        esac
      done
    else
      echo ""
      echo "Select build target:"
      echo "  [1] Linux (x86_64 Wayland + Vulkan)"
      echo "  [2] Windows (cross-compiled bundle for SSH deploy)"
      while true; do
        printf 'Select target [1/2] (default: 1): '
        read -r tp || tp=""
        [ -z "$tp" ] && tp="1"
        case "$tp" in
          1) TARGET="linux"; break ;;
          2) TARGET="windows"; break ;;
          *) echo "Enter 1 or 2." ;;
        esac
      done
    fi
  fi

  if [ "$TARGET" = "linux" ] && [ "$PACKAGE_FORMAT" = "auto" ]; then
    if command -v dpkg >/dev/null 2>&1; then
      echo ""
      echo "Select Linux output format:"
      echo "  [1] Debian .deb package (installs /usr/bin/civ3renderer + app menu entry)"
      echo "  [2] Portable folder bundle (dist/linux/)"
      while true; do
        printf 'Select format [1/2] (default: 1): '
        read -r fp || fp=""
        [ -z "$fp" ] && fp="1"
        case "$fp" in
          1) PACKAGE_FORMAT="deb"; break ;;
          2) PACKAGE_FORMAT="bundle"; break ;;
          *) echo "Enter 1 or 2." ;;
        esac
      done
      if [ "$PACKAGE_FORMAT" = "deb" ] && [ "$HAS_ADMIN" = 1 ]; then
        ask_yn "Install the built .deb package with sudo apt/dpkg when finished?" y && INSTALL_DEB=1 || INSTALL_DEB=0
      fi
    else
      PACKAGE_FORMAT="bundle"
    fi
  fi

  echo ""
  # Kick off background Nix prefetch & eval while asking CPU cores & confirmation
  PREFETCH_PID=""
  PREFETCH_FILE=""
  if [ "$DRY_RUN" = 0 ] && [ "$MODE" = "native" ] && [ "$HAS_NIX" = 1 ]; then
    PREFETCH_FILE=$(mktemp)
    echo "(Prefetching Nix dependencies and evaluating flake in the background...)"
    (
      sys=$(nix --extra-experimental-features 'nix-command flakes' eval --impure --raw --expr 'builtins.currentSystem' 2>/dev/null || true)
      if [ -n "$sys" ]; then
        prog=$(nix --extra-experimental-features 'nix-command flakes' eval --raw "${FLAKE_REF}/${BRANCH}#apps.${sys}.build-${TARGET}.program" 2>/dev/null || true)
        [ -n "$prog" ] && printf '%s\n' "$prog" > "$PREFETCH_FILE"
        nix --extra-experimental-features 'nix-command flakes' build --no-link "${FLAKE_REF}/${BRANCH}#setup-tui" >/dev/null 2>&1 || true
      fi
    ) &
    PREFETCH_PID=$!
  fi

  if [ -z "$JOBS" ]; then
    TOTAL_CPUS=$(detect_cpus)
    DEF_JOBS=$(( TOTAL_CPUS > 2 ? TOTAL_CPUS - 2 : TOTAL_CPUS ))
    while true; do
      printf 'How many CPU cores/jobs should compilation use? [1-%s] (default: %s): ' "$TOTAL_CPUS" "$DEF_JOBS"
      read -r jp || jp=""
      [ -z "$jp" ] && jp="$DEF_JOBS"
      if [[ "$jp" =~ ^[0-9]+$ ]] && [ "$jp" -ge 1 ] && [ "$jp" -le "$TOTAL_CPUS" ]; then
        JOBS="$jp"; break
      fi
      echo "Enter an integer between 1 and ${TOTAL_CPUS}."
    done
  fi

  echo ""
  if ! ask_yn "Proceed with ${TARGET} build using ${MODE} mode (${JOBS} core(s))?" y; then
    [ -n "${PREFETCH_PID:-}" ] && kill "$PREFETCH_PID" 2>/dev/null || true
    [ -n "${PREFETCH_FILE:-}" ] && find "$PREFETCH_FILE" -maxdepth 0 -delete 2>/dev/null || true
    echo "Cancelled. Manual instructions: ${MANUAL_GUIDE_URL}"
    exit 0
  fi
else
  [ "$MODE" = "auto" ] && MODE=$( [ "$HAS_CTR" = 1 ] && [ "$HOST_OS" = "linux" ] && echo "docker" || echo "native" )
  if [ "$TARGET" = "auto" ]; then
    if [ "$HOST_OS" = "macos" ] && [ "$MODE" = "docker" ]; then
      TARGET="windows"
    else
      TARGET="$HOST_OS"
    fi
  fi
  [ "$PACKAGE_FORMAT" = "auto" ] && PACKAGE_FORMAT="bundle"
  [ -z "$JOBS" ] && JOBS=$(detect_cpus)
fi

[ "$PACKAGE_FORMAT" = "auto" ] && PACKAGE_FORMAT="bundle"
[ -z "$JOBS" ] && JOBS=$(detect_cpus)
OUT_DIR=${OUT_DIR:-"$PWD/dist"}

SAVED_BUILD_PROG=""
if [ -n "${PREFETCH_PID:-}" ]; then
  wait "$PREFETCH_PID" 2>/dev/null || true
  if [ -n "${PREFETCH_FILE:-}" ] && [ -s "$PREFETCH_FILE" ]; then
    SAVED_BUILD_PROG=$(cat "$PREFETCH_FILE")
  fi
  [ -n "${PREFETCH_FILE:-}" ] && find "$PREFETCH_FILE" -maxdepth 0 -delete 2>/dev/null || true
fi

tui_args=(
  --host-os "$HOST_OS"
  --backend "$MODE"
  --target "$TARGET"
  --package-format "$PACKAGE_FORMAT"
  --repo-url "$REPO_URL"
  --branch "$BRANCH"
  --jobs "$JOBS"
)
[ -n "$SAVED_BUILD_PROG" ] && tui_args+=(--saved-build-prog "$SAVED_BUILD_PROG")
[ "$YES" = 1 ] && tui_args+=(--yes)
[ "$NO_TUI" = 1 ] && tui_args+=(--no-tui)
[ "$DRY_RUN" = 1 ] && tui_args+=(--dry-run)

ACTION_FILE=""
if [ "$MODE" = "docker" ]; then
  if [ "$DRY_RUN" = 0 ]; then
    detect_container || {
      echo "No running Docker or Podman daemon found. Start Docker/Podman or re-run with --mode native." >&2
      exit 1
    }
    echo "==> Preparing nixos/nix container (${CTR_BIN})..."
    "$CTR_BIN" pull nixos/nix:latest
    "$CTR_BIN" volume create "$DOCKER_VOLUME" >/dev/null
    if ! "$CTR_BIN" container inspect "$CONTAINER_NAME" >/dev/null 2>&1; then
      "$CTR_BIN" run -d --name "$CONTAINER_NAME" -v "${DOCKER_VOLUME}:/work" nixos/nix:latest sleep infinity >/dev/null
    elif [ "$("$CTR_BIN" container inspect -f '{{.State.Running}}' "$CONTAINER_NAME")" != "true" ]; then
      "$CTR_BIN" start "$CONTAINER_NAME" >/dev/null
    fi
    "$CTR_BIN" exec "$CONTAINER_NAME" sh -c \
      'mkdir -p /etc/nix /work/home /work/cargo /work/rustup && grep -q experimental-features /etc/nix/nix.conf 2>/dev/null || printf "experimental-features = nix-command flakes\nsandbox = false\n" >> /etc/nix/nix.conf'
    tty_flags=(-i)
    [ -t 0 ] && [ -t 1 ] && tty_flags=(-it)
    "$CTR_BIN" exec "${tty_flags[@]}" \
      -e HOME=/work/home -e CARGO_HOME=/work/cargo -e RUSTUP_HOME=/work/rustup -e CARGO_BUILD_JOBS="$JOBS" \
      "$CONTAINER_NAME" \
      nix --extra-experimental-features 'nix-command flakes' --option sandbox false \
      --max-jobs "$JOBS" --cores "$JOBS" \
      run "${FLAKE_REF}/${BRANCH}#setup-tui" -- \
      "${tui_args[@]}" \
      --repo-dir /work/Civ3Renderer \
      --action-file /work/.civ3r-actions \
      --log-file /work/civ3r-setup.log

    tmp_act=$(mktemp)
    trap 'find "$tmp_act" -maxdepth 0 -delete 2>/dev/null || true' EXIT
    if "$CTR_BIN" cp "${CONTAINER_NAME}:/work/.civ3r-actions" "$tmp_act" 2>/dev/null; then
      ACTION_FILE="$tmp_act"
    fi
  else
    echo "[dry-run] Would launch nixos/nix container '${CONTAINER_NAME}' and run civ3r-setup (${tui_args[*]})."
  fi
else
  if [ "$DRY_RUN" = 0 ]; then
    if [ "$HOST_OS" = "macos" ] && ! xcode-select -p >/dev/null 2>&1; then
      xcode-select --install || true
      echo "Finish installing Apple Command Line Tools, then re-run this script." >&2
      exit 1
    fi
    if ! detect_nix; then
      echo "==> Installing Nix (Determinate Nix Installer, enables flakes automatically)..."
      curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
      detect_nix || { echo "Open a new terminal so 'nix' is on PATH and re-run this script." >&2; exit 1; }
    fi
    tmp_act=$(mktemp)
    trap 'find "$tmp_act" -maxdepth 0 -delete 2>/dev/null || true' EXIT
    CARGO_BUILD_JOBS="$JOBS" nix --extra-experimental-features 'nix-command flakes' \
      --max-jobs "$JOBS" --cores "$JOBS" \
      run "${FLAKE_REF}/${BRANCH}#setup-tui" -- \
      "${tui_args[@]}" \
      --repo-dir "$REPO_DIR" \
      --action-file "$tmp_act" \
      --log-file "${HOME}/.cache/civ3r-setup.log"
    ACTION_FILE="$tmp_act"
  else
    echo "[dry-run] Would run native nix run ${FLAKE_REF}/${BRANCH}#setup-tui -- ${tui_args[*]}"
  fi
fi

# Execute host-side actions emitted by civ3r-setup
ARTIFACT_PATH=""
ARTIFACT_KIND=""
DELETE_ENV="0"
if [ -n "$ACTION_FILE" ] && [ -f "$ACTION_FILE" ]; then
  while IFS='=' read -r k v; do
    case "$k" in
      ARTIFACT_PATH) ARTIFACT_PATH="$v" ;;
      ARTIFACT_KIND) ARTIFACT_KIND="$v" ;;
      DELETE_ENV) DELETE_ENV="$v" ;;
    esac
  done < "$ACTION_FILE"
fi

HOST_ARTIFACT="$ARTIFACT_PATH"
if [ "$MODE" = "docker" ] && [ "$DRY_RUN" = 0 ] && [ -n "$ARTIFACT_PATH" ]; then
  mkdir -p "$OUT_DIR"
  if [ "$ARTIFACT_KIND" = "linux-deb" ]; then
    deb_name=$(basename "$ARTIFACT_PATH")
    "$CTR_BIN" cp "${CONTAINER_NAME}:${ARTIFACT_PATH}" "${OUT_DIR}/${deb_name}"
    HOST_ARTIFACT="${OUT_DIR}/${deb_name}"
  else
    sub=$(basename "$ARTIFACT_PATH")
    mkdir -p "${OUT_DIR}/${sub}"
    "$CTR_BIN" cp "${CONTAINER_NAME}:${ARTIFACT_PATH}/." "${OUT_DIR}/${sub}/"
    HOST_ARTIFACT="${OUT_DIR}/${sub}"
  fi
  echo "Copied output to host: ${HOST_ARTIFACT}"
fi

if [ "$ARTIFACT_KIND" = "linux-deb" ] && [ "$DRY_RUN" = 0 ] && [ -f "$HOST_ARTIFACT" ]; then
  if [ "$INSTALL_DEB" = 1 ]; then
    echo "==> Installing ${HOST_ARTIFACT}..."
    if command -v apt-get >/dev/null 2>&1; then
      sudo apt-get install -y "$HOST_ARTIFACT"
    else
      sudo dpkg -i "$HOST_ARTIFACT"
    fi
    echo "Installed! Start Civilization III with: civ3renderer \"/path/to/Civilization III Complete\""
  else
    echo "Install the Debian package with: sudo apt install \"${HOST_ARTIFACT}\""
  fi
fi

if [ "$MODE" = "docker" ] && [ "$DRY_RUN" = 0 ] && [ "$DELETE_ENV" = "1" ]; then
  echo "==> Removing container '${CONTAINER_NAME}' and volume '${DOCKER_VOLUME}' as requested..."
  "$CTR_BIN" rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
  "$CTR_BIN" volume rm "$DOCKER_VOLUME" >/dev/null 2>&1 || true
  echo "Build container and volume deleted."
fi
