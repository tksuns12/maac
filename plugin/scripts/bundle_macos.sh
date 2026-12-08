#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <version> <bundled-dir> <output-dir>" >&2
  exit 2
fi

version="$1"
bundled_dir="$2"
out_dir="$3"

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
archive_name="maac-plugins-v${version}-aarch64-apple-darwin"
stage_dir="${out_dir}/${archive_name}"

rm -rf "$stage_dir"
mkdir -p "$stage_dir/CLAP" "$stage_dir/VST3" "$stage_dir/AUv2"

bundles=(
  "CLAP|MaaC Arranger.clap"
  "CLAP|MaaC Listen.clap"
  "VST3|MaaC Arranger.vst3"
  "VST3|MaaC Listen.vst3"
  "AUv2|MaaC Arranger.component"
  "AUv2|MaaC Listen.component"
)

staged_paths=()
for entry in "${bundles[@]}"; do
  sub="${entry%%|*}"
  name="${entry#*|}"
  src="${bundled_dir}/${name}"
  if [ ! -d "$src" ]; then
    echo "Missing plugin bundle: $src" >&2
    exit 1
  fi
  dst="${stage_dir}/${sub}/${name}"
  cp -R "$src" "$dst"
  staged_paths+=("$dst")
done

# Sign all 6 bundles: Developer ID with hardened runtime + timestamp if configured,
# otherwise clean ad-hoc signature so Apple Silicon DAWs load immediately.
sign_identity="${APPLE_SIGNING_IDENTITY:-}"
for bundle in "${staged_paths[@]}"; do
  if [ -n "$sign_identity" ]; then
    echo "Signing (Developer ID): $bundle"
    codesign --force --deep --options runtime --timestamp --sign "$sign_identity" "$bundle"
  else
    echo "Signing (ad-hoc): $bundle"
    codesign --force --deep --sign - "$bundle"
  fi
  codesign --verify --deep --strict "$bundle"
done

# Optional Apple notarization + stapling when Developer ID and notary credentials are present.
if [ -n "$sign_identity" ] && { [ -n "${APPLE_NOTARY_PROFILE:-}" ] || { [ -n "${APPLE_NOTARY_KEY_ID:-}" ] && [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ] && [ -n "${APPLE_NOTARY_KEY_PATH:-}" ]; }; }; then
  notary_zip="$(mktemp -t maac-plugins-notary).zip"
  trap 'rm -f "$notary_zip"' EXIT
  ditto -c -k --keepParent "$stage_dir" "$notary_zip"
  if [ -n "${APPLE_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$notary_zip" --keychain-profile "$APPLE_NOTARY_PROFILE" --wait
  else
    xcrun notarytool submit "$notary_zip" \
      --key "$APPLE_NOTARY_KEY_PATH" \
      --key-id "$APPLE_NOTARY_KEY_ID" \
      --issuer "$APPLE_NOTARY_ISSUER_ID" \
      --wait
  fi
  for bundle in "${staged_paths[@]}"; do
    xcrun stapler staple "$bundle" || true
  done
fi

# One-click macOS user installer included in the release archive.
cat > "${stage_dir}/Install-macOS.command" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
clap_dir="$HOME/Library/Audio/Plug-Ins/CLAP"
vst3_dir="$HOME/Library/Audio/Plug-Ins/VST3"
au_dir="$HOME/Library/Audio/Plug-Ins/Components"

mkdir -p "$clap_dir" "$vst3_dir" "$au_dir"

install_bundle() {
  local src="$1"
  local dst_dir="$2"
  local name
  name="$(basename "$src")"
  local dst="${dst_dir}/${name}"
  rm -rf "$dst"
  cp -R "$src" "$dst"
  xattr -dr com.apple.quarantine "$dst" 2>/dev/null || true
  echo "Installed: $dst"
}

for b in "$here/CLAP/"*.clap; do [ -d "$b" ] && install_bundle "$b" "$clap_dir"; done
for b in "$here/VST3/"*.vst3; do [ -d "$b" ] && install_bundle "$b" "$vst3_dir"; done
for b in "$here/AUv2/"*.component; do [ -d "$b" ] && install_bundle "$b" "$au_dir"; done

killall -9 AudioComponentRegistrar 2>/dev/null || true
echo ""
echo "MaaC Arranger and MaaC Listen installed (CLAP, VST3, AUv2)."
echo "Restart your DAW (REAPER, Logic Pro, Ableton Live, FL Studio, Cubase, Bitwig) to rescan."
EOF
chmod +x "${stage_dir}/Install-macOS.command"

cp "${repo_root}/docs/plugins.md" "${stage_dir}/README.md" 2>/dev/null || cp "${repo_root}/README.md" "${stage_dir}/README.md"
cp "${repo_root}/LICENSE" "${repo_root}/NOTICE" "${repo_root}/CHANGELOG.md" "${stage_dir}/"

mkdir -p "$out_dir"
tar -C "$out_dir" -czf "${out_dir}/${archive_name}.tar.gz" "$archive_name"
(
  cd "$out_dir"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${archive_name}.tar.gz" > "${archive_name}.tar.gz.sha256"
  else
    shasum -a 256 "${archive_name}.tar.gz" > "${archive_name}.tar.gz.sha256"
  fi
)

echo "Bundled ${out_dir}/${archive_name}.tar.gz"
