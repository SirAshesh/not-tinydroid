#!/bin/bash
# Fetch default APKs (microG GmsCore + FakeStore + Aurora Store) into <image>/system/etc/defaults/ if missing.
# Tinydroid seeds them into storage/data/app on first interactive launch (host/src/defaults.rs).
set -e
IMG="${1:-target/quick/image}"
DEF="$IMG/system/etc/defaults"
mkdir -p "$DEF"

VER="${MICROG_VERSION:-v0.3.19.252432}"
GMS_CODE="${GMS_CODE:-252432038}"
VEND_CODE="${VEND_CODE:-85222538}"
MICROG_BASE="https://github.com/microg/GmsCore/releases/download/$VER"
AURORA_CODE="${AURORA_CODE:-76}"

fetch() {
    local dst="$DEF/$1" url="$2"
    [ -f "$dst" ] && { echo "present: $dst"; return; }
    curl -fL --retry 3 -o "$dst.part" "$url"
    mv "$dst.part" "$dst"
}

fetch "com.google.android.gms.apk" "$MICROG_BASE/com.google.android.gms-$GMS_CODE.apk"
fetch "com.android.vending.apk" "$MICROG_BASE/com.android.vending-$VEND_CODE.apk"
fetch "com.aurora.store.apk" "https://f-droid.org/repo/com.aurora.store_$AURORA_CODE.apk"
ls -lh "$DEF"
