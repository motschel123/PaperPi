# PaperPi

Shows a web dashboard on an e-paper panel, with touch input and partial refreshes.
Everything is one NixOS flake, which can run on its own or as a host in another flake.

**Status:** runs on a Raspberry Pi 4 with the real panel and a touch panel.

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

- Wait between full refreshes. Waveshare recommends at least 180 seconds, except for panels
  with partial refreshes. The dashboard waits 120
  seconds, and the calibration doesn't.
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
| `nix/modules/service.nix` | `services.paperpi`, which starts the dashboard |
| `nix/checks/` | Checks of the evaluated system, and a test in a virtual machine |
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

### Switch off the LEDs

This keeps the red power LED and the green activity LED of the Raspberry Pi dark. They still
light up for a moment while it starts and shuts down. Leave it out to have them back.

```nix
paperpi.statusLeds = false;
```

### Build faster on a PC

On an `x86_64-linux` builder, compiling the Rust programs under emulation is slow. This
setting of the host compiles them natively, for the Raspberry Pi:

```nix
paperpi.crossCompileFrom = "x86_64-linux";
```

## Show a dashboard

```nix
services.paperpi = {
  enable = true;
  url = "https://dashboard.example.com";
};
```

| Setting | Default | Meaning |
|---|---|---|
| `url` | | Page to show |
| `rotation` | `0` | Clockwise, in degrees: 0, 90, 180 or 270 |
| `scale` | `1.0` | Makes everything on the page larger or smaller |
| `extraCss` | | Added to every page |
| `devtoolsPort` | `9222` | Port on the Pi to control the browser, see [Log in](#log-in) |
| `touch.device` | finds one | Input device of the touch panel |
| `touch.calibration` | last result | See [Calibrate the touch panel](#calibrate-the-touch-panel) |
| `touch.margins` | last result | Pixels that the page leaves out at the `top`, `right`, `bottom` and `left`. Negative numbers make it larger |
| `refresh.fullIntervalSecs` | `120` | Seconds between full refreshes while the dashboard runs, or more |
| `refresh.touchPartials` | `5` | Partial refreshes for touches until the next full one, or fewer |
| `refresh.pagePartials` | `5` | The same for changes of the page itself |
| `refresh.cleanUpAfter` | `5` | Full refresh after this many partial ones, once nobody touches the panel |
| `refresh.largeChange` | `0.4` | Share of the panel above which a change gets a full refresh |
| `refresh.touchWindowSecs` | `5` | Changes this soon after a touch belong to it |
| `refresh.touchIdleSecs` | `30` | Nobody touches the panel after this many seconds without a touch |
| `refresh.sleepAfterSecs` | `60` | Cut the power of the panel when idle, at most 600 |
| `refresh.maxAgeSecs` | `86400` | Refresh at least this often |

Once the partial refreshes are used up, changes wait for the next full refresh.

See what it does with `journalctl -u paperpi`. Stop it before you use the panel in
another way:

```bash
sudo systemctl stop paperpi
```

This also turns the display white, twice to remove all traces of the page. So do a restart
and a shutdown. After a stop, the next start shows the page without a break. Don't restart it
over and over, as every time refreshes the panel. If the program fails, the picture stays.

### Calibrate the touch panel

The touch panel can be smaller than the display. The page then only covers the area below
it, and the rest of the display stays white. Run this once on the Pi, in a terminal:

```bash
paperpi-calibrate
```

It pauses the dashboard, clears the display and shows numbered crosses. Tap them in the
order that the terminal asks for: first four at the bottom in the middle, then five
across the touch panel. Each one disappears after its tap, and
comes back if the tap was too far off. All of the first four have to be
below the touch panel.

At last, a frame shows where the page will be, with lines from -2 to 4 at each
side, 8 pixels apart. To move a side, for example because the border of the touch panel
hides it, tap the number of the outermost line there that you can see completely. The chosen
numbers turn black. Tap the check mark in the middle to save, or press Ctrl-C to keep the old
calibration. The dashboard then starts again.

Unlike the dashboard, the calibration doesn't wait between full refreshes, and may do up to
20 partial ones in a row, so that every tap shows right away. Don't run it over and over.

The result is stored on the Pi. To keep it for a new SD card, add the lines that it prints
to your NixOS settings.

### Log in

If the dashboard needs a login, enter it once from another computer. The browser on the
Pi remembers it for as long as the website allows.

1. Open a tunnel, and leave it open:

   ```bash
   ssh -N -L 9222:localhost:9222 user@paperpi.local
   ```

2. Open `chrome://inspect` in Chrome or Chromium on your computer. Under *Configure*, add
   `localhost:9222` if it isn't there.
3. Click *inspect* below the page. Its picture on the left takes clicks and text.

## Development

To try a page without a panel, write what it would show to PNG files:

```bash
cargo run -p paperpi -- run config.json --png pictures
```

`config.json` has the same settings as the service, and these:

```json
{
  "url": "https://dashboard.example.com",
  "browser": "/path/to/chromium",
  "stateDir": "state"
}
```

All checks, including tests with Chromium or Chrome if there is one:


```bash
bin/check.sh
```

On an `x86_64-linux` computer with KVM, this runs the whole service in a virtual machine:

```bash
nix build .#checks.x86_64-linux.service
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
