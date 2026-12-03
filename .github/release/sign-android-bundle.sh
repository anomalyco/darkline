#!/usr/bin/env bash
# sign-android-bundle.sh <unsigned.aab> <signed.aab>: signs the AAB with the Play upload key.
. "$(dirname "$0")/lib.sh"

[ $# -eq 2 ] || die "Usage: sign-android-bundle.sh <unsigned.aab> <signed.aab>"
: "${ANDROID_UPLOAD_KEYSTORE_BASE64:?}" "${ANDROID_UPLOAD_KEYSTORE_PASSWORD:?}" "${ANDROID_UPLOAD_KEY_ALIAS:?}"
jarsigner=${JAVA_HOME:+$JAVA_HOME/bin/}jarsigner

keystore=$(umask 077 && mktemp)
trap 'rm -f "$keystore"' EXIT
base64 -d <<< "$ANDROID_UPLOAD_KEYSTORE_BASE64" > "$keystore"
unset ANDROID_UPLOAD_KEYSTORE_BASE64

"$jarsigner" -keystore "$keystore" -storetype PKCS12 \
  -storepass:env ANDROID_UPLOAD_KEYSTORE_PASSWORD -keypass:env ANDROID_UPLOAD_KEYSTORE_PASSWORD \
  -digestalg SHA-256 -signedjar "$2" "$1" "$ANDROID_UPLOAD_KEY_ALIAS" > /dev/null
"$jarsigner" -verify "$2" | grep -q '^jar verified\.' || die "The signed bundle does not verify."
echo "Signed $2 with the upload key."
