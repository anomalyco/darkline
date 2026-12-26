# Agent rules

- **Core stays portable.** `crates/core`, `crates/ocr` and `crates/export` must not depend on Rune, winit, wgpu or any UI crate. They must build for `aarch64-apple-darwin`, `aarch64-apple-ios` and `aarch64-linux-android` (check with `cargo check -p <crate> --target <triple>`). Platform code goes behind `cfg` and a backend trait.
- **UI work follows `DESIGN.md`.**
- **The app is thin.** `apps/desktop` turns core output into Rune views and input into core calls. PDF logic does not live in the app.
- **No spec files or technical documentation in the repo; the code is the spec.** Plans go in `docs/plans.md`. Explain non-obvious code with comments at the code. Document only what the code can't say (the why, a non-obvious constraint, a measured trade-off), as a comment where it's implemented, with the key number where it matters; never a separate decisions file.
- **Headless first.** Everything the app can do must be callable without a UI, through `reader-core`, and reachable from the CLI (`apps/cli`, no Rune dependency). CLI conventions (JSON schemas `reader.<name>/<n>`, page ranges, exit codes) live in `apps/cli`.
- **No hidden or CLI-only tools.** Every user-facing capability in `reader-ops` or `apps/cli` must be reachable in visible app UI (menus, Tools surface, toolbar customizer) in the same change—never CLI-only and never command-palette-only.
- **Platform parity (Desktop, Web, iOS, Android).** Never diverge capabilities across Desktop, Web (`wasm32`), iOS and Android, and never leave empty no-op stubs on one target when implementing a feature on another. True OS-API exclusions require an explicit comment at the code and a line in `docs/plans.md`.
- **Keep `site/` aligned.** Update affected `site/*.html`, `site/index.md` and `site/llms-full.txt` in the same change: factual, concise, no marketing taglines, no prose dashes, no cards.
- **No AI features** in the product: no summarising, no chat, no model calls.
- **Formats may carry a version; bump it, and add handling for older versions, only for breaking changes after the first public release.**
- **Speed is the product.** Measure open time, first-page time, render time and memory and put the numbers in the commit message. No regression without saying so.
- **Rust only.** Native libraries are allowed only behind a backend trait, with the reason in a comment where it's used.
- **Deferred on purpose:** when something is deliberately left for later, add a line to `docs/plans.md` (what, why, the date, what would bring it back); remove it when it's done.
- **Toolchain:** `rust-toolchain.toml` pins Rust to Rune's version; build with rustup's `cargo`, not Homebrew's. On the M5 a non-interactive shell finds Homebrew's `cargo` (1.95, which ignores `rust-toolchain.toml`) first: run `export PATH=$HOME/.cargo/bin:$PATH` or call `~/.cargo/bin/cargo`, and check `cargo --version` says 1.99. The workspace's `rust-version` (1.99.1) makes an older cargo stop with an error rather than build and lint with its own version.

## Tests

- Tests exist only for (1) a proven security finding: the failing test first, then the fix, and the test stays as its guard; (2) the critical paths, end to end through the CLI or ops: open, render, text and search, save and incremental save, repair, encrypted save, redaction, form filling, the OCR text layer, print layout, the MCP surface, recovery, scanning against the fake; (3) a real bug that shipped or was found, when a cheap end-to-end test catches it.
- Nothing else: no unit tests of internals, mocks, golden or snapshot files, timing, motion or stress tests, or a test for every case. Verify everything else by building and running the app.
- Agents verify a change by running the app (headless where they can), not by adding tests.
- The apps' UI tests are their smoke tests only: iOS's `SmokeTests`, Android's `OpenRenderSmoke`.
- Every test is cheap: milliseconds, no sleeps or timing races, no network, no big fixtures; the whole `cargo test` takes seconds. Anything system-dependent is opt-in by an env var and never runs by default.
- Don't spend time writing, fixing or running tests beyond that.
- tear tests (`tear/`) drive the shared core the way the apps do (the editing session, the phones' C interface, Reduce File Size, forms, redaction, page text, text selection, the agent tools, reading, scanning), and the desktop updater's decisions (`updates`: its protocol and state, headless): seeded sequences of real calls, what a person or an app would see checked after every step, a failure shrunk to its shortest sequence with a replay token. They're outside the workspace and `cargo test` (tear comes from a private repository); run them with `tear/run.sh`, which uses the tear CLI matching the pinned `tear-host` (`tear/src/main.rs` and the script say how). The whole suite at its 1000 runs takes about 10 minutes on the M4: run it in the background, or pass `--time` (`--time 8m` under a 10-minute tool timeout) and `--test` to fit a call; a run `--time` cut short says `(time budget reached)` and hasn't run the full count. Run the ones for the code you change. A run passes only with no failure: a bug they find fails them until it's fixed, and the fix brings its cheap end-to-end test as (3) says. The browser build's loading screen (`apps/desktop/assets/web`) has a tear suite of its own, `tear/web/run.sh`: a JavaScript host, since the page is JavaScript, driving the real page in a headless Chromium on tear's clock while the switch times the download's chunks (`bunx playwright-core install chromium-headless-shell` once, and `--plant-bug` for what it catches).

## Benchmarks

- No benchmarks, perf harnesses, A/B scripts, measurement results or evaluation tools in this repo, and no mention of where they live.

## Merging

- Rust builds, tests, clippy and corpus runs go on `linux` or `mac-mini` (and the M4 through `scripts/m4-run.sh` when no timing runs there). The M5 is for Xcode, simulators, real Mac windows and owner builds only.
- Every machine's `~/.cargo/config.toml` (Windows: `%USERPROFILE%\.cargo\config.toml`) sets `[build] rustc-wrapper = "sccache"`, with the cache sized to the disk (Linux 60 GiB, the mini 25, Windows 15, the M4 100); `sccache --show-stats` shows its hits.
- Linux has no `libxkbcommon-dev`: Rune's `xkbcommon` links `libxkbcommon` at build time, and `~/.cargo/config.toml`'s `[env] LIBRARY_PATH` points the linker at the one dev link in `~/.local/xkbdev/root/usr/lib/x86_64-linux-gnu`. Don't set `LIBRARY_PATH` yourself (it replaces that path; append to it if you must), and never keep such links under a `target/`.
- The M4's checkout is `~/workspace/pdf-reader` (its corpus at `corpus/`, linked to `~/bench.noindex/reader/corpus`); build and test there only through `scripts/m4-run.sh`, which waits for timings and keeps a warm target per branch family.
- On shared machines, stop only processes you started, by the PID you got when you started them. Never stop processes by name (`taskkill /IM`, `pkill -f`, `Stop-Process -Name`), and never use `taskkill /T` on a PID you didn't start.
- Merge your own branch when it's ready, through a pull request: `dev` takes no direct pushes and no merge commits. Rebase on `origin/dev`, run the tests your change affects and `scripts/guardrails.sh`, push the branch and open a PR; once its CI passes, squash-merge it as "Summary (#<PR>)" and delete the branch. If `dev` moves and the PR conflicts, rebase, rerun those tests and push again. Branches waiting for the owner's review never merge themselves.
- Affected tests: `cargo test` and clippy for the crates you touched; the mobile builds when core or FFI changes, which compile C (`aws-lc-sys`) and so need each target's C compiler: Android through `scripts/build-android-libs.sh`, or `cargo check -p reader-core -p reader-ops -p reader-ocr -p reader-export -p reader-ffi --target aarch64-linux-android` with `CC_aarch64_linux_android` set to the NDK's `aarch64-linux-android29-clang`; iOS on a Mac with Xcode through `scripts/build-ios-xcframework.sh` (a plain `cargo check --target aarch64-apple-ios` on Linux, which has no iOS SDK, fails); the browser build's clippy (below) when the desktop app or core changes; the app's build when Swift, Kotlin or shared strings change. An ABI bump is one above `dev`'s, the iOS header and `Native.ABI` agreeing.
- iOS: before merging, run `SmokeTests` on the gate's two simulators, both on the iOS 26.3.1 runtime: iPhone 17e (`385A79A5-3009-442B-A326-8925944F0019`) and iPad Pro 13-inch (M5) (`F352FEC6-711A-430C-BAC3-0652349297DF`). Name them by UDID, since the M5 also has an iPhone 17e and an iPad on iOS 27. Take the simulators' lock for the test run (`scripts/sim-lock.sh`, which the full gate takes too): another run's install on them kills yours. From the checkout's root: `sh scripts/build-ios-xcframework.sh && sh apps/ios/generate.sh && sh scripts/sim-lock.sh xcodebuild test -project apps/ios/Reader.xcodeproj -scheme Reader -only-testing:ReaderUITests/SmokeTests -destination id=385A79A5-3009-442B-A326-8925944F0019 -destination id=F352FEC6-711A-430C-BAC3-0652349297DF`.
- The full gate runs on `dev` every ten merges or so (at most every 45 minutes): guardrails, `cargo clippy --workspace --all-targets --release -- -D warnings` and `cargo test --workspace --release` on Linux, macOS and Windows, the browser build's features on Linux (`cargo clippy -p reader-desktop --no-default-features --target wasm32-unknown-unknown -- -D warnings`), the iOS build, and `SmokeTests` alone (`-only-testing:ReaderUITests/SmokeTests`) on the iPhone 17e and the iPad. A failure is bisected over that window and its merge reverted or fixed forward. Each pass moves `origin/green` to the commit that passed (the one branch force-pushed, a pointer only); owner builds and betas come from it.
- Warm builds: keep one long-lived `CARGO_TARGET_DIR` per agent and machine (`~/.cache/darkline-target/<agent>`) rather than a fresh `target/` per worktree,
  and set `RUSTC_WRAPPER=sccache` (installed on every machine) so each crate compiles once per machine.
- Rust builds and tests: `linux`, `mac-mini`, or `macbook-m4` through `scripts/m4-run.sh` (it yields to timing runs).
- Release dispatches ship `dev`-channel builds; the public site and installers serve `stable`, which a person releases by hand (`.github/workflows/release.yml`'s header says how).

## Naming

The product's name is **Darkline**, and it appears only in these places:

1. `apps/desktop/src/brand.rs`: `NAME` (window title, app menu, bundle and package names) and
   `BUNDLE_ID` (macOS bundle identifier, Linux app id, and the folder id for config, state and
   caches).
2. `apps/cli/Cargo.toml`: `[[bin]] name = "darkline"`.
3. `README.md`: the title, and the command in its examples.
4. `packaging/ly.anoma.Darkline.metainfo.xml` and `packaging/ly.anoma.Darkline.desktop`: the
   upstream Flatpak/AppStream metadata (Flathub requires the reverse-DNS app ID in the filenames
   and entries).

Everything else stays generic and technical: crates are `reader-*`, modules and types say what
they are (`Document`, `PageRenderer`, `TextPage`), JSON schemas are `reader.<name>/<n>`,
error codes are plain words, and environment variables use the fixed prefix `READER_`
(`brand::ENV_PREFIX`: `READER_TRACE`, `READER_GPU`). Scripts read the name from `brand.rs`
instead of spelling it.

**Rename checklist:** change `NAME` and `BUNDLE_ID` in `brand.rs`, the `[[bin]] name`, the
README, and the two `packaging/ly.anoma.*` files; then `rg -i <old name>` should find nothing else.

**Don't name Adobe's PDF editor** in code, comments, tests, docs, scripts, commit messages or branch
names: say what the behaviour is, or name another app (Preview, Evince, Word) where a precedent matters.
`scripts/guardrails.sh` checks the tree (`vendor/` and binary files aside).

## Release notes

Keep the desktop and CLI versions equal. For each version write `docs/releases/<version>.md`:
one `# title`, then up to four `##` sections of one to four `- ` bullets each. Use plain language
for people using the app, no commit dumps or emoji. `scripts/guardrails.sh` caps headings at 60
characters and bullets at 140. GitHub Releases and the in-app What’s new screen share this file.
Update the first `<release>` entry in `packaging/ly.anoma.Darkline.metainfo.xml` to match the same
version and date; `scripts/guardrails.sh` checks it.
