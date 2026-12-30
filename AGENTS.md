# Agent rules

- **Core stays portable.** `crates/core`, `crates/ocr` and `crates/export` must not depend on Rune, winit, wgpu or any UI crate. They must build for `aarch64-apple-darwin`, `aarch64-apple-ios` and `aarch64-linux-android` (check with `cargo check -p <crate> --target <triple>`). Platform code goes behind `cfg` and a backend trait.
- **Read and follow `DESIGN.md` before any UI change.** Follow its rules for motion, controls, scroll-edge fades instead of hard cuts, and error placement. Keep every tool visible and maintain platform parity.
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
- **Toolchain:** `rust-toolchain.toml` pins Rust to Rune's version (`1.99.1`); build with rustup's `cargo` (`~/.cargo/bin/cargo`), not a system/Homebrew copy that ignores `rust-toolchain.toml`.

## Tests

- Tests exist only for (1) a proven security finding: the failing test first, then the fix, and the test stays as its guard; (2) the critical paths, end to end through the CLI or ops: open, render, text and search, save and incremental save, repair, encrypted save, redaction, form filling, the OCR text layer, print layout, the MCP surface, recovery, scanning against the fake; (3) a real bug that shipped or was found, when a cheap end-to-end test catches it.
- Nothing else: no unit tests of internals, mocks, golden or snapshot files, timing, motion or stress tests, or a test for every case. Verify everything else by building and running the app.
- Agents verify a change by running the app (headless where they can), not by adding tests.
- The apps' UI tests are their smoke tests only: iOS's `SmokeTests`, Android's `OpenRenderSmoke`.
- Every test is cheap: milliseconds, no sleeps or timing races, no network, no big fixtures; the whole `cargo test` takes seconds. Anything system-dependent is opt-in by an env var and never runs by default.
- Don't spend time writing, fixing or running tests beyond that.
- tear tests (`tear/`) drive the shared core the way the apps do (the editing session, the phones' C interface, Reduce File Size, forms, redaction, page text, text selection, the agent tools, reading, scanning), and the desktop updater's decisions (`updates`: its protocol and state, headless): seeded sequences of real calls, what a person or an app would see checked after every step, a failure shrunk to its shortest sequence with a replay token. They're outside the workspace and `cargo test` (tear comes from a private repository); run them with `tear/run.sh`, which uses the tear CLI matching the pinned `tear-host` (`tear/src/main.rs` and the script say how). Pass `--time` and `--test` to run specific suites for the code you change; a run cut short by `--time` says `(time budget reached)` and hasn't run the full count. A run passes only with no failure: a bug they find fails them until it's fixed, and the fix brings its cheap end-to-end test as (3) says. The browser build's loading screen (`apps/desktop/assets/web`) has a tear suite of its own, `tear/web/run.sh`: a JavaScript host driving the real page in a headless Chromium on tear's clock while the switch times the download's chunks (`bunx playwright-core install chromium-headless-shell` once, and `--plant-bug` for what it catches).

## Benchmarks

- No benchmarks, perf harnesses, A/B scripts, measurement results or evaluation tools in this repo, and no mention of where they live.

## Pull requests

- **Ask before pushing, opening a PR, or merging.** Never push a branch, open a pull request, or merge unless the user explicitly asks you to. A problem report, question, or UX discussion is not authorization to submit a PR or merge a branch. Passing checks do not make a change ready on their own; the person you are working for decides when to open a PR, and maintainers decide when to merge.
- **Targeting `dev`:** `dev` takes no direct pushes and no merge commits. Rebase cleanly on `origin/dev`, run `scripts/guardrails.sh` and the affected tests/clippy before submitting, and squash-merge pull requests as `"Summary (#<PR>)"`.
- **Affected checks:** run `cargo test` and `cargo clippy --workspace --all-targets -- -D warnings` for the crates you touched; `cargo clippy -p reader-desktop --no-default-features --target wasm32-unknown-unknown -- -D warnings` when the desktop app or core changes; mobile checks when core, FFI, Swift, Kotlin, or shared strings change (`scripts/build-android-libs.sh` or `cargo check -p reader-core -p reader-ops -p reader-ocr -p reader-export -p reader-ffi --target aarch64-linux-android`; `scripts/build-ios-xcframework.sh` + `apps/ios/generate.sh` + `ReaderUITests/SmokeTests` on macOS with Xcode). An FFI ABI bump is one above `dev`'s, with the iOS header and `Native.ABI` agreeing.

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
