#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

if [[ -n "${IMAGERESIZEJ_PDFIUM_SO:-}" ]]; then
    if [[ ! -f "$IMAGERESIZEJ_PDFIUM_SO" ]]; then
        echo "PDFium library not found at IMAGERESIZEJ_PDFIUM_SO: $IMAGERESIZEJ_PDFIUM_SO" >&2
        exit 1
    fi
    printf '%s\n' "$IMAGERESIZEJ_PDFIUM_SO"
    exit 0
fi

case "$(uname -m)" in
    x86_64|amd64) PDFIUM_ARCH="x64" ;;
    aarch64|arm64) PDFIUM_ARCH="arm64" ;;
    *)
        echo "Unsupported Linux architecture for PDFium: $(uname -m)" >&2
        exit 1
        ;;
esac

CACHE_DIR="$TARGET_DIR/pdfium/linux-${PDFIUM_ARCH}"
LIB_PATH="$CACHE_DIR/libpdfium.so"

if [[ ! -f "$LIB_PATH" ]]; then
    PDFIUM_TAG="${IMAGERESIZEJ_PDFIUM_TAG:-chromium/8193}"
    URL="https://github.com/bblanchon/pdfium-binaries/releases/download/${PDFIUM_TAG}/pdfium-linux-${PDFIUM_ARCH}.tgz"
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT

    echo "Downloading pdfium-linux-${PDFIUM_ARCH}.tgz (${PDFIUM_TAG})..." >&2
    curl -fsSL -o "$TMP_DIR/pdfium.tgz" "$URL"
    tar -xzf "$TMP_DIR/pdfium.tgz" -C "$TMP_DIR"

    FOUND="$(find "$TMP_DIR" -name 'libpdfium.so' -type f | head -n1)"
    if [[ -z "$FOUND" ]]; then
        echo "libpdfium.so not found inside downloaded archive" >&2
        exit 1
    fi

    install -Dm0644 "$FOUND" "$LIB_PATH"
fi

printf '%s\n' "$LIB_PATH"