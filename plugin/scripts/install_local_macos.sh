#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
bundled="${repo_root}/plugin/target/bundled"

clap_dir="$HOME/Library/Audio/Plug-Ins/CLAP"
vst3_dir="$HOME/Library/Audio/Plug-Ins/VST3"
au_dir="$HOME/Library/Audio/Plug-Ins/Components"
mkdir -p "$clap_dir" "$vst3_dir" "$au_dir"

install_one() {
  local src="$1"
  local dst_dir="$2"
  local name
  name="$(basename "$src")"
  if [ ! -d "$src" ]; then
    echo "Skipping missing bundle: $src" >&2
    return 0
  fi
  rm -rf "${dst_dir}/${name}"
  cp -R "$src" "${dst_dir}/${name}"
  echo "Installed: ${dst_dir}/${name}"
}

install_one "${bundled}/MaaC Arranger.clap" "$clap_dir"
install_one "${bundled}/MaaC Listen.clap" "$clap_dir"
install_one "${bundled}/MaaC Arranger.vst3" "$vst3_dir"
install_one "${bundled}/MaaC Listen.vst3" "$vst3_dir"
install_one "${bundled}/MaaC Arranger.component" "$au_dir"
install_one "${bundled}/MaaC Listen.component" "$au_dir"

killall -9 AudioComponentRegistrar 2>/dev/null || true

if command -v auval >/dev/null 2>&1; then
  echo "Validating AUv2 components with Apple auval..."
  auval -a >/dev/null 2>&1 || true
  auval -v aumu MArg MaaC
  auval -v aufx MLst MaaC
fi
