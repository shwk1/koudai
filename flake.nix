{
  description = "pocket-deck: zero-app-store mobile <-> Linux companion over LAN/Tailscale";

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
        pocket-deck = pkgs.rustPlatform.buildRustPackage {
          pname = "pocket-deck";
          version = "0.2.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;

          meta = with pkgs.lib; {
            description = "Single-binary Rust mobile <-> Linux companion with embedded PWA";
            license = licenses.mit;
            mainProgram = "pocket-deck";
          };
        };
        default = pocket-deck;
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
