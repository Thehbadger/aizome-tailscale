{
  description = "A Tailscale control app on Sukumo and aizome-kit";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      package = pkgs.callPackage ./nix/package.nix { };
    in
    {
      packages.${system}.default = package;

      nixosModules.default = import ./nix/module.nix self;

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ package ];
        packages = with pkgs; [
          clippy
          rustfmt
          rust-analyzer
          tailscale
          # Headless runs and screenshots, away from the desktop in use.
          sway
          grim
        ];
        env = package.passthru.env;
      };
    };
}
