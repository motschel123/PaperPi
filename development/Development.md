# Development

## Get the source

```bash
git submodule update --init
```

Don't add `--recursive`. The driver has a submodule of 1.9 GB, which is only needed for
its own tests.

## Layout

| Path | Contents |
|---|---|
| `flake.nix` | Inputs and outputs |
| `nix/modules/hardware.nix` | Raspberry Pi 4, SD card, memory. The driver's module enables SPI |
| `nix/hosts/` | Example host, for running without another flake |
| `nix/modules/service.nix` | `services.paperpi`, which starts the dashboard |
| `nix/checks/` | Checks of the evaluated system, and a test in a virtual machine |
| `crates/paperpi/` | The program, in Rust |
| `bin/` | Scripts for checks, the SD card image and the driver |
| `development/` | This guide, and the script to try changes on the Raspberry Pi |
| `strip/` | Page above the touch panel, with the date and the pet from `strip/pets/` |
| `rusty_waveshare_drivers/` | Panel driver, as a submodule |

## Try it without a panel

To try a page without a panel, write what it would show to PNG files:

```bash
cargo run -p paperpi -- run config.json --png pictures
```

`config.json` has the same settings as [the service](../README.md#show-a-dashboard), and these:

```json
{
  "url": "https://dashboard.example.com",
  "browser": "/path/to/chromium",
  "stateDir": "state"
}
```

## Try it on the Raspberry Pi

`development/deploy.sh` builds the program on your computer, copies it to the Raspberry Pi
and restarts PaperPi with it. This takes seconds instead of a NixOS deploy. It needs a
Raspberry Pi that already runs PaperPi, and Rust from [rustup](https://rustup.rs).

Once, on your computer:

```bash
rustup target add aarch64-unknown-linux-musl
```

```bash
cp development/.env.example development/.env
```

Enter the user and host name of your Raspberry Pi in `development/.env`. Git ignores this file.
Then, after every change:

```bash
development/deploy.sh
```

To go back to the program that NixOS installed:

```bash
development/deploy.sh --undo
```

- Your build lies over the installed program, so the service and `paperpi-calibrate` both use
  it, with the settings of the Raspberry Pi. The Nix store stays as it is.
- It is gone after a reboot, and after a NixOS deploy that brings another program.
- It only replaces the Rust program. Changes to `nix/` and `strip/`, such as new settings, need a
  NixOS deploy.
- Every run turns the display white and draws the page again. Don't do it over and over, to
  [protect the panel](../README.md#protect-the-panel). Try changes without a panel first.

See what it does with `journalctl -fu paperpi` on the Raspberry Pi.

## Checks

All checks, including tests with Chromium or Chrome if there is one:

```bash
bin/check.sh
```

On an `x86_64-linux` computer with KVM, this runs the whole service in a virtual machine:

```bash
nix build .#checks.x86_64-linux.service
```

## Change the driver

The driver is pinned twice, as a submodule for Cargo and as a flake input for Nix. This
moves both to the newest pushed revision, and `bin/check.sh` fails if they differ:

```bash
bin/update-driver.sh
```

To build with unpushed changes to the driver, add this to any `nix` command:

```bash
--override-input rusty-waveshare-drivers git+file:///path/to/rusty_waveshare_drivers
```
