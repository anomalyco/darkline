# The app and the CLI, or the CLI alone (withDesktop = false). Names and the version are read from
# where they are spelled (AGENTS.md, "Naming"). Built without READER_VERSION, so it's a source
# build to the updater: it never checks for updates, which Nix makes instead.
{
  lib,
  stdenv,
  rustPlatform,
  makeBinaryWrapper,
  pkg-config,
  alsa-lib,
  aws-lc,
  fontconfig,
  freetype,
  gst_all_1,
  icu,
  libpulseaudio,
  libx11,
  libxcb,
  libxkbcommon,
  sane-backends,
  vulkan-loader,
  wayland,
  xdg-utils,
  withDesktop ? true,
}:
let
  root = ../..;
  manifest = lib.importTOML (root + "/apps/cli/Cargo.toml");
  cli = (lib.head manifest.bin).name;
  brand = lib.readFile (root + "/apps/desktop/src/brand.rs");
  constant = name: lib.head (builtins.match ".*\npub const ${name}: &str = \"([^\"]*)\";.*" brand);
  app = "${lib.toLower (constant "NAME")}-desktop";

  linuxDesktop = withDesktop && stdenv.hostPlatform.isLinux;

  # Opened by soname at run time (Rune's windows, GPU, text and sound; src/media/gst.rs;
  # crates/scan/src/sane.rs), so nothing links them and only the RPATH finds them. Not
  # LD_LIBRARY_PATH: programs the app starts would inherit it.
  desktopLibraries = [
    alsa-lib
    fontconfig
    freetype
    gst_all_1.gstreamer
    gst_all_1.gst-plugins-base
    icu
    libpulseaudio
    libx11
    libxcb
    libxkbcommon
    vulkan-loader
    wayland
  ];
  libraries = [ sane-backends ] ++ lib.optionals withDesktop desktopLibraries;

  gstPlugins = with gst_all_1; [
    gstreamer
    gst-plugins-base
    gst-plugins-good
    gst-libav
  ];
in
rustPlatform.buildRustPackage {
  pname = if withDesktop then lib.toLower (constant "NAME") else cli;
  inherit (manifest.package) version;

  # What the build doesn't read, so changing it doesn't build again.
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.difference root (
      lib.fileset.unions (
        map (path: lib.fileset.maybeMissing (root + path)) [
          "/.github/workflows"
          "/apps/android"
          "/apps/ios"
          "/flake.lock"
          "/flake.nix"
          "/fuzz"
          "/packaging/nix"
          "/site"
          "/target"
          "/tear"
        ]
      )
    );
  };

  # Git dependencies (Rune) by the commits Cargo.lock pins: no hashes here to update with it.
  cargoLock = {
    lockFile = root + "/Cargo.lock";
    allowBuiltinFetchGit = true;
  };

  # The profile the releases ship.
  buildType = "dist";
  cargoBuildFlags = [
    "--package=reader-cli"
  ]
  ++ lib.optional withDesktop "--package=reader-desktop";
  # The tests run in the Test suite workflow; here they would build every crate a second time.
  doCheck = false;

  nativeBuildInputs = [ pkg-config ] ++ lib.optional linuxDesktop makeBinaryWrapper;
  # aws-lc: nixpkgs' cargo hook has aws-lc-sys link it instead of building its own copy.
  buildInputs = [ aws-lc ] ++ lib.optional linuxDesktop libxkbcommon;

  installPhase = ''
    runHook preInstall
    bin=target/${stdenv.hostPlatform.rust.cargoShortTarget}/dist
  ''
  + (
    if linuxDesktop then
      ''
        BIN_DIR=$bin sh scripts/package-linux.sh install "$out"
      ''
    else if withDesktop then
      ''
        install -Dm755 "$bin/${cli}" -t "$out/bin"
        mkdir -p "$out/Applications"
        BIN_DIR=$bin READER_CODESIGN_IDENTITY=none sh scripts/bundle-macos.sh
        mv "$bin/${constant "NAME"}.app" "$out/Applications"
        ln -s "$out/Applications/${constant "NAME"}.app/Contents/MacOS/${constant "NAME"}" "$out/bin/${app}"
      ''
    else
      ''
        install -Dm755 "$bin/${cli}" -t "$out/bin"
      ''
  )
  + ''
    runHook postInstall
  '';

  # After fixupPhase, which drops the RPATH entries of libraries that aren't linked.
  postFixup =
    lib.optionalString stdenv.hostPlatform.isLinux ''
      patchelf --add-rpath ${lib.makeLibraryPath [ sane-backends ]} "$out/bin/${cli}"
    ''
    + lib.optionalString linuxDesktop ''
      patchelf --add-rpath ${lib.makeLibraryPath libraries} "$out/bin/${app}"
      wrapProgram "$out/bin/${app}" \
        --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : ${
          lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" gstPlugins
        } \
        --suffix PATH : ${lib.makeBinPath [ xdg-utils ]}
    '';

  passthru = {
    # For the dev shell, whose builds have no RPATH.
    libraries = lib.optionals stdenv.hostPlatform.isLinux libraries;
  };

  meta = {
    description = "Native PDF reader with tabs, search, OCR, page editing and forms";
    homepage = constant "WEBSITE";
    license = with lib.licenses; [
      mit
      asl20
    ];
    mainProgram = if withDesktop then app else cli;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
