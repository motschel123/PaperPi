#!/usr/bin/env bash
# Builds the SD card image on another machine and copies it to result-image/.
# Usage: bin/build-image.sh user@builder [--fetch-only]
#
#   FLAKE         flake with the host "paperpi" (default: this one)
#   JOBS, CORES   limits for the builder (default 2 each)
set -euo pipefail
cd "$(dirname "$0")/.."

builder="${1:?Usage: $0 user@builder [--fetch-only]}"
mode="${2:-}"
system="${FLAKE:-.}#nixosConfigurations.paperpi"

# The builder ignores caches that are set on this side of an ssh-ng store, and would
# compile the kernel for a day. So Nix runs on the builder, with the cache set there.
cache_options="--option extra-substituters https://nixos-raspberrypi.cachix.org \
--option extra-trusted-public-keys nixos-raspberrypi.cachix.org-1:4iMO9LXa8BqhU+Rpg6LQKiGa2lsNh/j2oiYLNOQ5sPI="

# One connection, so that a security key is only asked once
socket_dir="$(mktemp -d /tmp/paperpi.XXXXXX)"
ssh_options=(-o ControlMaster=auto -o "ControlPath=$socket_dir/ssh" -o ControlPersist=60)
export NIX_SSHOPTS="${ssh_options[*]}"
cleanup() {
  ssh "${ssh_options[@]}" -O exit "$builder" 2>/dev/null || true
  rm -rf "$socket_dir"
}
trap cleanup EXIT
# shellcheck disable=SC2029 # The command is meant to be expanded here
on_builder() { ssh "${ssh_options[@]}" "$builder" "$1"; }

echo "Evaluating"
keys="$(nix eval --json "$system.config.users.users" --apply \
  'users: builtins.concatMap (user: user.openssh.authorizedKeys.keys) (builtins.attrValues users)')"
if [[ "$keys" == "[]" ]]; then
  echo "Nobody could log in to this image. Add your public SSH key to nix/hosts/ssh-keys.nix." >&2
  exit 1
fi
kernel="$(nix eval --raw "$system.config.boot.kernelPackages.kernel.drvPath")"
firmware="$(nix eval --raw "$system.config.boot.loader.raspberry-pi.firmwarePackage.drvPath")"
image="$(nix eval --raw "$system.config.system.build.sdImage.drvPath")"

echo "Copying the build plan to $builder"
nix copy --derivation --to "ssh-ng://$builder" "$image"

echo "Fetching the prebuilt kernel and firmware"
# Without build jobs, Nix can only download them, or fail
if ! on_builder "nix build --no-link --print-out-paths --max-jobs 0 --builders '' $cache_options '$kernel^*' '$firmware^*'"; then
  echo "The kernel or firmware isn't in the cache. Not building it, that takes a day." >&2
  echo "Does nixpkgs still come from nixos-raspberrypi, and is its cache up to date?" >&2
  exit 1
fi
[[ "$mode" == --fetch-only ]] && exit 0

echo "Building the image"
image_dir="$(on_builder "nix build --no-link --print-out-paths --print-build-logs \
  --max-jobs ${JOBS:-2} --cores ${CORES:-2} $cache_options '$image^out'")"

mkdir -p result-image
scp "${ssh_options[@]}" "$builder:$image_dir/sd-image/*.img.zst" result-image/
ls -lh result-image
