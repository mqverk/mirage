#!/bin/bash
# Mirage Installer Script for Linux
# Detects Arch/Debian/Ubuntu/Fedora, installs runtime libs, optional yt-dlp/ffmpeg,
# downloads mirage release binary from GitHub, installs to /usr/local/bin,
# installs icon, .desktop entry, x-scheme-handler for http/https and magnet.
# Supports --uninstall.

set -euo pipefail

VERSION="0.1.0"
REPO="mqverk/mirage"
INSTALL_DIR="/usr/local/bin"
DESKTOP_DIR="/usr/share/applications"
ICON_DIR="/usr/share/pixmaps"

usage() {
    echo "Usage: $0 [--uninstall]"
    exit 1
}

uninstall() {
    echo "Uninstalling Mirage..."
    rm -f "${INSTALL_DIR}/mirage"
    rm -f "${DESKTOP_DIR}/mirage.desktop"
    rm -f "${ICON_DIR}/mirage.png"
    update-desktop-database &>/dev/null || true
    echo "Mirage uninstalled successfully."
    exit 0
}

if [[ "${1:-}" == "--uninstall" ]]; then
    uninstall
elif [[ "${#}" -gt 0 ]]; then
    usage
fi

if [[ $EUID -ne 0 ]]; then
   echo "This script must be run as root (use sudo)."
   exit 1
fi

echo "Detecting package manager and installing dependencies..."
if command -v apt-get &>/dev/null; then
    apt-get update -y
    apt-get install -y curl wget libfontconfig1 libfreetype6 libgl1 libxkbcommon0 ffmpeg python3-pip
elif command -v dnf &>/dev/null; then
    dnf install -y curl wget fontconfig freetype mesa-libGL libxkbcommon ffmpeg python3
elif command -v pacman &>/dev/null; then
    pacman -Sy --noconfirm curl wget fontconfig freetype2 mesa libxkbcommon ffmpeg python
else
    echo "Unsupported distribution package manager. Please install runtime dependencies manually."
fi

# Install optional yt-dlp if requested or available
if ! command -v yt-dlp &>/dev/null; then
    echo "Installing yt-dlp..."
    curl -L https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp -o /usr/local/bin/yt-dlp
    chmod +x /usr/local/bin/yt-dlp
fi

echo "Downloading Mirage release..."
DOWNLOAD_URL="https://github.com/${REPO}/releases/download/v${VERSION}/mirage-x86_64-unknown-linux-gnu.tar.gz"
TMP_DIR=$(mktemp -d)
curl -fL "${DOWNLOAD_URL}" -o "${TMP_DIR}/mirage.tar.gz"
tar -xzf "${TMP_DIR}/mirage.tar.gz" -C "${TMP_DIR}"

echo "Installing binary to ${INSTALL_DIR}..."
install -m 755 "${TMP_DIR}/mirage" "${INSTALL_DIR}/mirage"

echo "Configuring desktop integration..."
mkdir -p "${DESKTOP_DIR}"
cat << 'EOF' > "${DESKTOP_DIR}/mirage.desktop"
[Desktop Entry]
Name=Mirage
Comment=Pure-Rust Zero-Chromium Web Browser
Exec=mirage %u
Icon=mirage
Terminal=false
Type=Application
Categories=Network;WebBrowser;
MimeType=x-scheme-handler/http;x-scheme-handler/https;x-scheme-handler/magnet;
EOF

update-desktop-database &>/dev/null || true

rm -rf "${TMP_DIR}"
echo "Mirage installed successfully!"
