#!/usr/bin/env zsh
# Thin macOS entrypoint delegating to tools/setup.sh (which launches the shared
# Rust civ3r-setup TUI).
set -euo pipefail
SCRIPT_DIR="${0:A:h}"
if [[ -f "${SCRIPT_DIR}/../setup.sh" ]]; then
  exec bash "${SCRIPT_DIR}/../setup.sh" "$@"
fi
tmp_script="$(mktemp /tmp/civ3r-setup.XXXXXX.sh)"
trap 'rm -f "$tmp_script"' EXIT
curl -fsSL "https://raw.githubusercontent.com/sirati/Civ3Renderer/master/tools/setup.sh" -o "$tmp_script"
exec bash "$tmp_script" "$@"
