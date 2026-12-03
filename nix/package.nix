{
  lib,
  rustPlatform,
  fontconfig,
  libx11,
  xkeyboard-config,
}:
let
  # Sukumo opens fontconfig with dlopen and reads XKB's keymaps and X11's
  # compose tables at run time. These say where, read when its engine is
  # compiled, so the program needs no wrapper.
  env = {
    SIDESTEP_FONTCONFIG = "${lib.getLib fontconfig}/lib/libfontconfig.so.1";
    SIDESTEP_XKB_CONFIG_ROOT = "${xkeyboard-config}/share/X11/xkb";
    SIDESTEP_XLOCALEDIR = "${libx11}/share/X11/locale";
  };
in
rustPlatform.buildRustPackage {
  pname = "sukumo-tailscale";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../tests
      ../data
    ];
  };

  cargoLock = {
    lockFile = ../Cargo.lock;
    # aizome-kit and the Sukumo crates under it, from bitemyapp/sekka.
    outputHashes = {
      "aizome-kit-0.1.0" = "sha256-+DpBoEsgZ9LUaClK3Oql+Aamaby6hn5z52ACF/zJuEM=";
    };
  };

  inherit env;

  postInstall = ''
    install -Dm644 data/dev.hbadger.SukumoTailscale.desktop -t $out/share/applications
  '';

  # For the development shell, which compiles the engine the same way.
  passthru = { inherit env; };

  meta = {
    description = "Control Tailscale from a native Wayland window, on Sukumo";
    mainProgram = "sukumo-tailscale";
    platforms = lib.platforms.linux;
  };
}
