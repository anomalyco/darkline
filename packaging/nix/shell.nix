# What building and checking the workspace needs. Rust is nixpkgs', which must be at least
# rust-toolchain.toml's (Cargo.toml's rust-version stops an older one): `nix flake update` moves it.
{
  lib,
  mkShell,
  cargo,
  clippy,
  rustc,
  rustfmt,
  perl,
  package,
}:
mkShell {
  inputsFrom = [ package ];
  packages = [
    cargo
    clippy
    rustc
    rustfmt
    perl # scripts/guardrails.sh
  ];
  # A plain `cargo build` here makes binaries without the package's RPATH.
  LD_LIBRARY_PATH = lib.makeLibraryPath package.libraries;
}
