{rusty-waveshare-drivers}: {
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkOption types;
  cfg = config.services.paperpi;
  json = pkgs.formats.json {};
  setting = type: default: description: mkOption {inherit type default description;};

  paperpi = lib.getExe cfg.package;
  configFile = json.generate "paperpi.json" cfg.settings;

  calibrate = pkgs.writeShellScriptBin "paperpi-calibrate" ''
    set -eu
    if [ "$(id -u)" != 0 ]; then
      exec sudo "$0"
    fi
    systemctl=${config.systemd.package}/bin/systemctl
    if [ "$($systemctl is-active paperpi)" != inactive ]; then
      # Without a terminal, for example after a lost connection, `echo` fails
      trap '$systemctl start --no-block paperpi; echo "Starting PaperPi again, the page follows in a moment" || true' EXIT
      echo "Pausing PaperPi"
      $systemctl stop paperpi
    fi
    # The program ends by itself after these, once the panel is off. PaperPi must not start
    # before that, so no other process may stand in between.
    trap : INT TERM HUP
    ${pkgs.util-linux}/bin/setpriv --reuid=paperpi --regid=paperpi --init-groups ${paperpi} calibrate ${configFile}
  '';
in {
  options.services.paperpi = {
    enable = lib.mkEnableOption "the dashboard on the e-paper panel";
    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ../package.nix {inherit rusty-waveshare-drivers;};
      defaultText = lib.literalMD "the program of this flake";
      description = "The PaperPi program.";
    };
    browser = lib.mkPackageOption pkgs "chromium" {};
    settings = mkOption {
      inherit (json) type;
      internal = true;
      readOnly = true;
      description = "The settings of the program.";
    };

    url = mkOption {
      type = types.strMatching "(https?|file)://.+";
      example = "https://dashboard.example.com";
      description = "Page to show. Everyone on this computer can read it.";
    };
    rotation = setting (types.enum [0 90 180 270]) 0 "Clockwise rotation of the page, in degrees.";
    scale = setting (types.numbers.between 0.25 8) 1.0 "Makes everything on the page larger or smaller.";
    extraCss = setting types.lines "" "Styles that are added to every page.";
    devtoolsPort = setting types.port 9222 ''
      Port to control the browser, for example to log in through an SSH tunnel. Only
      reachable from this computer.
    '';

    touch = {
      device = mkOption {
        type = types.nullOr types.path;
        default = null;
        example = "/dev/input/by-id/usb-touch-event-if00";
        description = "Input device of the touch panel. Finds one if not set.";
      };
      calibration = mkOption {
        type = types.nullOr (types.addCheck (types.listOf types.number) (matrix: builtins.length matrix == 6));
        default = null;
        example = [0.75 0 0.125 0 0.8 0.2];
        description = ''
          The first two rows of a matrix that moves touches to the right place, like
          `LIBINPUT_CALIBRATION_MATRIX`. The page only covers the area of the touch panel.
          Uses the result of `paperpi-calibrate` if not set.
        '';
      };
      margins = mkOption {
        type = types.nullOr (types.submodule {
          options = lib.genAttrs ["top" "right" "bottom" "left"] (side: setting types.int 0 "Pixels at the ${side}.");
        });
        default = null;
        example = {top = 10;};
        description = ''
          Sides of the touch panel that the page leaves out, as its border hides them.
          Negative numbers let the page reach further. Uses the result of
          `paperpi-calibrate` if not set.
        '';
      };
    };

    strip = mkOption {
      type = types.nullOr (types.submodule {
        options = lib.genAttrs ["x" "y" "width" "height"] (_:
          mkOption {
            type = types.ints.unsigned;
            description = "In pixels, seen upright.";
          });
      });
      default = null;
      example = {
        x = 8;
        y = 4;
        width = 944;
        height = 100;
      };
      description = ''
        The part of the display above the touch panel that can be seen. Uses the result of
        `paperpi-calibrate` if not set.
      '';
    };
    stripUrl = mkOption {
      type = types.nullOr (types.strMatching "(https?|file)://.+");
      default = "file://${../../strip}/index.html?pet=${lib.escapeURL "${cfg.pet}"}";
      defaultText = lib.literalMD "the date and a pet";
      description = "Page to show in the strip. Stays white if `null`.";
    };
    pet = mkOption {
      type = types.path;
      default = "/var/lib/paperpi/pet.js";
      example = lib.literalExpression "./dog.js";
      description = ''
        The drawings of the pet in the strip. Shows a cat as long as there is no such file, and
        notices a new one by itself.
      '';
    };

    # The limits protect the panel. The program refuses others, too.
    refresh = {
      fullIntervalSecs = setting (types.addCheck types.ints.unsigned (secs: secs >= 120)) 120 "Seconds between two full refreshes while the dashboard runs, at least 120.";
      touchPartials = setting (types.ints.between 0 5) 5 "Partial refreshes for touches until the next full one.";
      pagePartials = setting (types.ints.between 0 5) 5 "Partial refreshes for changes of the page itself until the next full one.";
      cleanUpAfter = setting types.ints.positive 5 "Full refresh after this many partial ones, once nobody touches the panel.";
      largeChange = setting (types.numbers.between 0 1) 0.4 "Share of the panel above which a change gets a full refresh.";
      touchWindowSecs = setting types.ints.unsigned 5 "Changes up to this many seconds after a touch belong to it.";
      touchIdleSecs = setting types.ints.unsigned 30 "Nobody touches the panel after this many seconds without a touch.";
      sleepAfterSecs = setting (types.ints.between 0 600) 60 "Cut the power of the panel after this many idle seconds.";
      maxAgeSecs = setting (types.ints.between 120 86400) 86400 "Refresh at least this often, in seconds.";
    };
  };

  config = lib.mkIf cfg.enable {
    services.paperpi.settings = {
      inherit (cfg) url rotation scale extraCss devtoolsPort touch strip stripUrl refresh;
      browser = lib.getExe cfg.browser;
      stateDir = "/var/lib/paperpi";
      cacheDir = "/run/paperpi/cache";
    };

    users.users.paperpi = {
      isSystemUser = true;
      group = "paperpi";
      extraGroups = ["input"];
    };
    users.groups.paperpi = {};
    hardware.epaper.users = ["paperpi"];
    environment.systemPackages = [calibrate];

    # Without a desktop, NixOS has no fonts
    fonts.packages = with pkgs; [dejavu_fonts liberation_ttf noto-fonts-monochrome-emoji];

    systemd.services.paperpi = {
      description = "Dashboard on the e-paper panel";
      wantedBy = ["multi-user.target"];
      # Otherwise the first picture is an error page
      wants = ["network-online.target"];
      after = ["network-online.target"];
      startLimitIntervalSec = 0;

      environment = {
        HOME = "/var/lib/paperpi";
        XDG_CACHE_HOME = "/run/paperpi/cache";
      };

      serviceConfig = {
        ExecStart = "${paperpi} run ${configFile}";
        # The program cuts the power itself, unless it was killed
        ExecStopPost = pkgs.writeShellScript "paperpi-off" ''
          [ "$SERVICE_RESULT" = success ] || ${paperpi} off
        '';
        Restart = "on-failure";
        RestartSec = 10;
        # The program closes the browser itself, after the panel is asleep
        KillMode = "mixed";
        # A full refresh has to finish first, then the panel turns white
        TimeoutStopSec = 90;

        User = "paperpi";
        Group = "paperpi";
        StateDirectory = "paperpi";
        StateDirectoryMode = "0700";
        RuntimeDirectory = "paperpi";
        RuntimeDirectoryMode = "0700";

        # Leaves out what the browser needs for its own sandbox: namespaces, and
        # system calls to set them up
        DevicePolicy = "closed";
        DeviceAllow = ["char-spi rw" "char-gpiochip rw" "char-input r"];
        CapabilityBoundingSet = "";
        LockPersonality = true;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectSystem = "strict";
        RestrictAddressFamilies = ["AF_UNIX" "AF_INET" "AF_INET6" "AF_NETLINK"];
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        UMask = "0077";
      };
    };
  };
}
