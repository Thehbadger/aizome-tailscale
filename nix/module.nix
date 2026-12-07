# Installs the app and runs Tailscale for it, from nixpkgs.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.aizome-tailscale;
in
{
  options.programs.aizome-tailscale = {
    enable = lib.mkEnableOption "aizome-tailscale, a window for controlling Tailscale";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "aizome-tailscale.packages.\${system}.default";
      description = "The aizome-tailscale package to install.";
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
