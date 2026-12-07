#!/bin/sh
# Xcode Cloud pre-build hook: installs the pinned Rust toolchain and xcodegen, builds the
# core xcframework, and generates the Xcode project from project.yml.
set -eu

if [ -n "${CI_PRIMARY_REPOSITORY_PATH:-}" ]; then
  ROOT="$CI_PRIMARY_REPOSITORY_PATH"
else
  ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
fi
cd "$ROOT"

# Install rustup with a pinned, SHA-256 verified binary when cargo is absent.
if ! command -v rustup >/dev/null 2>&1; then
  RUSTUP_VER="1.29.3"
  case "$(uname -m)" in
    arm64)
      RUSTUP_ARCH="aarch64-apple-darwin"
      RUSTUP_SHA="63752a1919a3a4793173ec70f8f212621a7ce38ba6a246095984482f4de20f9f"
      ;;
    x86_64)
      RUSTUP_ARCH="x86_64-apple-darwin"
      RUSTUP_SHA="bc107f1fb0228de7fa32413c89c1b305cea9cd256e94b01150cd054128145429"
      ;;
    *)
      echo "Unsupported Xcode Cloud host architecture: $(uname -m)" >&2
      exit 1
      ;;
  esac
  # rustup-init inspects argv[0] and refuses to run as a random mktemp name ("unknown proxy name").
  (
    tmp_dir="$(mktemp -d)"
    trap 'rm -rf "$tmp_dir"' EXIT
    tmp_rustup="$tmp_dir/rustup-init"
    curl -fsSL "https://static.rust-lang.org/rustup/archive/$RUSTUP_VER/$RUSTUP_ARCH/rustup-init" -o "$tmp_rustup"
    actual_sha="$(shasum -a 256 "$tmp_rustup" | awk '{print $1}')"
    if [ "$actual_sha" != "$RUSTUP_SHA" ]; then
      echo "rustup-init SHA-256 mismatch: expected $RUSTUP_SHA, got $actual_sha" >&2
      exit 1
    fi
    chmod +x "$tmp_rustup"
    "$tmp_rustup" -y --no-modify-path --default-toolchain none
  )
fi

export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install

command -v xcodegen >/dev/null 2>&1 || brew install xcodegen

export DEVELOPMENT_TEAM="${DEVELOPMENT_TEAM:-5NZ4Q7NXJ4}"
sh scripts/build-ios-xcframework.sh
sh apps/ios/generate.sh
