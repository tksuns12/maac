#!/bin/sh
# MaaC CLI installer for macOS (Apple silicon) and Linux (x86_64 / arm64).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/tksuns12/maac/main/install.sh | sh
# Optional env vars:
#   MAAC_VERSION=v0.12.0       Install a specific release tag (default: latest)
#   MAAC_INSTALL_DIR=/usr/local/bin  Install destination (default: ~/.local/bin)
set -eu

REPO="tksuns12/maac"
INSTALL_DIR="${MAAC_INSTALL_DIR:-$HOME/.local/bin}"

say() {
  printf '%s\n' "$*"
}

err() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    err "required command not found: $1"
  fi
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64) printf '%s' "aarch64-apple-darwin" ;;
        x86_64)
          err "prebuilt macOS x86_64 binaries are not published; install via 'cargo install maac --locked'"
          ;;
        *) err "unsupported macOS architecture: $arch" ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64|amd64) printf '%s' "x86_64-unknown-linux-gnu" ;;
        aarch64|arm64) printf '%s' "aarch64-unknown-linux-gnu" ;;
        *) err "unsupported Linux architecture: $arch" ;;
      esac
      ;;
    *)
      err "unsupported OS '$os'; download Windows archives at https://github.com/${REPO}/releases/latest or run 'cargo install maac --locked'"
      ;;
  esac
}

resolve_tag() {
  if [ -n "${MAAC_VERSION:-}" ]; then
    case "$MAAC_VERSION" in
      v*) printf '%s' "$MAAC_VERSION" ;;
      *) printf 'v%s' "$MAAC_VERSION" ;;
    esac
    return
  fi
  api_url="https://api.github.com/repos/${REPO}/releases/latest"
  tag="$(curl -fsSL "$api_url" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  if [ -z "$tag" ]; then
    err "could not resolve latest release tag from $api_url (set MAAC_VERSION=vX.Y.Z to pin)"
  fi
  printf '%s' "$tag"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    err "neither sha256sum nor shasum found to verify download integrity"
  fi
}

need_cmd curl
need_cmd tar
need_cmd awk
need_cmd sed

target="$(detect_target)"
tag="$(resolve_tag)"
name="maac-${tag}-${target}"
archive="${name}.tar.gz"
checksum="${archive}.sha256"
base_url="https://github.com/${REPO}/releases/download/${tag}"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

say "Installing maac ${tag} (${target})..."
curl -fsSL "${base_url}/${archive}" -o "${tmp}/${archive}"
curl -fsSL "${base_url}/${checksum}" -o "${tmp}/${checksum}"

expected="$(awk '{print $1}' "${tmp}/${checksum}")"
actual="$(sha256_of "${tmp}/${archive}")"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  err "SHA-256 checksum mismatch for ${archive} (expected ${expected:-empty}, got ${actual})"
fi

tar -xzf "${tmp}/${archive}" -C "$tmp"
if [ ! -f "${tmp}/${name}/maac" ]; then
  err "expected binary ${name}/maac not found in archive"
fi

mkdir -p "$INSTALL_DIR"
stage="${INSTALL_DIR}/maac.tmp.$$"
cp "${tmp}/${name}/maac" "$stage"
chmod 755 "$stage"
mv -f "$stage" "${INSTALL_DIR}/maac"

if [ "$(uname -s)" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
  xattr -d com.apple.quarantine "${INSTALL_DIR}/maac" 2>/dev/null || true
fi

installed_ver="$("${INSTALL_DIR}/maac" --version)"
say "Installed ${installed_ver} -> ${INSTALL_DIR}/maac"

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    say ""
    say "Add ${INSTALL_DIR} to your PATH:"
    say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac

say ""
say "Next steps:"
say "  # Add the MaaC agent skill (Claude Code, Cursor, Codex, Antigravity):"
say "  npx skills add ${REPO}"
say "  # Render a seamless looping game BGM WAV:"
say "  maac build song.maac --loop-wrap --profile song -o bgm.wav"
