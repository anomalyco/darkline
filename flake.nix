{
  description = "A free, native PDF reader built in Rust";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      eachSystem =
        f:
        lib.genAttrs [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] (
          system: f nixpkgs.legacyPackages.${system}
        );
    in
    {
      packages = eachSystem (pkgs: {
        default = pkgs.callPackage ./packaging/nix/package.nix { };
        # The command-line tool alone, without the app's libraries.
        cli = pkgs.callPackage ./packaging/nix/package.nix { withDesktop = false; };
      });

      devShells = eachSystem (pkgs: {
        default = pkgs.callPackage ./packaging/nix/shell.nix {
          package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        };
      });

      formatter = eachSystem (pkgs: pkgs.nixfmt);
    };
}
