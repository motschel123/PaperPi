# PaperPi

Shows a web dashboard on an e-paper panel, with touch input and partial refreshes.
Everything is one NixOS flake, which can run on its own or as a host in another flake.

**Status:** the NixOS system and the driver are set up. The browser, touch input and
partial refreshes are next. For now, `paperpi clear` turns the panel white, to check
the wiring.

## Hardware

- Raspberry Pi 4 Model B with 2 GB
- [Waveshare 13.3inch e-Paper HAT (K)](https://www.waveshare.com/wiki/13.3inch_e-Paper_HAT_(K)_Manual), 960 x 680
- USB touch panel

| HAT | GPIO (BCM) | Pin |
|---|---|---|
| DIN | 10 | 19 |
| CLK | 11 | 23 |
| CS | 8 | 24 |
| DC | 25 | 22 |
| RST | 17 | 11 |
| BUSY | 24 | 18 |
| PWR | 18 | 12 |

### Protect the panel

- Wait at least 180 seconds between full refreshes.
- Do a full refresh after a few partial ones. Otherwise the panel can be damaged for good.
- Don't leave the panel powered when idle. It has to be asleep or off.
- Refresh it every 24 hours, and turn it white before storing it.
- Don't bend the ribbon cable towards the front or repeatedly, and keep the panel out of direct sunlight.

## Layout

| Path | Contents |
|---|---|
| `flake.nix` | Inputs and outputs |
| `nix/modules/hardware.nix` | Raspberry Pi 4, SD card, memory. The driver's module enables SPI |
| `nix/hosts/` | Example host, for running without another flake |
| `nix/checks/` | Checks of the evaluated system |
| `crates/paperpi/` | The program, in Rust |
| `rusty_waveshare_drivers/` | Panel driver, as a submodule |

## Get the source

```bash
git submodule update --init
```

Don't add `--recursive`. The driver has a submodule of 1.9 GB, which is only needed for
its own tests.

## Install

Building needs a machine that can build for `aarch64-linux`, natively or through
`boot.binfmt.emulatedSystems`, and where your user is one of Nix's `trusted-users`.

The kernel has to come from the `nixos-raspberrypi` binary cache. Compiling it under
emulation takes more than a day. The build script stops if the kernel isn't in the cache.

1. Put your public SSH key into `nix/hosts/ssh-keys.nix`, as there is no password login.
   To use the host `paperpi` of [another flake](#use-in-another-flake) instead, run the
   next step with `FLAKE=/path/to/flake`.
2. Build the image on that machine, and copy it here:

   ```bash
   bin/build-image.sh user@builder
   ```

3. Write `result-image/*.img.zst` to the SD card, for example with Raspberry Pi
   Imager. The root partition grows to the size of the card on the first boot.
4. Connect the Pi with a network cable and start it. Then:

   ```bash
   ssh root@paperpi.local
   ```

Later changes don't need a new image. For these, add the cache to the settings of the
builder first, as `nixos-rebuild` can't pass it on:

```nix
nix.settings = {
  extra-substituters = ["https://nixos-raspberrypi.cachix.org"];
  extra-trusted-public-keys = [
    "nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="
  ];
};
```

Then:

```bash
nixos-rebuild switch --flake .#paperpi --build-host user@builder --target-host root@paperpi.local
```

### Build faster on a PC

On an `x86_64-linux` builder, compiling the Rust programs under emulation is slow. This
setting of the host compiles them natively, for the Raspberry Pi:

```nix
paperpi.crossCompileFrom = "x86_64-linux";
```

## Use in another flake

```nix
{
  # Don't let its nixpkgs follow yours, or the kernel has to be compiled
  inputs.paperpi.url = "git+file:///path/to/PaperPi";

  outputs = {paperpi, ...} @ inputs: {
    nixosConfigurations.paperpi = paperpi.lib.nixosSystem {
      specialArgs = {inherit inputs;};
      modules = [./hosts/paperpi];
    };
  };
}
```

This includes the hardware setup, the driver with its `epaper` command, and the `paperpi` program. Your own modules add the
host name, users, SSH and network. [nix/hosts/paperpi.nix](nix/hosts/paperpi.nix) is a
complete example.

## Development

```bash
bin/check.sh
```

The driver is pinned twice, as a submodule for Cargo and as a flake input for Nix. This
moves both to the newest pushed revision, and `bin/check.sh` fails if they differ:

```bash
bin/update-driver.sh
```

To build with unpushed changes to the driver, add this to any `nix` command:

```bash
--override-input rusty-waveshare-drivers git+file:///path/to/rusty_waveshare_drivers
```

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).
