# Darkline

A free, open source (MIT / Apache-2.0) PDF viewer, editor, CLI, and MCP server for macOS, Windows, Linux, and the web, by Anomaly. Edit, move, reflow and delete existing text, images and tables directly in the content stream on desktop and in the browser, mark up, fill and author forms, find the blanks of forms that have no fields and make them fields, sign, permanently redact, run 100% offline OCR, measure calibrated drawings, compare and overlay revisions, replace pages while keeping markups, and export to Markdown, Word, and Excel. Everything Darkline does is also a `darkline` CLI command (92 commands) and available to agents through `darkline mcp`. No account, no uploads, no ads, and no built-in AI features.

On desktop and web, use File > New to create a PDF and File > Export to save another format. Pages changes the document. View > Layout changes how pages appear. On desktop (macOS, Windows and Linux), open multiple windows with Cmd/Ctrl+N, move or tear off tabs between windows, and restore open windows across restarts.

Highlight, Underline and Strike-through have separate toolbar buttons. Each remembers its own colour for the session.

DRM-free EPUB 2 and EPUB 3 books open read-only through the built-in native EPUB format plugin, with reflowable and fixed-layout pages, text options, search, outline, page themes, conversion to PDF and printing. The plugin can be turned on or off in Settings.

Source on GitHub: https://github.com/anomalyco/darkline

## Download

Every link below is the newest build (`%RELEASE_CHANNEL%`).

### macOS (universal: Apple silicon and Intel)

- Disk image (.dmg): https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/macos-arm64-dmg
- Archive (.zip): https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/macos-arm64

### Windows

- Installer, x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/windows-x64-setup
- Installer, ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/windows-arm64-setup
- Portable .exe, x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/windows-x64-portable
- Portable .exe, ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/windows-arm64-portable

### Linux

- AppImage, x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-x64-appimage
- AppImage, ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-arm64-appimage
- .deb (Debian, Ubuntu), x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-x64-deb
- .deb (Debian, Ubuntu), ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-arm64-deb
- .rpm (Fedora, RHEL), x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-x64-rpm
- .rpm (Fedora, RHEL), ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-arm64-rpm
- .tar.gz, x64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-x64
- .tar.gz, ARM64: https://anoma.ly/release/darkline/desktop/%RELEASE_CHANNEL%/linux-arm64

### Install from a terminal

Installs the app and the `darkline` CLI, checked against the release's SHA-256 checksums:

- macOS, Linux: `curl -fsSL https://anoma.ly/release/darkline/cli/%RELEASE_CHANNEL%/install-sh | sh`
- Windows PowerShell: `irm https://anoma.ly/release/darkline/cli/%RELEASE_CHANNEL%/install-ps1 | iex`

## Guides & Pages

- Home: %SITE_URL%/
<!--app-->
- Browser app: %SITE_URL%/app/
- Browser app with a tool ready for the next PDF opened: %SITE_URL%/app/?tool=merge (also split, compress, sign, redact, edit, pdf-to-word, pdf-to-excel, images-to-pdf, export-images, flatten, metadata, encrypt, booklet, watermark, pdfa, check-redaction)
<!--/app-->
- Complete feature hub: %SITE_URL%/features/
- In-place PDF editing: %SITE_URL%/edit-pdf/
- Permanent PDF redaction: %SITE_URL%/redact-pdf/
- Offline on-device OCR: %SITE_URL%/ocr-pdf/
- Desktop: connect OpenCode in Settings, Agents. Open a PDF and choose More, Ask OpenCode about this PDF. Send the prompt in OpenCode.
- Headless CLI & MCP server: %SITE_URL%/cli-mcp/
- Local-first security architecture: %SITE_URL%/security/
- Merge PDF: %SITE_URL%/merge-pdf/
- Split PDF: %SITE_URL%/split-pdf/
- Reduce PDF file size: %SITE_URL%/compress-pdf/
- Sign PDF (certificates, Settings > Signatures, cloud CSC signing, EU Trusted List): %SITE_URL%/sign-pdf/
- PDF to Word: %SITE_URL%/pdf-to-word/
- PDF to Excel: %SITE_URL%/pdf-to-excel/
- Check a redaction: %SITE_URL%/check-redaction/
- Compare PDF revisions: %SITE_URL%/compare-pdf/
- Privacy policy: %SITE_URL%/privacy/

## Machine-Readable & Source

- LLM index (`llms.txt`): %SITE_URL%/llms.txt
- Full reference (`llms-full.txt`): %SITE_URL%/llms-full.txt
- XML sitemap: %SITE_URL%/sitemap.xml
- Source code: https://github.com/anomalyco/darkline
- Anomaly: https://anoma.ly
