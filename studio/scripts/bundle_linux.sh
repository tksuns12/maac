#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "Usage: $0 <version> <target-triple> <binary-path> <output-dir>" >&2
  exit 2
fi

version="$1"
target="$2"
bin_path="$3"
out_dir="$4"

if [ ! -x "$bin_path" ]; then
  echo "Studio binary not found or not executable: $bin_path" >&2
  exit 1
fi

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
archive_name="maac-studio-v${version}-${target}"
stage_dir="${out_dir}/${archive_name}"

rm -rf "$stage_dir"
mkdir -p "$stage_dir"

cp "$bin_path" "${stage_dir}/maac-studio"
chmod +x "${stage_dir}/maac-studio"
cp "${repo_root}/studio/assets/maac-studio.png" "${stage_dir}/maac-studio.png"

cat > "${stage_dir}/maac-studio.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=MaaC Studio
Comment=Companion native Rust studio GUI for MaaC (Music as a Code)
Exec=maac-studio %f
Icon=maac-studio
Terminal=false
Categories=AudioVideo;Audio;Music;
MimeType=text/plain;
EOF

cp "${repo_root}/studio/README.md" "${stage_dir}/README.md"
cp "${repo_root}/LICENSE" "${repo_root}/NOTICE" "${repo_root}/CHANGELOG.md" "${stage_dir}/"
cp -R "${repo_root}/examples" "${repo_root}/schemas" "${stage_dir}/"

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
