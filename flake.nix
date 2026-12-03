{
  description = "A Tailscale control app on Sukumo and aizome-kit";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          clippy
          rustfmt
          rust-analyzer
          tailscale
          # Headless runs and screenshots, away from the desktop in use.
          sway
          grim
        ];
        # Sukumo dlopens fontconfig.
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.fontconfig ];
      };
    };
}
