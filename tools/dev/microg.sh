#!/bin/bash
# Fetch official microG GmsCore + FakeStore APKs into the Tinydroid system image ($1, default target/quick/image)
set -e
IMG="${1:-target/quick/image}"
VER="${MICROG_VERSION:-v0.3.19.252432}"
GMS_CODE="${GMS_CODE:-252432038}"
VEND_CODE="${VEND_CODE:-85222538}"
BASE="https://github.com/microg/GmsCore/releases/download/$VER"
APP="$IMG/system/app"
mkdir -p "$APP"
curl -fL --retry 3 -o "$APP/com.google.android.gms.apk" "$BASE/com.google.android.gms-$GMS_CODE.apk"
curl -fL --retry 3 -o "$APP/com.android.vending.apk" "$BASE/com.android.vending-$VEND_CODE.apk"
ls -lh "$APP/com.google.android.gms.apk" "$APP/com.android.vending.apk"
