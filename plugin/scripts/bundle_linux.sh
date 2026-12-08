#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "Usage: $0 <version> <target> <bundled-dir> <output-dir>" >&2
  exit 2
fi

version="$1"
target="$2"
bundled_dir="$3"
out_dir="$4"

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
archive_name="maac-plugins-v${version}-${target}"
stage_dir="${out_dir}/${archive_name}"

rm -rf "$stage_dir"
mkdir -p "$stage_dir/CLAP" "$stage_dir/VST3"

for name in "MaaC Arranger.clap" "MaaC Listen.clap"; do
  src="${bundled_dir}/${name}"
  if [ ! -e "$src" ]; then
    echo "Missing CLAP bundle: $src" >&2
    exit 1
  fi
  cp -R "$src" "${stage_dir}/CLAP/${name}"
done

for name in "MaaC Arranger.vst3" "MaaC Listen.vst3"; do
  src="${bundled_dir}/${name}"
  if [ ! -e "$src" ]; then
    echo "Missing VST3 bundle: $src" >&2
    exit 1
  fi
  cp -R "$src" "${stage_dir}/VST3/${name}"
done

cat > "${stage_dir}/install-linux.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$HOME/.clap" "$HOME/.vst3"

for f in "$here/CLAP/"*.clap; do
  [ -e "$f" ] || continue
  rm -rf "$HOME/.clap/$(basename "$f")"
  cp -R "$f" "$HOME/.clap/"
  echo "Installed: $HOME/.clap/$(basename "$f")"
done

for f in "$here/VST3/"*.vst3; do
  [ -e "$f" ] || continue
  rm -rf "$HOME/.vst3/$(basename "$f")"
  cp -R "$f" "$HOME/.vst3/"
  echo "Installed: $HOME/.vst3/$(basename "$f")"
done

echo "Done. Rescan CLAP/VST3 plugins in your DAW."
EOF
chmod +x "${stage_dir}/install-linux.sh"

cp "${repo_root}/docs/plugins.md" "${stage_dir}/README.md" 2>/dev/null || cp "${repo_root}/README.md" "${stage_dir}/README.md"
cp "${repo_root}/LICENSE" "${repo_root}/NOTICE" "${repo_root}/CHANGELOG.md" "${stage_dir}/"

mkdir -p "$out_dir"
tar -C "$out_dir" -czf "${out_dir}/${archive_name}.tar.gz" "$archive_name"
(
  cd "$out_dir"
  sha256sum "${archive_name}.tar.gz" > "${archive_name}.tar.gz.sha256"
)

echo "Bundled ${out_dir}/${archive_name}.tar.gz"
