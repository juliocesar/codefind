#!/bin/sh
# Installs the prebuilt codefind binary for this machine from GitHub Releases, verified against the release's checksums.txt.
# POSIX sh with curl or wget only, and latest/download URLs instead of the GitHub API, so it runs on minimal images without rate limits.
#
#   curl -fsSL https://raw.githubusercontent.com/juliocesar/codefind/main/install.sh | sh
#
# CODEFIND_VERSION      release tag to install, such as v0.2.0 (default: latest)
# CODEFIND_INSTALL_DIR  where the binary goes (default: ~/.local/bin)

set -eu

REPO="juliocesar/codefind"
VERSION="${CODEFIND_VERSION:-latest}"
INSTALL_DIR="${CODEFIND_INSTALL_DIR:-$HOME/.local/bin}"

fail() {
  echo "codefind install: $*" >&2
  exit 1
}

case "$(uname -s)" in
  Darwin) os=darwin ;;
  Linux) os=linux ;;
  *) fail "unsupported OS $(uname -s). Build from source instead: https://github.com/$REPO#build-from-source" ;;
esac

case "$(uname -m)" in
  x86_64 | amd64) arch=amd64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) fail "unsupported architecture $(uname -m). Build from source instead: https://github.com/$REPO#build-from-source" ;;
esac

asset="codefind_${os}_${arch}.tar.gz"
if [ "$VERSION" = latest ]; then
  base="https://github.com/$REPO/releases/latest/download"
else
  base="https://github.com/$REPO/releases/download/$VERSION"
fi

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q -O "$2" "$1"; }
else
  fail "needs curl or wget"
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "needs sha256sum or shasum to verify the download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading $asset ($VERSION)"
fetch "$base/$asset" "$tmp/$asset" || fail "could not download $base/$asset"
fetch "$base/checksums.txt" "$tmp/checksums.txt" || fail "could not download $base/checksums.txt"

expected="$(awk -v a="$asset" '$2 == a || $2 == "*" a { print $1 }' "$tmp/checksums.txt")"
[ -n "$expected" ] || fail "no checksum for $asset in checksums.txt"
actual="$(sha256 "$tmp/$asset")"
[ "$actual" = "$expected" ] || fail "checksum mismatch for $asset (expected $expected, got $actual)"

tar -xzf "$tmp/$asset" -C "$tmp" codefind
mkdir -p "$INSTALL_DIR"
# Copy so the file belongs to the installing user, then rename so a running codefind is replaced, not overwritten.
cp "$tmp/codefind" "$INSTALL_DIR/.codefind.new"
chmod 755 "$INSTALL_DIR/.codefind.new"
mv "$INSTALL_DIR/.codefind.new" "$INSTALL_DIR/codefind"

installed="$("$INSTALL_DIR/codefind" --version 2>&1)" || fail "installed $INSTALL_DIR/codefind, but it does not run on this system: $installed"
echo "Installed $installed to $INSTALL_DIR/codefind"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "Note: $INSTALL_DIR is not on your PATH. Add it to your shell profile, for example: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
