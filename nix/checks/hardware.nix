{
  lib,
  pkgs,
  config,
  extendModules,
}: let
  bootLoader = config.boot.loader;
  deviceOf = mountPoint: config.fileSystems.${mountPoint}.device;
  sshSettings = config.services.openssh.settings;

  withoutLeds = (extendModules {modules = [{paperpi.statusLeds = false;}];}).config;

  expectations = {
    "the driver enables SPI" = config.hardware.epaper.enable && config.hardware.epaper.enableSpi;
    "Linux boots with the device tree of the system" = bootLoader.generic-extlinux-compatible.useGenerationDeviceTree;
    "the firmware partition keeps its device trees" = !bootLoader.raspberry-pi.useGenerationDeviceTree;
    "the root partition is on the SD card" = deviceOf "/" == "/dev/disk/by-label/NIXOS_SD";
    "the firmware partition is on the SD card" = deviceOf "/boot/firmware" == "/dev/disk/by-label/FIRMWARE";
    "SSH takes no passwords" = !sshSettings.PasswordAuthentication && !sshSettings.KbdInteractiveAuthentication;
    "the LEDs stay on by default" = !(config.systemd.services ? paperpi-leds-off);
    "the LEDs can be switched off" = withoutLeds.systemd.services ? paperpi-leds-off;
  };
  failures = lib.attrNames (lib.filterAttrs (_: isMet: !isMet) expectations);
in
  assert lib.assertMsg (failures == []) "Expected that ${lib.concatStringsSep ", and that " failures}";
    pkgs.runCommand "paperpi-hardware-check" {} "touch $out"
