#!/usr/bin/env bash
# publish-models.sh <artifact> <dist-dir>: verifies a prepared model artifact
# against models/<kind>/manifest.tsv and publishes it to Anomaly's release
# service (https://anoma.ly/release) with the job's GitHub OIDC token.
#
#   publish-models.sh ocr-models "$RUNNER_TEMP/in/models-ocr-models"
#
# Environment: RELEASE (https://anoma.ly/release), RELEASE_CHANNEL
# (check | dev | stable) and RELEASE_VERSION (default: the manifest's
# "# version:"). `check` verifies everything and logs what would be published,
# makes no network calls and publishes nothing.
. "$(dirname "$0")/lib.sh"

[ $# -eq 2 ] || die "Usage: $0 <artifact> <dist-dir>"
artifact=$1
dist=$(posix "$2")
case "$artifact" in
  ocr-models) subdir=models/ocr ;;
  scan-models) subdir=models/scan ;;
  *) die "Unknown artifact '$artifact' (expected ocr-models or scan-models)." ;;
esac
manifest=$release_root/$subdir/manifest.tsv
[ -f "$manifest" ] || die "Missing $manifest."
[ -d "$dist" ] || die "$dist is not a directory."

: "${RELEASE:?Set RELEASE to the release service origin}"
[ "$RELEASE" = https://anoma.ly/release ] || die "RELEASE must be https://anoma.ly/release."
channel=${RELEASE_CHANNEL:-}
case "$channel" in
  check | dev | stable) ;;
  *) die "RELEASE_CHANNEL must be check, dev or stable." ;;
esac
# shellcheck disable=SC2034 # Used by the client and the log lines below.
app=$(printf '%s' "$NAME" | tr '[:upper:]' '[:lower:]')

version=${RELEASE_VERSION:-}
if [ -z "$version" ]; then
  version=$(sed -n 's/^# version: *//p' "$manifest" | head -n 1)
fi
[ -n "$version" ] || die "No RELEASE_VERSION and no '# version:' line in $manifest."
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*)(\.((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*))*))?$'
[ "${#version}" -le 128 ] && [[ "$version" =~ $semver ]] || die "RELEASE_VERSION '$version' is not SemVer 2.0.0 without build metadata."
if [ "$channel" = stable ] && [[ "$version" == *-* ]]; then
  die "A stable release cannot be a prerelease ($version)."
fi

temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT HUP INT TERM

# Every manifest row must be a regular file in <dist-dir> with the pinned
# SHA-256; the release gets one target per row, then SHA256SUMS.
args=()
count=0
declare -A seen_target=() seen_filename=()
while IFS=$'\t' read -r target filename kind sha256 source source_sha256 || [ -n "${target:-}" ]; do
  case "$target" in '' | '#'*) continue ;; esac
  [ -n "$source_sha256" ] || die "$subdir/manifest.tsv: $target: expected 6 tab-separated columns."
  [[ "$target" =~ ^[a-z0-9]+(-[a-z0-9_]+){0,3}$ ]] || die "$subdir/manifest.tsv: invalid target '$target'."
  [[ "$filename" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]{0,199}$ ]] && [[ "$filename" != *".."* ]] ||
    die "$subdir/manifest.tsv: $target: invalid filename '$filename'."
  [[ "$sha256" =~ ^[0-9a-f]{64}$ ]] || die "$subdir/manifest.tsv: $target: invalid sha256 '$sha256'."
  case "$kind" in
    upstream | fp16 | repo) ;;
    *) die "$subdir/manifest.tsv: $target: unknown kind '$kind'." ;;
  esac
  [ -z "${seen_target[$target]:-}" ] || die "$subdir/manifest.tsv: duplicate target '$target'."
  [ -z "${seen_filename[$filename]:-}" ] || die "$subdir/manifest.tsv: duplicate filename '$filename'."
  seen_target[$target]=1
  seen_filename[$filename]=1
  count=$((count + 1))
  [ "$count" -le 63 ] || die "$subdir/manifest.tsv: more than 63 entries (with SHA256SUMS a release holds at most 64 files)."
  file=$dist/$filename
  [ -f "$file" ] && [ ! -L "$file" ] || die "$file is missing or not a regular file (manifest: $target)."
  got=$(sha256 "$file" | cut -c1-64)
  [ "$got" = "$sha256" ] || die "$filename: SHA-256 mismatch (manifest $sha256, file $got)."
  args+=(--target "$target=$file")
  printf '  %-34s %-42s %10s bytes  %s\n' "$target" "$filename" "$(wc -c < "$file" | tr -d ' ')" \
    "$RELEASE/$app/files/$sha256/$filename"
done < "$manifest"
[ "$count" -ge 1 ] || die "$subdir/manifest.tsv has no entries; nothing to publish."
[ -f "$dist/SHA256SUMS" ] || die "$dist/SHA256SUMS is missing."
actual_files=$(find "$dist" -mindepth 1 -maxdepth 1 -type f ! -name SHA256SUMS | wc -l | tr -d ' ')
[ "$actual_files" -eq "$count" ] || die "$dist has $actual_files files, expected $count from $subdir/manifest.tsv."
sums=$(sha256 "$dist/SHA256SUMS" | cut -c1-64)
args+=(--target "sha256sums=$dist/SHA256SUMS")
printf '  %-34s %-42s %10s bytes  %s\n' "sha256sums" "SHA256SUMS" "$(wc -c < "$dist/SHA256SUMS" | tr -d ' ')" \
  "$RELEASE/$app/files/$sums/SHA256SUMS"

# The release description. A check run builds it with the dev channel so the
# JSON generation is validated too, but publishes nothing.
json_channel=$channel
[ "$channel" = check ] && json_channel=dev
jq -n --arg channel "$json_channel" --arg version "$version" \
  '{channel: $channel, version: $version, distributions: [{kind: "direct"}]}' > "$temporary/release.json"
jq -e . "$temporary/release.json" > /dev/null || die "release.json is not valid JSON."

echo "$app/$artifact $version ($channel): $count files and SHA256SUMS"
cat "$temporary/release.json"
if [ "$channel" = check ]; then
  echo "check: verified $artifact $version; not publishing (no network calls)."
  exit 0
fi

RELEASE=$RELEASE bash "$(dirname "$0")/release-client.sh" publish \
  --app "$app" --artifact "$artifact" --release "$temporary/release.json" \
  --out "$dist/manifest-$artifact.json" --verify-downloads "${args[@]}"
