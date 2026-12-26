# Runs the service with Chromium in a virtual machine. PNG files replace the panel.
{
  pkgs,
  rusty-waveshare-drivers,
}: let
  page = pkgs.writeTextDir "index.html" ''
    <!doctype html><title>Dashboard</title>
    <h1>Dashboard</h1><p id=text></p>
    <script>setTimeout(() => text.textContent = 'Changed', 10000)</script>
  '';
in
  pkgs.testers.runNixOSTest {
    name = "paperpi-service";
    # The module of the driver adds an overlay
    node.pkgsReadOnly = false;
    nodes.machine = {
      config,
      lib,
      ...
    }: {
      imports = [
        rusty-waveshare-drivers.nixosModules.default
        (import ../modules/service.nix {inherit rusty-waveshare-drivers;})
      ];
      virtualisation.memorySize = 2048;
      virtualisation.cores = 2;
      hardware.epaper = {
        enable = true;
        enableSpi = false;
      };
      services.static-web-server = {
        enable = true;
        listen = "127.0.0.1:8000";
        root = page;
      };
      services.paperpi = {
        enable = true;
        url = "http://127.0.0.1:8000/";
      };
      systemd.services.paperpi.serviceConfig.ExecStart = let
        configFile = pkgs.writeText "paperpi.json" (builtins.toJSON config.services.paperpi.settings);
      in
        lib.mkForce "${lib.getExe config.services.paperpi.package} run ${configFile} --png /var/lib/paperpi/pictures";
    };

    testScript = ''
      pictures = "/var/lib/paperpi/pictures"

      machine.wait_for_unit("paperpi.service")
      machine.wait_for_file(f"{pictures}/0001-full.png")
      machine.wait_until_succeeds(f"ls {pictures}/0002-partial-*.png", timeout=60)
      machine.copy_from_vm(f"{pictures}/current.png")

      with subtest("the browser keeps its own sandbox"):
          machine.fail("pgrep -af -- --no-sandbox")
          machine.succeed("pgrep -af -- --type=zygote")

      with subtest("the cache isn't on the SD card"):
          machine.succeed("test -d /run/paperpi/cache")
          machine.fail("test -e /var/lib/paperpi/browser/Default/Cache")

      with subtest("restarts when the browser crashes"):
          before = machine.succeed("systemctl show -P MainPID paperpi").strip()
          machine.succeed("pkill -KILL -o chrom")
          machine.wait_until_succeeds(
              f"pid=$(systemctl show -P MainPID paperpi); test $pid != 0 -a $pid != {before}", timeout=60
          )

      with subtest("stops cleanly"):
          machine.sleep(5)
          machine.succeed("systemctl stop paperpi")
          assert machine.succeed("systemctl show -P Result paperpi").strip() == "success"
          machine.fail("pgrep chrom")
    '';
  }
