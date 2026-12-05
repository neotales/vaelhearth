#!/usr/bin/env bash
set -euo pipefail

VERSION="${VAELHEARTH_VERSION:-latest}"
REPO="${VAELHEARTH_REPO:-neotales/vaelhearth}"
INSTALL_DIR="${VAELHEARTH_INSTALL_DIR:-$HOME/.local/bin}"

os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
  Linux) os_triple="unknown-linux-gnu" ;;
  Darwin) os_triple="apple-darwin" ;;
  *)
    echo "error: unsupported OS '$os' for install.sh" >&2
    exit 1
    ;;
esac

case "$arch" in
  x86_64 | amd64) arch_triple="x86_64" ;;
  arm64 | aarch64) arch_triple="aarch64" ;;
  *)
    echo "error: unsupported architecture '$arch'" >&2
    exit 1
    ;;
esac

target="${arch_triple}-${os_triple}"
if [[ "$VERSION" == "latest" ]]; then
  base_url="https://github.com/${REPO}/releases/latest/download"
  archive="vhearth-latest-${target}.tar.gz"
else
  base_url="https://github.com/${REPO}/releases/download/${VERSION}"
  archive="vhearth-${VERSION}-${target}.tar.gz"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

curl -fsSL "${base_url}/${archive}" -o "${tmp}/${archive}"
curl -fsSL "${base_url}/SHA256SUMS" -o "${tmp}/SHA256SUMS"

if command -v sha256sum >/dev/null 2>&1; then
  (cd "$tmp" && grep -F "${archive}" SHA256SUMS | sha256sum -c -)
elif command -v shasum >/dev/null 2>&1; then
  (cd "$tmp" && grep -F "${archive}" SHA256SUMS | shasum -a 256 -c -)
else
  echo "error: neither sha256sum nor shasum found for SHA256 verification" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
tar -C "$INSTALL_DIR" -xzf "${tmp}/${archive}"
chmod +x "${INSTALL_DIR}/vhearth" "${INSTALL_DIR}/vh"
echo "installed vhearth and vh into ${INSTALL_DIR}"
