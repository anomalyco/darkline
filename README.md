<p align="center">
  <a href="https://anoma.ly/darkline/">
    <img src="site/brand/icon.svg" alt="Darkline icon" width="84" height="84" />
  </a>
</p>

<p align="center">
  <a href="https://anoma.ly/darkline/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="site/brand/wordmark-tight-light.svg" />
      <source media="(prefers-color-scheme: light)" srcset="site/brand/wordmark-tight-ink.svg" />
      <img src="site/brand/wordmark-tight-ink.svg" alt="Darkline" height="44" />
    </picture>
  </a>
</p>

<p align="center">
  A free, open source, local-first PDF reader, editor, CLI, and MCP server built in Rust on <a href="https://github.com/anomalyco/rune">Rune</a>.<br />
  No account. No subscription. No uploads. No built-in AI features.
</p>

<p align="center">
  <a href="https://anoma.ly/darkline/"><strong>Website</strong></a> ·
  <a href="https://anoma.ly/darkline/app/"><strong>Open in Browser</strong></a> ·
  <a href="https://github.com/anomalyco/darkline/releases/latest"><strong>Download</strong></a> ·
  <a href="https://anoma.ly/darkline/features/"><strong>Features</strong></a> ·
  <a href="https://anoma.ly/darkline/cli-mcp/"><strong>CLI &amp; MCP</strong></a> ·
  <a href="https://anoma.ly/darkline/security/"><strong>Security</strong></a>
</p>

---

## Download & Install

- **Website & direct installers:** [anoma.ly/darkline](https://anoma.ly/darkline/)
- **All release binaries (macOS, Windows, Linux):** [GitHub Releases](https://github.com/anomalyco/darkline/releases/latest)
- **Zero-install browser app (local WebAssembly, files stay on your device):** [anoma.ly/darkline/app](https://anoma.ly/darkline/app/)

### Homebrew (macOS & Linux)

```sh
brew install --cask darkline   # desktop app (macOS)
brew install darkline-cli      # headless CLI
```

### Terminal Install (App + `darkline` CLI, checksum-verified)

macOS & Linux:

```sh
curl -fsSL https://anoma.ly/release/darkline/cli/stable/install-sh | sh
```

Windows (PowerShell):

```powershell
irm https://anoma.ly/release/darkline/cli/stable/install-ps1 | iex
```

Direct desktop downloads:
- **macOS (universal Apple silicon & Intel):** [`.dmg`](https://anoma.ly/release/darkline/desktop/stable/macos-arm64-dmg) · [`.zip`](https://anoma.ly/release/darkline/desktop/stable/macos-arm64)
- **Windows:** [x64 installer](https://anoma.ly/release/darkline/desktop/stable/windows-x64-setup) · [ARM64 installer](https://anoma.ly/release/darkline/desktop/stable/windows-arm64-setup) · [x64 portable](https://anoma.ly/release/darkline/desktop/stable/windows-x64-portable) · [ARM64 portable](https://anoma.ly/release/darkline/desktop/stable/windows-arm64-portable)
- **Linux:** [x64 AppImage](https://anoma.ly/release/darkline/desktop/stable/linux-x64-appimage) · [ARM64 AppImage](https://anoma.ly/release/darkline/desktop/stable/linux-arm64-appimage) · [x64 `.deb`](https://anoma.ly/release/darkline/desktop/stable/linux-x64-deb) · [ARM64 `.deb`](https://anoma.ly/release/darkline/desktop/stable/linux-arm64-deb) · [x64 `.rpm`](https://anoma.ly/release/darkline/desktop/stable/linux-x64-rpm) · [ARM64 `.rpm`](https://anoma.ly/release/darkline/desktop/stable/linux-arm64-rpm)

## What Darkline Does

- **Fast native rendering:** GPU and CPU tile rendering (`READER_GPU=0` for CPU tiles), horizontal or vertical tabs with tab groups, Split View, Read Mode, Dark Pages, SyncTeX forward and inverse search, bookmarks, PDF layers (OCG), and interactive 3D/media annotations.
- **Real in-place editing & markup:** Edit original PDF text directly inside content streams, move/replace/copy images, add auto-fit text boxes, draw lines/arrows/rectangles/ellipses/freehand, highlight/underline/strikeout, attach notes, add stamps and signatures, and assemble pages (merge, split, reorder, rotate, crop, Bates number, compress, repair, AES-256 encrypt).
- **Permanent redaction:** Removes underlying text, vector paths, and raster pixels instead of drawing an opaque rectangle on top.
- **Offline OCR & structured export:** Local text recognition for scans and images, plus fast Markdown, plain text, Word (`.docx`), Excel (`.xlsx`), and JSON (`reader.flow/1`) export.
- **Forms & certificate signatures:** Fill, author, and flatten AcroForms; sign and verify PAdES B-B/B-T/B-LT/B-LTA signatures with PKCS#12, PEM, OS key stores, or PKCS#11 smart cards and hardware tokens.
- **CLI, MCP server & local plugins:** Everything the app does is also a command (`darkline`) with versioned JSON schemas (`--json`) and an opt-in local MCP server (`darkline mcp`) for scripts and coding agents, plus isolated zero-network local plugins (`plugin.toml`).

## Build

Rust comes from `rust-toolchain.toml`; use rustup's `cargo`. On Linux, linking needs `libxkbcommon-dev` (and X11 needs `libxkbcommon-x11-0` at run time).

```sh
cargo build --release
scripts/fetch-corpus.sh   # optional: test PDFs into corpus/
```

With [Nix](https://nixos.org) (flakes), `nix build` makes the app and the CLI, `nix build .#cli` the CLI alone, and `nix develop` opens a shell with the toolchain.

## Run

```sh
target/release/reader-desktop file.pdf other.pdf   # the app; READER_GPU=0 draws with CPU tiles
target/release/darkline info file.pdf --json      # the CLI; darkline --help lists every command
target/release/darkline sign file.pdf --cert signer.p12 --password-stdin -o signed.pdf
target/release/darkline verify signed.pdf --json  # checks signer trust against local system roots
nix run . -- file.pdf                             # the app, built by Nix
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
