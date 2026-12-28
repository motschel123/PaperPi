# The program has to accept all settings of the service, and NixOS has to refuse dangerous ones.
{
  lib,
  pkgs,
  paperpi,
  extendModules,
}: let
  settingsOf = service:
    (extendModules {
      modules = [{services.paperpi = {enable = true;} // service;}];
    }).config.services.paperpi.settings;

  accepted = {
    minimal = {url = "https://dashboard.example.com";};
    full = {
      url = "http://localhost:8080/";
      rotation = 270;
      scale = 1.5;
      extraCss = "body { color: black; }";
      touch = {
        device = "/dev/input/event0";
        calibration = [0 1 0 (-1) 0 1.0];
        margins = {
          top = 10;
          left = -8;
        };
      };
      strip = {
        x = 8;
        y = 4;
        width = 944;
        height = 100;
      };
      stripUrl = "http://localhost:8080/strip";
      refresh = {
        fullIntervalSecs = 600;
        touchPartials = 3;
        largeChange = 1;
      };
    };
    otherPet = {
      url = "https://dashboard.example.com";
      pet = ../../strip/pets/cat/cat.js;
    };
    noStrip = {
      url = "https://dashboard.example.com";
      stripUrl = null;
    };
  };
  refused = {
    "a short full interval" = {refresh.fullIntervalSecs = 119;};
    "too many touch partials" = {refresh.touchPartials = 6;};
    "too many page partials" = {refresh.pagePartials = 6;};
    "a panel that never sleeps" = {refresh.sleepAfterSecs = 601;};
    "a picture older than a day" = {refresh.maxAgeSecs = 86401;};
    "an unknown rotation" = {rotation = 45;};
    "an incomplete strip" = {strip = {x = 8;};};
    "an incomplete calibration" = {touch.calibration = [1 0 0];};
  };
  isRefused = service: !(builtins.tryEval (builtins.deepSeq (settingsOf (accepted.minimal // service)) true)).success;
  notRefused = lib.attrNames (lib.filterAttrs (_: service: !isRefused service) refused);

  # Starts the program up to the point where it needs the browser
  tryOut = name: service: let
    settings =
      settingsOf service
      // {
        browser = "/no-browser";
        stateDir = "state";
      };
  in ''
    ${lib.getExe paperpi} run ${pkgs.writeText "${name}.json" (builtins.toJSON settings)} --png pictures 2> error || true
    grep "cannot start /no-browser" error || { cat error; exit 1; }
  '';
in
  assert lib.assertMsg (notRefused == []) "NixOS accepts ${lib.concatStringsSep ", and " notRefused}";
    pkgs.runCommand "paperpi-settings-check" {} ''
      ${lib.concatStrings (lib.mapAttrsToList tryOut accepted)}
      touch $out
    ''
