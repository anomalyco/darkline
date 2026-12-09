# The stamp of the mobile apps' words (scripts/mobile-strings.sh writes it to apps/mobile-strings.sum,
# scripts/guardrails.sh checks it): one hash of the apps' messages in every locale (en.ftl's with
# their comments), the generator, and what it made. Cheap: awk and a hash, nothing built. Sourced.
mobile_sum() {
  (
    LC_ALL=C
    # The apps' messages, as the generator takes them: the mobile-* ones, and those whose comment
    # starts with an app (All apps, Both apps, Android, iOS).
    ids=$(awk '/^#/ { if (c == "") c = $0; next }
      /^[a-z]/ { if ($1 ~ /^mobile-/ || c ~ /^# (All apps|Both apps|Android|iOS)/) print $1 } { c = "" }' crates/i18n/locales/en.ftl)
    for f in crates/i18n/locales/*.ftl; do
      echo "== $f"
      # A message from its id to the next entry; the comment lines just above it go with it.
      # Through the environment: macOS's awk refuses a -v value with newlines in it.
      IDS="$ids" awk 'BEGIN { n = split(ENVIRON["IDS"], a, "\n"); for (i = 1; i <= n; i++) app[a[i]] = 1 }
        /^#/ { buf = buf $0 "\n"; next } /^$/ { buf = ""; next }
        /^[a-zA-Z]/ { on = ($1 in app); if (on) printf "%s%s\n", buf, $0; buf = ""; next }
        on { print }' "$f"
    done
    cat crates/i18n/examples/mobile_strings.rs apps/android/app/src/main/res/values*/strings.xml \
      apps/android/app/src/main/res/xml/locales_config.xml apps/ios/Sources/Localizable.xcstrings apps/ios/Sources/InfoPlist.xcstrings apps/ios/Sources/Support/Strings.swift
  ) | { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi; } | cut -d' ' -f1
}

# The stamp of the mobile apps' colours (scripts/mobile-theme.sh writes it to apps/mobile-theme.sum,
# scripts/guardrails.sh checks it): one hash of the generator, the Rune rev it read, and what it made
# (the theme colours included).
mobile_theme_sum() {
  (
    LC_ALL=C
    cat scripts/mobile-theme.sh apps/android/app/src/main/kotlin/reader/app/ui/RuneColors.kt apps/android/app/src/main/kotlin/reader/app/ui/ThemeColors.kt \
      apps/ios/Sources/Support/ThemeColors.swift apps/desktop/src/theme_color/colors.rs
    grep -A2 '^name = "rune-theme-opencode"' Cargo.lock
    for d in AccentColor BgBase Border BorderStrong ButtonNeutral ButtonNeutralRing ButtonNeutralShadow ButtonNeutralTop Contrast Danger Icon Layer01 Layer02 Layer03 OnContrast TextFaint TextMuted; do cat apps/ios/Sources/Assets.xcassets/$d.colorset/Contents.json; done
  ) | { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi; } | cut -d' ' -f1
}
