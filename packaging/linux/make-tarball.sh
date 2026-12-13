#!/usr/bin/env bash
# Build the Linux release archive that install.sh expects.
#
#   ./packaging/linux/make-tarball.sh [--target x86_64-unknown-linux-gnu]
#
# Produces, in dist/:
#   mirage-<target>.tar.gz          mirage binary + icon + licence
#   mirage-<target>.tar.gz.sha256   checksum consumed by install.sh
#
# Requires a completed `cargo build --release -p mirage`.
set -euo pipefail

TARGET="x86_64-unknown-linux-gnu"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --target) TARGET="${2:?--target needs a value}"; shift 2 ;;
        -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "error: unknown argument: $1" >&2; exit 2 ;;
    esac
done

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${ROOT}/target/release/mirage"
DIST="${ROOT}/dist"
ARCHIVE="mirage-${TARGET}.tar.gz"

[[ -x "${BIN}" ]] || { echo "error: ${BIN} not found — run 'cargo build --release -p mirage' first" >&2; exit 1; }

mkdir -p "${DIST}"
STAGE="$(mktemp -d)"
trap 'rm -rf "${STAGE}"' EXIT

install -m 755 "${BIN}" "${STAGE}/mirage"
install -m 644 "${ROOT}/packaging/linux/mirage.svg" "${STAGE}/mirage.svg"
install -m 644 "${ROOT}/LICENSE" "${STAGE}/LICENSE"

tar -C "${STAGE}" -czf "${DIST}/${ARCHIVE}" mirage mirage.svg LICENSE
( cd "${DIST}" && sha256sum "${ARCHIVE}" > "${ARCHIVE}.sha256" )

echo "==> ${DIST}/${ARCHIVE} ($(du -h "${DIST}/${ARCHIVE}" | cut -f1))"
cat "${DIST}/${ARCHIVE}.sha256"
