# Installs the app and runs Tailscale for it, from nixpkgs.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.sukumo-tailscale;
in
{
  options.programs.sukumo-tailscale = {
    enable = lib.mkEnableOption "sukumo-tailscale, a window for controlling Tailscale";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "sukumo-tailscale.packages.\${system}.default";
      description = "The sukumo-tailscale package to install.";
    };
    operator = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "alice";
      description = ''
        The user who may change Tailscale's settings without root, from the
        app as from `tailscale set`. Without one, the app can only show
        Tailscale's state.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    services.tailscale = {
      enable = true;
      extraSetFlags = lib.optional (cfg.operator != null) "--operator=${cfg.operator}";
    };
  };
}
