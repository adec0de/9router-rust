#!/bin/sh
# Installer 9router-rust — satu perintah:
#   curl -fsSL https://raw.githubusercontent.com/adec0de/9router-rust/main/install.sh | sh
#
# Mengunduh binary rilis terbaru untuk arsitektur mesin ini (Linux aarch64 / x86_64-musl),
# memverifikasi checksum bila tersedia, dan memasangnya ke ~/.local/bin.
# Bila binary yang cocok tidak tersedia, otomatis build dari source dengan Cargo.
set -eu

REPO="adec0de/9router-rust"
APP="9router-rust"
INSTALL_DIR="${NINEROUTER_INSTALL_DIR:-$HOME/.local/bin}"

os="$(uname -s)"
arch="$(uname -m)"
asset=""
case "$os-$arch" in
  Linux-aarch64|Linux-arm64) asset="9router-rust-linux-aarch64" ;;
  Linux-x86_64|Linux-amd64) asset="9router-rust-linux-x86_64-musl" ;;
esac

mkdir -p "$INSTALL_DIR"
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT INT TERM

installed=""
if [ -n "$asset" ]; then
  url="https://github.com/$REPO/releases/latest/download/$asset"
  echo "==> Downloading $asset ..."
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -o "$tmpdir/$APP" "$url" || asset=""
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$tmpdir/$APP" "$url" || asset=""
  else
    echo "!! curl/wget not found, falling back to building from source."
    asset=""
  fi
  if [ -n "$asset" ] && [ -s "$tmpdir/$APP" ]; then
    # Verifikasi checksum bila file .sha256 tersedia di release.
    if curl -fsSL -o "$tmpdir/$asset.sha256" "$url.sha256" 2>/dev/null; then
      if command -v sha256sum >/dev/null 2>&1; then
        expected="$(awk '{print $1}' "$tmpdir/$asset.sha256")"
        actual="$(sha256sum "$tmpdir/$APP" | awk '{print $1}')"
        if [ "$expected" != "$actual" ]; then
          echo "!! SHA256 mismatch (expected $expected, got $actual). Aborting." >&2
          exit 1
        fi
        echo "==> Checksum verified."
      fi
    fi
    chmod +x "$tmpdir/$APP"
    mv "$tmpdir/$APP" "$INSTALL_DIR/$APP"
    installed=1
  fi
fi

if [ -z "$installed" ]; then
  echo "==> No prebuilt binary for $os-$arch; building from source (needs git + cargo)..."
  command -v git >/dev/null 2>&1 || { echo "!! git is required for source install." >&2; exit 1; }
  command -v cargo >/dev/null 2>&1 || { echo "!! cargo (Rust) is required: https://rustup.rs" >&2; exit 1; }
  git clone --depth 1 "https://github.com/$REPO.git" "$tmpdir/src"
  (cd "$tmpdir/src" && cargo build --release)
  cp "$tmpdir/src/target/release/$APP" "$INSTALL_DIR/$APP"
  chmod +x "$INSTALL_DIR/$APP"
  installed=1
fi

echo ""
echo "✅ 9router-rust installed to $INSTALL_DIR/$APP"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "   Add to PATH: export PATH=\"\$HOME/.local/bin:\$PATH\"" ;;
esac
echo ""
echo "Next steps:"
echo "  1) Run:        $APP"
echo "  2) Dashboard:  http://localhost:20128/dashboard"
echo "  3) First run:  set your dashboard password on the login page (demo default: 123456, localhost only)"
echo "  4) Connect a provider in the dashboard, create an API key, then point your CLI tool at:"
echo "     Endpoint: http://localhost:20128/v1"
