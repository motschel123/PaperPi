#!/usr/bin/env bash
# Runs the program from this folder on the Raspberry Pi, without Nix. See Development.md.
# Usage: development/deploy.sh [--undo]
#
#   --undo   go back to the program that NixOS installed
set -euo pipefail
cd "$(dirname "$0")/.."

mode="${1:-}"
if [[ $# -gt 1 || (-n "$mode" && "$mode" != --undo) ]]; then
  echo "Usage: $0 [--undo]" >&2
  exit 2
fi

if [[ ! -f development/.env ]]; then
  echo "Copy development/.env.example to development/.env, and enter your values." >&2
  exit 1
fi
# shellcheck source=development/.env.example
source development/.env
pi="${PI_USER:?is missing in development/.env}@${PI_HOST:?is missing in development/.env}"

# One connection, so that a security key is only asked once
socket_dir="$(mktemp -d /tmp/paperpi.XXXXXX)"
ssh_options=(-o ConnectTimeout=10 -o ControlMaster=auto -o "ControlPath=$socket_dir/ssh" -o ControlPersist=60)
cleanup() {
  ssh "${ssh_options[@]}" -O exit "$pi" 2>/dev/null || true
  rm -rf "$socket_dir"
}
trap cleanup EXIT

# The parts below run on the Raspberry Pi, so nothing in them is expanded here.
# The program lies over the installed one until the next reboot. The Nix store stays as it is.
# shellcheck disable=SC2016
remove_old='
  set -eu
  # Start it again however this ends, also after a lost connection
  trap "sudo systemctl start --no-block paperpi" EXIT
  echo "Stopping PaperPi, which clears the display"
  sudo systemctl stop paperpi
  # Also over programs of earlier systems
  for target in $(findmnt --raw --noheadings --output SOURCE,TARGET | sed -n "s|.*\[/paperpi-dev\] ||p"); do
    sudo umount "$target"
  done
  sudo rm -f /run/paperpi-dev
'
# shellcheck disable=SC2016
add_new='
  sudo install -m 755 "$new" /run/paperpi-dev
  rm "$new"
  sudo mount --bind /run/paperpi-dev "$(readlink -f /run/current-system/sw/bin/paperpi)"
'

# shellcheck disable=SC2016
start='
  trap - EXIT
  sudo systemctl start paperpi
  sleep 3
  if ! systemctl is-active --quiet paperpi; then
    echo "PaperPi fails to start:" >&2
    sudo journalctl --unit paperpi --lines 10 --no-pager >&2
    exit 1
  fi
'

# With a terminal, sudo can ask for a password
terminal=()
[[ -t 0 ]] && terminal=(-t)
# shellcheck disable=SC2029 # The command is meant to be expanded here
on_pi() { ssh "${ssh_options[@]}" ${terminal[@]+"${terminal[@]}"} "$pi" "$1"; }

if [[ "$mode" == --undo ]]; then
  on_pi "$remove_old $start"
  echo "PaperPi runs the installed program again."
  exit 0
fi

target=aarch64-unknown-linux-musl
echo "Building"
# Rust brings this linker along, so no compiler for the Raspberry Pi is needed
if ! CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --quiet --release --package paperpi --target "$target"; then
  echo "If the target is missing: rustup target add $target" >&2
  exit 1
fi

echo "Copying it to $pi"
# shellcheck disable=SC2016
new="$(ssh "${ssh_options[@]}" "$pi" 'new="$(mktemp)" && cat > "$new" && echo "$new"' \
  <"${CARGO_TARGET_DIR:-target}/$target/release/paperpi")"
[[ "$new" =~ ^/[A-Za-z0-9._/-]+$ ]] || { echo "Copying failed" >&2; exit 1; }

on_pi "new=$new; $remove_old $add_new $start"
echo "PaperPi runs your build, until a reboot, a NixOS deploy with another program, or $0 --undo."
