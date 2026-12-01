{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.cliperr;
in
{
  options.services.cliperr = {
    enable = lib.mkEnableOption "cliperr, clipboard and file sync between computers over SSH";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ../package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ../package.nix { }";
      description = ''
        The cliperr package. It also goes into the user profile: peers start
        `cliperr bridge` here over SSH and expect to find it on the PATH.
      '';
    };
  };

  # Settings are not managed here on purpose. They live in
  # ~/.config/cliperr/config.toml, which the settings window rewrites; a
  # store symlink in its place would make it read-only.
  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    systemd.user.services.cliperr = lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
      Unit = {
        Description = "cliperr clipboard and file sync";
        # The clipboard and the tray both need the compositor's environment.
        After = [ "graphical-session.target" ];
        PartOf = [ "graphical-session.target" ];
      };

      Service = {
        ExecStart = "${lib.getExe cfg.package} daemon";
        # "Quit" in the tray menu exits 0 and stays quit until the next login.
        Restart = "on-failure";
        RestartSec = 5;
      };

      Install.WantedBy = [ "graphical-session.target" ];
    };

    launchd.agents.cliperr = lib.mkIf pkgs.stdenv.hostPlatform.isDarwin {
      enable = true;
      config = {
        ProgramArguments = [
          (lib.getExe cfg.package)
          "daemon"
        ];
        RunAtLoad = true;
        # "Quit" in the menu exits 0 and stays quit until the next login.
        KeepAlive.SuccessfulExit = false;
        ProcessType = "Interactive";
        StandardErrorPath = "/tmp/cliperr.err.log";
      };
    };

    # Home Manager's linkApps puts apps into ~/Applications as symlinks into
    # the store, and Spotlight does not index those, so neither the system
    # app list nor launchers like Raycast would show cliperr. A real copy is
    # indexed. Not needed when copyApps already copies every app.
    home.activation.cliperrApp =
      lib.mkIf (pkgs.stdenv.hostPlatform.isDarwin && !(config.targets.darwin.copyApps.enable or false))
        (
          lib.hm.dag.entryAfter [ "writeBoundary" ] ''
            app="$HOME/Applications/cliperr.app"
            run mkdir -p "$HOME/Applications"
            run rm -rf "$app"
            run cp -R ${cfg.package}/Applications/cliperr.app "$app"
            # Store files are read-only; the next run has to remove these.
            run chmod -R u+w "$app"
          ''
        );
  };
}
