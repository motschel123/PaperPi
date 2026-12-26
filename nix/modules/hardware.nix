{
  nixos-raspberrypi,
  rusty-waveshare-drivers,
}: {lib, ...}: {
  imports = [
    nixos-raspberrypi.nixosModules.raspberry-pi-4.base
    # Also needed after the installation, since it declares the partitions
    nixos-raspberrypi.nixosModules.sd-image
    rusty-waveshare-drivers.nixosModules.default
  ];

  hardware.epaper.enable = true;
  # Only this board. NixOS fails to apply overlays to overlay_map.dtb, which isn't a device tree.
  hardware.deviceTree.filter = "bcm2711-rpi-4-b.dtb";

  # Boots Linux with the device tree of the system, which has the SPI overlay of the driver.
  # The option of the same name in boot.loader.raspberry-pi would also remove the device
  # trees from the firmware partition, since it doesn't look into the broadcom folder.
  boot.loader.generic-extlinux-compatible.useGenerationDeviceTree = lib.mkForce true;

  # The SD card image enables it, for installers
  boot.supportedFilesystems.zfs = lib.mkForce false;

  # Chromium is tight on 2 GB, and swapping to the SD card would wear it out
  zramSwap.enable = true;
  boot.tmp.useTmpfs = true;
  services.journald.extraConfig = "SystemMaxUse=200M";
}
