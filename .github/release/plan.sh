#!/usr/bin/env bash
# plan.sh: decides what this run builds and where it publishes, from the event,
# the ref and the v* tags, and writes the plan to $GITHUB_OUTPUT:
#
#   dev    a push to dev (or a dispatch from dev): 0.0.0-dev-<run number> on
#          Anomaly's release service dev channel (reruns add .<attempt>).
#   check  a dispatch from dev: builds, signs and verifies as dev without
#          publishing; its final job pushes and deletes a throwaway tag.
#   stable a dispatch from dev: the latest vX.Y.Z tag bumped by BUMP (or
#          apps/desktop/Cargo.toml's version before the first tag), published
#          to Anomaly's release service and mirrored to GitHub Releases. Tags
#          never trigger releases; publish creates v<version> after publishing.
#
# Environment: EVENT, REF_NAME, REF_TYPE, CHANNEL, BUMP, SHA, GITHUB_SHA,
# GITHUB_REPOSITORY, GITHUB_RUN_NUMBER, GITHUB_RUN_ATTEMPT, GH_TOKEN.
. "$(dirname "$0")/lib.sh"

[ -n "$SHA" ] && [ "$SHA" = "${GITHUB_SHA:-}" ] || die "The checked-out commit $SHA is not this run's commit ${GITHUB_SHA:-}."
[ "$REF_TYPE" = branch ] && [ "$REF_NAME" = dev ] || die "Releases run from dev, not $REF_TYPE $REF_NAME."

pkg_version() {
  awk '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 } p && /^version = "/ { gsub(/^version = "|"$/, ""); print; exit }' "$1"
}
base=$(pkg_version apps/desktop/Cargo.toml)
[ "$(pkg_version apps/cli/Cargo.toml)" = "$base" ] || die "apps/desktop and apps/cli must have the same version."

semver='^[0-9]+\.[0-9]+\.[0-9]+$'
[[ "$base" =~ $semver ]] || die "apps/desktop/Cargo.toml version must be X.Y.Z, not '$base'."

# A failed lookup stops the run: read as "no tags", a stable release would fall back to $base.
tags=$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/v" --paginate --jq '.[].ref') || die "Could not list the tags."
latest=$(printf '%s\n' "$tags" | sed -n 's|^refs/tags/v||p' | { grep -E "$semver" || true; } | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)

bump() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  case "$2" in
    patch) echo "$major.$minor.$((patch + 1))" ;;
    minor) echo "$major.$((minor + 1)).0" ;;
    major) echo "$((major + 1)).0.0" ;;
    *) die "Unknown bump $2." ;;
  esac
}

dev_version="0.0.0-dev-$GITHUB_RUN_NUMBER"
if [ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]; then dev_version="$dev_version.$GITHUB_RUN_ATTEMPT"; fi

notes=""
case "$CHANNEL" in
  stable)
    [ "$EVENT" = workflow_dispatch ] || die "Stable releases are dispatched from dev."
    if [ -n "$latest" ]; then
      version=$(bump "$latest" "${BUMP:-patch}")
    else
      version=$base
    fi
    tag="v$version"
    # A missing tag is 200 with [] from matching-refs, so any failure stops here instead of reading as "no tag".
    refs=$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/$tag" --jq "[.[] | select(.ref == \"refs/tags/$tag\")] | length") ||
      die "Could not look up $tag."
    tagged=""
    if [ "$refs" != 0 ]; then
      tagged=$(gh api "repos/$GITHUB_REPOSITORY/commits/$tag" --jq .sha) || die "Could not read the commit $tag names."
    fi
    if [ -n "$tagged" ] && [ "$tagged" != "$SHA" ]; then
      die "$tag is already tagged at $tagged."
    fi
    release_channel=stable
    release_version=$version
    notes_url="https://github.com/$GITHUB_REPOSITORY/releases/tag/$tag"
    [ ! -f "docs/releases/$version.md" ] || notes="docs/releases/$version.md"
    ;;
  dev | check)
    release_channel=dev
    release_version=$dev_version
    tag="v$dev_version"
    notes_url="https://github.com/$GITHUB_REPOSITORY/commit/$SHA"
    if [ "$CHANNEL" = check ]; then
      tag="v0.0.0-test-$GITHUB_RUN_NUMBER"
    fi
    ;;
  *) die "Unknown channel $CHANNEL." ;;
esac

{
  echo "sha=$SHA"
  echo "channel=$CHANNEL"
  echo "tag=$tag"
  echo "notes=$notes"
  echo "notes-url=$notes_url"
  echo "service=https://anoma.ly/release"
  echo "release-channel=$release_channel"
  echo "release-version=$release_version"
} >> "$GITHUB_OUTPUT"
echo "Releasing $SHA ($CHANNEL) as $release_channel $release_version (latest tag: ${latest:-none})." >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
