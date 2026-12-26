{
  self,
  nixpkgs,
  rusty-waveshare-drivers,
}: {
  config,
  lib,
  pkgs,
  ...
}: let
  buildSystem = config.paperpi.crossCompileFrom;
  callPackage =
    if buildSystem == null
    then pkgs.callPackage
    else let
      cross = nixpkgs.legacyPackages.${buildSystem}.pkgsCross.aarch64-multiplatform;
      rustPlatform = import ../cross.nix {inherit nixpkgs buildSystem;};
    in
      path: args: cross.callPackage path ({inherit rustPlatform;} // args);
in {
  imports = [
    self.nixosModules.hardware
    (import ./service.nix {inherit rusty-waveshare-drivers;})
  ];

  options.paperpi.crossCompileFrom = lib.mkOption {
    type = lib.types.nullOr (lib.types.enum ["x86_64-linux"]);
    default = null;
    example = "x86_64-linux";
    description = ''
      System of the computer that builds PaperPi and the driver. Compiles both for the
      Raspberry Pi without emulation, which is many times faster.
    '';
  };

  config = {
    services.paperpi.package = lib.mkIf (buildSystem != null) (lib.mkDefault (callPackage ../package.nix {inherit rusty-waveshare-drivers;}));
    environment.systemPackages = [config.services.paperpi.package];
    hardware.epaper.package = lib.mkIf (buildSystem != null) (callPackage "${rusty-waveshare-drivers}/nix/package.nix" {});
  };
}
