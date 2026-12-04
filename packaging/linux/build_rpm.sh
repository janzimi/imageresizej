#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$ROOT/Cargo.toml" | head -n1)"
SPEC_VERSION="$(sed -n 's/^Version:[[:space:]]*\([^[:space:]]*\).*/\1/p' "$ROOT/packaging/linux/imageresizej.spec" | head -n1)"
if [[ -z "$VERSION" || "$VERSION" != "$SPEC_VERSION" ]]; then
    echo "Version mismatch: Cargo.toml=${VERSION:-empty}, imageresizej.spec=${SPEC_VERSION:-empty}" >&2
    exit 1
fi

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
RPM_TOP="$TARGET_DIR/rpmbuild"

cd "$ROOT"
cargo build --release -p resizer-worker -p resizer-ui
PDFIUM_SO="$(bash "$ROOT/packaging/linux/fetch_pdfium.sh")"

rm -rf "$RPM_TOP"
mkdir -p "$RPM_TOP"/{BUILD,RPMS,SOURCES,SPECS,SRPMS,TMP}

rpmbuild -bb \
    --define "_topdir $RPM_TOP" \
    --define "_tmppath $RPM_TOP/TMP" \
    --define "proj_root $ROOT" \
    --define "target_dir $TARGET_DIR" \
    --define "pdfium_so $PDFIUM_SO" \
    "$ROOT/packaging/linux/imageresizej.spec"

mkdir -p "$ROOT/dist"
cp -f "$RPM_TOP"/RPMS/x86_64/imageresizej-*.rpm "$ROOT/dist/"

echo "Done:"
ls -lh "$ROOT"/dist/imageresizej-*.rpm