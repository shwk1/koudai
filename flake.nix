{
  description = "koudai: zero-app-store mobile <-> Linux companion over LAN/Tailscale";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: rec {
        koudai = pkgs.rustPlatform.buildRustPackage {
          pname = "koudai";
          version = "1.1.3";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          # Unit tests spawn python3 (actions::tests); the build sandbox does not ship it.
          nativeCheckInputs = [ pkgs.python3 ];

          meta = with pkgs.lib; {
            description = "Single-binary Rust mobile <-> Linux companion with embedded PWA";
            license = licenses.mit;
            mainProgram = "koudai";
          };
        };
        default = koudai;
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            clippy
            rustfmt
          ];
        };
      });
    };
}
