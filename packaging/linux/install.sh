#!/usr/bin/env bash
# Mirage installer for Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/mqverk/mirage/main/packaging/linux/install.sh | sudo bash
#
# Detects the distro's package manager, installs runtime libraries, optionally
# pulls yt-dlp/ffmpeg, downloads the release binary from GitHub Releases,
# verifies its SHA-256, installs the binary, icon and .desktop entry, and
# registers Mirage as an http/https/magnet handler.
#
#   sudo ./install.sh --uninstall     remove everything this script installed
#   sudo ./install.sh --version 0.2.0 install a specific release
#
set -euo pipefail

VERSION="0.1.0"
REPO="mqverk/mirage"
BIN_DIR="/usr/local/bin"
DESKTOP_DIR="/usr/share/applications"
ICON_DIR="/usr/share/icons/hicolor/scalable/apps"
TARGET="x86_64-unknown-linux-gnu"

usage() {
    cat <<'EOF'
Usage: install.sh [options]

  --uninstall        remove Mirage and its desktop integration
  --version <ver>    install a specific release (default: 0.1.0)
  --no-deps          skip package-manager dependency installation
  -h, --help         show this help
EOF
}

die() { echo "error: $*" >&2; exit 1; }
info() { echo "==> $*"; }

UNINSTALL=0
INSTALL_DEPS=1
while [[ $# -gt 0 ]]; do
    case "$1" in
        --uninstall) UNINSTALL=1; shift ;;
        --version) VERSION="${2:?--version needs a value}"; shift 2 ;;
        --no-deps) INSTALL_DEPS=0; shift ;;
        -h|--help) usage; exit 0 ;;
        *) usage; die "unknown argument: $1" ;;
    esac
done

if [[ $EUID -ne 0 ]]; then
    die "must run as root (use sudo)"
fi

uninstall() {
    info "Removing Mirage"
    rm -f "${BIN_DIR}/mirage"
    rm -f "${DESKTOP_DIR}/mirage.desktop"
    rm -f "${ICON_DIR}/mirage.svg"
    command -v update-desktop-database >/dev/null && update-desktop-database -q || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor 2>/dev/null || true
    info "Mirage removed"
    exit 0
}

[[ $UNINSTALL -eq 1 ]] && uninstall

install_deps() {
    info "Installing runtime dependencies"
    if command -v apt-get >/dev/null; then
        apt-get update -qq
        apt-get install -y --no-install-recommends \
            curl ca-certificates libfontconfig1 libfreetype6 libgl1 libxkbcommon0 \
            libegl1 libdbus-1-3
    elif command -v dnf >/dev/null; then
        dnf install -y curl ca-certificates fontconfig freetype mesa-libGL \
            libxkbcommon mesa-libEGL dbus-libs
    elif command -v pacman >/dev/null; then
        pacman -Sy --noconfirm --needed curl ca-certificates fontconfig freetype2 \
            mesa libxkbcommon dbus
    elif command -v zypper >/dev/null; then
        zypper --non-interactive install curl ca-certificates fontconfig \
            libfreetype6 libGL1 libxkbcommon0 libEGL1 dbus-1
    else
        echo "warning: unknown package manager; install fontconfig, freetype, libGL, libxkbcommon, libEGL and dbus yourself" >&2
    fi
}

install_media_tools() {
    # Optional: the media studio degrades honestly when these are absent.
    if ! command -v yt-dlp >/dev/null; then
        info "Installing yt-dlp"
        if command -v pip3 >/dev/null; then
            pip3 install --quiet --break-system-packages yt-dlp 2>/dev/null \
                || pip3 install --quiet yt-dlp 2>/dev/null \
                || true
        fi
        if ! command -v yt-dlp >/dev/null; then
            curl -fsSL -o "${BIN_DIR}/yt-dlp" \
                https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp \
                && chmod 755 "${BIN_DIR}/yt-dlp" || true
        fi
    fi
    if ! command -v ffmpeg >/dev/null; then
        info "Installing ffmpeg"
        if command -v apt-get >/dev/null; then apt-get install -y ffmpeg || true
        elif command -v dnf >/dev/null; then dnf install -y ffmpeg || true
        elif command -v pacman >/dev/null; then pacman -S --noconfirm ffmpeg || true
        fi
    fi
}

[[ $INSTALL_DEPS -eq 1 ]] && install_deps
install_media_tools

info "Downloading Mirage ${VERSION}"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

BASE="https://github.com/${REPO}/releases/download/v${VERSION}"
ARCHIVE="mirage-${TARGET}.tar.gz"

curl -fL --retry 3 --retry-delay 2 -o "${TMP_DIR}/${ARCHIVE}" "${BASE}/${ARCHIVE}" \
    || die "download failed: ${BASE}/${ARCHIVE}"

if curl -fsL -o "${TMP_DIR}/${ARCHIVE}.sha256" "${BASE}/${ARCHIVE}.sha256"; then
    info "Verifying checksum"
    ( cd "${TMP_DIR}" && sha256sum -c "${ARCHIVE}.sha256" ) \
        || die "checksum mismatch — refusing to install"
else
    echo "warning: no checksum published for this release" >&2
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}"
[[ -f "${TMP_DIR}/mirage" ]] || die "archive did not contain a mirage binary"

info "Installing binary to ${BIN_DIR}/mirage"
install -m 755 "${TMP_DIR}/mirage" "${BIN_DIR}/mirage"

info "Installing icon and desktop entry"
mkdir -p "${ICON_DIR}" "${DESKTOP_DIR}"
if [[ -f "${TMP_DIR}/mirage.svg" ]]; then
    install -m 644 "${TMP_DIR}/mirage.svg" "${ICON_DIR}/mirage.svg"
else
    # Fall back to the icon shipped next to this script (repo checkout).
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    [[ -f "${SCRIPT_DIR}/mirage.svg" ]] && install -m 644 "${SCRIPT_DIR}/mirage.svg" "${ICON_DIR}/mirage.svg"
fi

cat > "${DESKTOP_DIR}/mirage.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Mirage
GenericName=Web Browser
Comment=Pure-Rust, zero-Chromium web browser
Exec=mirage %u
Icon=mirage
Terminal=false
Categories=Network;WebBrowser;
Keywords=browser;web;privacy;tor;
StartupNotify=true
MimeType=x-scheme-handler/http;x-scheme-handler/https;x-scheme-handler/magnet;text/html;
EOF
chmod 644 "${DESKTOP_DIR}/mirage.desktop"

command -v update-desktop-database >/dev/null && update-desktop-database -q || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor 2>/dev/null || true

if command -v xdg-settings >/dev/null; then
    info "Registering Mirage as the default browser"
    xdg-settings set default-web-browser mirage.desktop 2>/dev/null \
        || echo "warning: could not set default browser; do it from your desktop settings" >&2
fi

info "Mirage ${VERSION} installed. Run: mirage"
