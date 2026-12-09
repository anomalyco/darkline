#!/bin/sh
# The mobile apps' words from crates/i18n/locales (en.ftl's mobile-* messages, those all apps share,
# and their translations): Android's string resources and locale config, iOS's string catalog and its Swift
# accessors (crates/i18n/examples/mobile_strings.rs), then the stamp scripts/guardrails.sh checks
# (apps/mobile-strings.sum). Run it after changing one of those messages or a translation of one.
#   scripts/mobile-strings.sh
set -eu
cd "$(dirname "$0")/.."
cargo run -q -p reader-i18n --example mobile_strings
. scripts/mobile-sum.sh
mobile_sum > apps/mobile-strings.sum
