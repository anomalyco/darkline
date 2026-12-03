#!/usr/bin/env bash
# sign-android-apk.sh <unsigned.apk> <signed.apk>: signs the sideload APK and verifies the pinned cert SHA-256.
. "$(dirname "$0")/lib.sh"

SIDELOAD_CERT_SHA256=291e5ebc6acd913f7fc4f866fbca4efd1f240426aec8af9a12eb5f14620201d2

[ $# -eq 2 ] || die "Usage: sign-android-apk.sh <unsigned.apk> <signed.apk>"
: "${ANDROID_SIDELOAD_KEYSTORE_BASE64:?}" "${ANDROID_SIDELOAD_KEYSTORE_PASSWORD:?}" "${ANDROID_HOME:?}"
apksigner=$(find "$ANDROID_HOME/build-tools" -maxdepth 2 -name apksigner | sort -V | tail -1)
[ -n "$apksigner" ] || die "No apksigner under $ANDROID_HOME/build-tools."

keystore=$(umask 077 && mktemp)
trap 'rm -f "$keystore"' EXIT
base64 -d <<< "$ANDROID_SIDELOAD_KEYSTORE_BASE64" > "$keystore"
unset ANDROID_SIDELOAD_KEYSTORE_BASE64

"$apksigner" sign --ks "$keystore" --ks-type PKCS12 \
  --ks-pass env:ANDROID_SIDELOAD_KEYSTORE_PASSWORD --key-pass env:ANDROID_SIDELOAD_KEYSTORE_PASSWORD \
  --out "$2" "$1"
certs=$("$apksigner" verify --print-certs "$2") || die "The signed APK does not verify."
grep -q "certificate SHA-256 digest: $SIDELOAD_CERT_SHA256$" <<< "$certs" \
  || die "The keystore does not hold the sideload key ($SIDELOAD_CERT_SHA256)."
echo "Signed $2 with the sideload key."
