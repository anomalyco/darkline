#!/usr/bin/env bash
# Cheap checks to run before pushing (a second or two; nothing is built): the core crates stay
# UI-free, the product's name lives in brand.rs, every UI string goes through en.ftl and the
# locales know only its messages and placeables, one Rune pin and one Psychoscript pin, no build output or benchmarks
# tracked, the former product name nowhere in the tree, the mobile apps' strings made from the locales, tear/'s engine patches the root's, the release notes well-formed. Exits non-zero on any failure. Clippy, cargo test (which also checks the mobile apps'
# C header against its Rust, crates/ffi/tests/it/header.rs) and the iOS/Android check run
# separately.
#   scripts/guardrails.sh
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
ROOT=$PWD
. scripts/brand.sh
fails=0
fail() { printf 'FAIL  %s\n' "$1"; [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/      /'; fails=$((fails + 1)); }

# 1. Core stays UI-free: no Rune, winit or wgpu under the crates the apps build on. One cargo tree
# prints a tree for each (blank-line separated); --no-dedupe, or a dependency an earlier tree
# showed would hide what it pulls in from the later ones. reader-js is in the list so the engine
# can never pull Rune, winit or wgpu in behind the core.
ui=$(cargo tree -q --no-dedupe -p reader-core -p reader-ops -p reader-js -p reader-scan -p reader-ocr -p reader-ocr-wasm -p reader-3d -p reader-format-epub -p "$FFI" -e normal,build --prefix none --target all 2>&1 |
  awk 'BEGIN { RS = "" } { n = split($0, l, "\n"); root = l[1]; sub(/ .*/, "", root); s = ""
    for (i = 2; i <= n; i++) { split(l[i], w, " "); if (w[1] ~ /^(rune|rune-[a-z-]+|winit|wgpu|wgpu-[a-z-]+)$/ && !seen[root SUBSEP w[1]]++) s = s " " w[1] }
    if (s != "") print root ":" s }') || fail "cargo tree" "$ui"
[ -z "$ui" ] || fail "core crates depend on UI crates" "$ui"

# 2. The product's name and bundle id are spelled in apps/desktop/src/brand.rs only (and the CLI's
# and the FFI crate's names in their Cargo.toml): no string literal in Rust, no message in a
# locale, and nothing (comments too) in the scripts or the mobile apps, which read scripts/brand.sh.
name=$(sed -n 's/^pub const NAME: &str = "\(.*\)";/\1/p' apps/desktop/src/brand.rs)
id=$(sed -n 's/^pub const BUNDLE_ID: &str = "\(.*\)";/\1/p' apps/desktop/src/brand.rs)
if [ -z "$name" ] || [ -z "$id" ]; then
  fail "brand.rs: NAME or BUNDLE_ID not found"
else
  id_re=$(printf '%s' "$id" | sed 's/\./\\./g')
  hits=$(git grep -n -i -E "\"[^\"]*($name|$id_re)[^\"]*\"" -- '*.rs' ':!apps/desktop/src/brand.rs' | grep -v -E '^[^:]+:[0-9]+:\s*//')
  hits+=$(git grep -n -i -E "$name|$id_re" -- 'crates/i18n/locales/*.ftl' | grep -v -E '^[^:]+:[0-9]+:\s*#')
  mobile=()
  for d in apps/ios apps/android; do
    for e in swift kt kts gradle plist xml yml yaml sh; do mobile+=("$d/*.$e"); done
  done
  hits+=$(git grep -n -i -E "$name|$id_re" -- scripts "${mobile[@]}")
  [ -z "$hits" ] || fail "the name or bundle id outside brand.rs" "$hits"
fi

# 3. i18n: every message a locale defines is in en.ftl and uses only the placeables its English
# has (a message used in code but missing from en.ftl already fails the build); no English
# written into the interface (a string passed straight to what shows words).
i18n=$(perl -CSD -e '
  sub load { my ($f) = @_; my (%m, $k); open my $h, "<", $f or die "$f: $!";
    while (<$h>) { next if /^\s*#/; if (/^([a-z][a-z0-9-]*)\s*=/) { $k = $1; $m{$k} = {} }
      elsif (/^\S/) { undef $k } if (defined $k) { $m{$k}{$1} = 1 while /\$([A-Za-z_][A-Za-z0-9_-]*)/g } }
    return \%m }
  my $en = load("crates/i18n/locales/en.ftl");
  for my $f (sort glob "crates/i18n/locales/*.ftl") { next if $f =~ /\/en\.ftl$/; my $m = load($f);
    for my $k (sort keys %$m) {
      if (!exists $en->{$k}) { print "$f: $k is not in en.ftl\n"; next }
      for my $v (sort keys %{$m->{$k}}) { print "$f: $k uses \$$v, which its English does not\n" unless $en->{$k}{$v} } } }')
[ -z "$i18n" ] || fail "locales" "$i18n"
# Every locale parses, has every message en.ftl has, and no merge conflict's markers: the build
# only warns of these, and a locale that stops parsing shows in English from there on.
ftl=$(perl -CSD -e '
  sub read_ftl { my ($f) = @_; my (%k, @bad); open my $h, "<", $f or die "$f: $!";
    while (<$h>) { s/\r?\n$//;
      if (/^(<<<<<<<|=======|>>>>>>>)(\s|$)/) { push @bad, "$f:$.: a merge conflict marker" }
      elsif (/^([a-z][a-z0-9-]*)\s*=/) { $k{$1} = 1 }
      elsif (!/^(\s|#|\}\s*$|$)/) { push @bad, "$f:$.: does not parse: " . substr($_, 0, 60) } }
    return (\%k, \@bad) }
  my ($en, $bad) = read_ftl("crates/i18n/locales/en.ftl"); print "$_\n" for @$bad;
  for my $f (sort glob "crates/i18n/locales/*.ftl") { next if $f =~ /\/en\.ftl$/; my ($k, $b) = read_ftl($f); print "$_\n" for @$b;
    my @miss = grep { !$k->{$_} } sort keys %$en;
    print "$f: " . @miss . " missing: " . join(", ", @miss[0 .. ($#miss < 7 ? $#miss : 7)]) . (@miss > 8 ? ", ..." : "") . "\n" if @miss } ')
[ -z "$ftl" ] || fail "locales: every one parses and translates every message in en.ftl" "$ftl"
english=$(git ls-files 'apps/desktop/src/*.rs' | xargs perl -CSD -ne '
  BEGIN { @sinks = (".help(", ".label(", ".description(", ".placeholder(", "text(", "Button::new(", "IconButton::new(", "Dialog::new(", "chrome::dialog(", "chrome::dialog_closable(", "PopupItem::new(",
    "SegmentedControl::new(&[", "Popover::new(", "error = Some(", "set_error(s, ", "notes.push(", ".submenu(", "Failure::new(", "notice(");
    %id_first = map { $_ => 1 } ("Dialog::new(", "chrome::dialog(", "chrome::dialog_closable(", "PopupItem::new(", "Popover::new(") }
  $in_test = 1 if /^\s*#\[cfg\(test\)\]/; if ($in_test) { $in_test = 0, close ARGV if eof; next }
  if (/^\s*\/\//) { close ARGV if eof; next }
  for my $s (@sinks) { my $from = 0;
    while ((my $at = index($_, $s, $from)) >= 0) { $from = $at + length $s;
      next if $s =~ /^[A-Za-z]/ && $at > 0 && substr($_, $at - 1, 1) =~ /\w/;
      my $rest = substr($_, $from);
      next if $s eq "text(" && $rest !~ /^\s*("|format!\(|if )/;
      my ($depth, $n, $i) = (1, 0, 0);
      while ($i < length $rest) { my $c = substr($rest, $i, 1);
        if ($c eq "(") { $depth++ } elsif ($c eq ")") { last if --$depth == 0 }
        elsif ($c eq "\"") { my $start = $i; my $lit = ""; $i++;
          while ($i < length $rest) { my $d = substr($rest, $i, 1);
            if ($d eq "\\") { $lit .= substr($rest, ++$i, 1) } elsif ($d eq "\"") { last } else { $lit .= $d } $i++ }
          my $before = substr($rest, 0, $start); $before =~ s/\s+$//;
          my $not_words = $before =~ /(=|keycap\(|label\()$/;
          print "$ARGV:$.: \"$lit\"\n" if !($n == 0 && $id_first{$s}) && !$not_words && $lit =~ /\p{L}/ && $lit ne "Esc" && $lit !~ /^\{/;
          $n++ }
        $i++ } } }
  close ARGV if eof;')
[ -z "$english" ] || fail "English written into the interface: add it to crates/i18n/locales/en.ftl and use reader_i18n::t" "$english"

# 4. One Rune: every anomalyco/rune dependency names the same rev.
revs=$(git grep -h -o -E 'anomalyco/rune"?, rev = "[0-9a-f]+' -- '*Cargo.toml' | sed 's/.*rev = "//' | sort -u)
[ "$(printf '%s\n' "$revs" | grep -c .)" -le 1 ] || fail "more than one Rune rev" "$revs"

# 5. No build output, and no benchmarks, tracked.
built=$(git ls-files | grep -E '(^|/)(target|dist)/|\.(o|a|rlib|dylib|so|dll|exe|pdb)$')
[ -z "$built" ] || fail "build output tracked" "$built"
bench=$(git ls-files | grep -i -E '(^|/)bench(es)?/|(^|/)scripts/[^/]*bench')
[ -z "$bench" ] || fail "benchmarks tracked" "$bench"

# 6. The mobile apps' words are what scripts/mobile-strings.sh makes of the locales (its stamp).
. scripts/mobile-sum.sh
[ "$(mobile_sum)" = "$(cat apps/mobile-strings.sum 2>/dev/null)" ] || fail "the mobile apps' strings are out of date with crates/i18n/locales" "scripts/mobile-strings.sh"

# 7. The mobile apps' colours are what scripts/mobile-theme.sh makes of Rune's theme, at Cargo.lock's rev (its stamp).
[ "$(mobile_theme_sum)" = "$(cat apps/mobile-theme.sum 2>/dev/null)" ] || fail "the mobile apps' colours are out of date with Rune's theme" "scripts/mobile-theme.sh"

# 8. Adobe's PDF editor isn't named anywhere in the tree (code, comments, tests, docs, scripts),
# any case; vendor/ (others' code) and binary files (a PDF's own producer string) aside. The
# pattern is spelled so this line doesn't match itself.
named=$(git grep -n -i -I -E 'acro[b]at' -- . ':!vendor')
[ -z "$named" ] || fail "Adobe's PDF editor named (AGENTS.md: say what the behaviour is, or name another app)" "$named"

# 9. The product's former name isn't named anywhere in the tree (code, comments, tests, docs,
# scripts), any case, binary files too; the pattern is spelled so this line doesn't match itself.
old=$( { git grep -I -i -l -E 'derr[i]nger' -- .; git grep -a -i -l -E 'derr[i]nger' -- .; } | sort -u)
[ -z "$old" ] || fail "the product's former name in the tree" "$old"

# 10. tear/ (outside the workspace) builds the core with the root's patched engine crates: every
# vendor/ patch the root makes is made there too, for each crate tear/Cargo.lock has.
for c in $(sed -n 's/^\([a-z0-9_-]*\) = { path = "vendor\/.*/\1/p' Cargo.toml); do
  grep -q "^name = \"$c\"$" tear/Cargo.lock || continue
  grep -q "^$c = { path = \"\.\./vendor/$c\" }" tear/Cargo.toml || fail "tear/Cargo.toml doesn't patch $c as the root does"
done

# 11. One Psychoscript: every anomalyco/psychoscript dependency names the same rev (reader-js's,
# and a precompiled prelude's build must match it).
ps=$(git grep -h -o -E 'anomalyco/psychoscript"?, rev = "[0-9a-f]+' -- '*Cargo.toml' | sed 's/.*rev = "//' | sort -u)
[ "$(printf '%s\n' "$ps" | grep -c .)" -le 1 ] || fail "more than one Psychoscript rev" "$ps"

# 12. The browser app never carries OCR: text recognition is its own module (crates/ocr-wasm),
# fetched when it is asked for, and its models are downloaded from the release service, never
# tracked. The offline list must leave the module and models to the worker.
browser_ocr=$(cargo tree -q -p reader-desktop --no-default-features --target wasm32-unknown-unknown -e normal,build --prefix none 2>&1 |
  grep -E '^(reader-ocr|reader-ocr-wasm|rten|rten-[a-z0-9-]+) ')
[ -z "$browser_ocr" ] || fail "the browser build depends on OCR" "$browser_ocr"
models=$(git ls-files | grep -E '\.(onnx|onnx\.br|rten)$')
[ -z "$models" ] || fail "model binaries tracked" "$models"
served=$(grep -c 'rel.parts\[0\] in ("ocr", "models")' scripts/web.sh || true)
[ "$served" -ge 1 ] || fail "scripts/web.sh's offline list doesn't exclude the OCR module and models" "served() in scripts/web.sh"

# 13. GitHub Releases and the app read the same concise notes.
pkg_version() {
  awk '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 } p && /^version = "/ { gsub(/^version = "|"$/, ""); print; exit }' "$1"
}
version=$(pkg_version apps/desktop/Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $version = "$(pkg_version apps/cli/Cargo.toml)" ]] ||
  fail "apps/desktop and apps/cli must have the same X.Y.Z version"
[ -s "docs/releases/$version.md" ] || fail "missing or empty release notes: docs/releases/$version.md"
[ "$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' packaging/*.metainfo.xml | head -1)" = "$version" ] ||
  fail "metainfo's first release is not $version"
notes=$(perl -CSD -e '
  my $brand = shift;
  for my $file (glob "docs/releases/*.md") {
    die "$file: expected X.Y.Z.md\n" unless $file =~ m{/\d+\.\d+\.\d+\.md$};
    open my $fh, "<", $file or die "$file: $!\n";
    my ($title, $sections, $bullets) = (0, 0, 0);
    while (<$fh>) {
      s/\s+$//;
      next if /^$/;
      my $where = "$file:$.";
      die "$where: prohibited name\n" if /(?:\Q$brand\E|acro[b]at|derr[i]nger)/i;
      die "$where: no emoji\n" if /[\p{Extended_Pictographic}\p{Regional_Indicator}\x{FE0F}\x{20E3}]/;
      die "$where: no commit dumps\n" if m{\b[0-9a-f]{7,64}\b|/(?:commit|compare)/|^- (?:Merge pull request|git log|Full Changelog)\b}i;
      if (!$title) {
        die "$where: expected # title (up to 60 characters)\n" unless /^# \S.{0,59}$/;
        $title = 1;
      } elsif (/^## \S.{0,59}$/) {
        die "$where: section has no bullets\n" if $sections && !$bullets;
        ++$sections;
        $bullets = 0;
      } elsif ($sections && /^- \S.{0,139}$/) {
        ++$bullets;
      } else {
        die "$where: expected ## heading (up to 60 characters) or - bullet (up to 140)\n";
      }
      die "$where: limit of four sections with four bullets each\n" if $sections > 4 || $bullets > 4;
    }
    close $fh;
    die "$file: each release needs sections with bullets\n" unless $bullets;
  }' "$name" 2>&1) || fail "release notes" "$notes"

# 14. One integration test binary per crate (workspace and tear/, excluding vendor/): every Cargo
# integration test target links the crate graph again, multiplying link time and target/ size.
# New integration tests belong as modules under tests/it/main.rs (or tear/tests/pbt/main.rs).
test_sprawl=$(perl -e '
  use File::Find;
  sub norm {
    my ($p) = @_;
    $p =~ s{\\}{/}g;
    $p =~ s{/+}{/}g;
    1 while $p =~ s{(?:^|/)\./}{/};
    $p =~ s{^/}{};
    $p =~ s{^\./}{};
    return $p;
  }
  my @manifests;
  find({
    wanted => sub {
      if (-d $_ && $_ ne "." && (/^\./ || /^(?:vendor|target(?:[-_].*)?|node_modules)$/)) {
        $File::Find::prune = 1;
        return;
      }
      push @manifests, $File::Find::name if $_ eq "Cargo.toml";
    },
  }, ".");
  for my $m (sort @manifests) {
    (my $dir = $m) =~ s{/Cargo\.toml$}{};
    $dir =~ s{^\./}{};
    my $tdir = $dir eq "." ? "tests" : "$dir/tests";
    my $autotests = 1;
    my @explicit_tests;
    if (open my $h, "<", $m) {
      my $section = "";
      my $cur;
      my $in_inline_test;
      my $inline_buf = "";
      my $flush_inline = sub {
        while ($inline_buf =~ /\{([^}]*)\}/g) {
          my $body = $1;
          my %t;
          $t{name} = defined $1 ? $1 : $2 if $body =~ /\bname\s*=\s*(?:"([^"]+)"|\x27([^\x27]+)\x27)/;
          $t{path} = defined $1 ? $1 : $2 if $body =~ /\bpath\s*=\s*(?:"([^"]+)"|\x27([^\x27]+)\x27)/;
          push @explicit_tests, \%t;
        }
        $in_inline_test = 0;
        $inline_buf = "";
      };
      while (<$h>) {
        s/^((?:[^"\x27#]|"[^"]*"|\x27[^\x27]*\x27)*)#.*/$1/;
        if ($in_inline_test) {
          $inline_buf .= " " . $_;
          $flush_inline->() if $inline_buf =~ /\]/;
          next;
        }
        if (/^\s*\[\[\s*test\s*\]\]\s*$/) {
          $section = "test";
          $cur = {};
          push @explicit_tests, $cur;
        } elsif (/^\s*\[\[\s*([^\[\]]+?)\s*\]\]\s*$/) {
          $section = $1;
          undef $cur;
        } elsif (/^\s*\[\s*([^\[\]]+?)\s*\]\s*$/) {
          $section = $1;
          undef $cur;
        } elsif ($section eq "" && /^\s*test\s*=\s*\[(.*)$/) {
          $in_inline_test = 1;
          $inline_buf = $1;
          $flush_inline->() if $inline_buf =~ /\]/;
        } elsif ($section eq "package" && /^\s*autotests\s*=\s*false\b/) {
          $autotests = 0;
        } elsif ($cur && /^\s*(name|path)\s*=\s*(?:"([^"]+)"|\x27([^\x27]+)\x27)/) {
          $cur->{$1} = defined $2 ? $2 : $3;
        }
      }
    }
    my %bins;
    if ($autotests && -d $tdir) {
      for my $f (sort glob("$tdir/*.rs"), sort glob("$tdir/*/main.rs")) {
        $bins{norm($f)} = 1;
      }
    }
    for my $t (@explicit_tests) {
      if (defined $t->{path}) {
        my $p = $dir eq "." ? $t->{path} : "$dir/$t->{path}";
        $bins{norm($p)} = 1;
      } elsif (defined $t->{name}) {
        my $p1 = norm("$tdir/$t->{name}.rs");
        my $p2 = norm("$tdir/$t->{name}/main.rs");
        my $p = -f $p1 ? $p1 : (-f $p2 ? $p2 : "$m:[[test]] name=$t->{name}");
        $bins{$p} = 1;
      } else {
        $bins{"$m:[[test]]#" . scalar(keys %bins)} = 1;
      }
    }
    my @list = sort keys %bins;
    if (@list > 1) {
      print "$dir: " . scalar(@list) . " integration test binaries (" . join(", ", @list) . ")\n";
    }
  }
')
[ -z "$test_sprawl" ] || fail "more than one integration test binary in a crate (fold into tests/it/main.rs or tear/tests/pbt/main.rs)" "$test_sprawl"

[ "$fails" -eq 0 ] && echo "guardrails: ok" || { echo "guardrails: $fails failed"; exit 1; }
