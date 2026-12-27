{
  description = "Web dashboard on a Waveshare 13.3inch e-Paper HAT (K), driven by a Raspberry Pi 4";

  nixConfig = {
    extra-substituters = ["https://nixos-raspberrypi.cachix.org"];
    extra-trusted-public-keys = [
      "nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="
    ];
  };

  inputs = {
    # Don't override its nixpkgs: the prebuilt kernel only matches the pinned one
    nixos-raspberrypi.url = "github:nvmd/nixos-raspberrypi/main";
    nixpkgs.follows = "nixos-raspberrypi/nixpkgs";

    # Same revision as the submodule, see bin/update-driver.sh. Fetching the submodule
    # through Nix would include its own 1.9 GB submodule.
    rusty-waveshare-drivers = {
      url = "github:motschel123/rusty_waveshare_drivers";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = {
    self,
    nixpkgs,
    nixos-raspberrypi,
    rusty-waveshare-drivers,
  }: let
    inherit (nixpkgs) lib;
    forSystems = lib.genAttrs ["aarch64-linux" "x86_64-linux" "aarch64-darwin"];
    pkgsFor = system: nixpkgs.legacyPackages.${system};
    paperpiFor = pkgs: pkgs.callPackage ./nix/package.nix {inherit rusty-waveshare-drivers;};
  in {
    packages =
      lib.recursiveUpdate
      (forSystems (system: rec {
        paperpi = paperpiFor (pkgsFor system);
        default = paperpi;
      }))
      {
        aarch64-linux.sdImage = self.nixosConfigurations.paperpi.config.system.build.sdImage;
      };

    nixosModules = {
      hardware = import ./nix/modules/hardware.nix {inherit nixos-raspberrypi rusty-waveshare-drivers;};
      default = import ./nix/modules/paperpi.nix {inherit self nixpkgs rusty-waveshare-drivers;};
    };

    # nixpkgs.lib.nixosSystem with everything a PaperPi needs. Takes the same arguments.
    lib.nixosSystem = args:
      nixos-raspberrypi.lib.nixosSystem (args
        // {
          modules = [self.nixosModules.default] ++ args.modules or [];
        });

    nixosConfigurations.paperpi = self.lib.nixosSystem {
      modules = [./nix/hosts/paperpi.nix];
    };

    checks = forSystems (system:
      {
        inherit (self.packages.${system}) paperpi;
        hardware = import ./nix/checks/hardware.nix {
          inherit lib;
          pkgs = pkgsFor system;
          inherit (self.nixosConfigurations.paperpi) config extendModules;
        };
        settings = import ./nix/checks/settings.nix {
          inherit lib;
          pkgs = pkgsFor system;
          inherit (self.packages.${system}) paperpi;
          inherit (self.nixosConfigurations.paperpi) extendModules;
        };
      }
      // lib.optionalAttrs (system == "x86_64-linux") {
        service = import ./nix/checks/service.nix {
          pkgs = pkgsFor system;
          inherit rusty-waveshare-drivers;
        };
      });

    formatter = forSystems (system: (pkgsFor system).alejandra);

    devShells = forSystems (system: let
      pkgs = pkgsFor system;
    in {
      default = pkgs.mkShell {
        PAPERPI_DEV_SHELL = 1;
        inputsFrom = [self.packages.${system}.paperpi];
        packages = with pkgs; [clippy rustfmt alejandra statix deadnix shellcheck];
      };
    });
  };
}
