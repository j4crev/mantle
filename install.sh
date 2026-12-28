#!/bin/sh
# Mantle binary installer for Linux and macOS.
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/j4crev/mantle/main/install.sh | sh
# Optional environment variables:
#   MANTLE_VERSION      Tag to install (e.g. v0.1.0); defaults to latest release
#   MANTLE_INSTALL_DIR  Target directory (default: $HOME/.local/bin)

set -eu

REPO="j4crev/mantle"
INSTALL_DIR="${MANTLE_INSTALL_DIR:-$HOME/.local/bin}"

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "error: required command '$1' not found" >&2
    exit 1
  fi
}

need_cmd curl
need_cmd tar

OS_RAW="$(uname -s)"
case "$OS_RAW" in
  Linux)  OS="linux" ;;
  Darwin) OS="macos" ;;
  *)
    echo "error: unsupported OS '$OS_RAW' (supported: Linux, macOS)" >&2
    exit 1
    ;;
esac

ARCH_RAW="$(uname -m)"
case "$ARCH_RAW" in
  x86_64|amd64)   ARCH="x86_64" ;;
  aarch64|arm64)  ARCH="aarch64" ;;
  *)
    echo "error: unsupported architecture '$ARCH_RAW' (supported: x86_64, aarch64/arm64)" >&2
    exit 1
    ;;
esac

if [ -n "${MANTLE_VERSION:-}" ]; then
  TAG="$MANTLE_VERSION"
else
  LATEST_URL="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")"
  TAG="${LATEST_URL##*/}"
  if [ -z "$TAG" ] || [ "$TAG" = "releases" ] || [ "$TAG" = "latest" ]; then
    echo "error: could not determine latest Mantle release tag from GitHub" >&2
    exit 1
  fi
fi

ARCHIVE="mantle-${TAG}-${ARCH}-${OS}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading Mantle ${TAG} (${ARCH}-${OS})..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

EXPECTED="$(awk -v file="$ARCHIVE" '$2 == file { print $1 }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "$EXPECTED" ]; then
  echo "error: checksum entry for '${ARCHIVE}' not found in SHA256SUMS.txt" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
else
  echo "error: neither sha256sum nor shasum found to verify download" >&2
  exit 1
fi

if [ "$ACTUAL" != "$EXPECTED" ]; then
  echo "error: SHA-256 mismatch for ${ARCHIVE}" >&2
  echo "  expected: ${EXPECTED}" >&2
  echo "  actual:   ${ACTUAL}" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR" mantle
mv "${TMP_DIR}/mantle" "${INSTALL_DIR}/mantle"
chmod +x "${INSTALL_DIR}/mantle"

echo "Installed $( "${INSTALL_DIR}/mantle" --version ) to ${INSTALL_DIR}/mantle"

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo ""
    echo "Add ${INSTALL_DIR} to your PATH:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac

MISSING=""
command -v clang >/dev/null 2>&1 || MISSING="${MISSING} clang"
command -v ld.lld >/dev/null 2>&1 || MISSING="${MISSING} ld.lld"
if [ -n "$MISSING" ]; then
  echo ""
  echo "Note: Mantle invokes external LLVM tools for codegen/linking. Missing on PATH:${MISSING}"
  echo "See https://github.com/${REPO}#installation--prerequisites"
fi
