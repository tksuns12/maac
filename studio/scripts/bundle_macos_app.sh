#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <version> <binary-path> <output-dir>" >&2
  exit 2
fi

version="$1"
bin_path="$2"
out_dir="$3"

if [ ! -x "$bin_path" ]; then
  echo "Studio binary not found or not executable: $bin_path" >&2
  exit 1
fi

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
archive_name="maac-studio-v${version}-aarch64-apple-darwin"
stage_dir="${out_dir}/${archive_name}"
app_dir="${stage_dir}/MaaC Studio.app"

rm -rf "$stage_dir"
mkdir -p "${app_dir}/Contents/MacOS" "${app_dir}/Contents/Resources"

cp "$bin_path" "${app_dir}/Contents/MacOS/maac-studio"
chmod +x "${app_dir}/Contents/MacOS/maac-studio"
cp "${repo_root}/studio/assets/maac-studio.icns" "${app_dir}/Contents/Resources/maac-studio.icns"

cat > "${app_dir}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>MaaC Studio</string>
  <key>CFBundleExecutable</key>
  <string>maac-studio</string>
  <key>CFBundleIconFile</key>
  <string>maac-studio</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.tksuns12.maac-studio</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>MaaC Studio</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeExtensions</key>
      <array>
        <string>maac</string>
      </array>
      <key>CFBundleTypeName</key>
      <string>MaaC Score</string>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
    </dict>
  </array>
</dict>
</plist>
EOF

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "${app_dir}/Contents/Info.plist"
fi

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
