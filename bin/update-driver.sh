#!/usr/bin/env bash
# Moves the driver submodule and the flake input to the same pushed revision.
# Usage: bin/update-driver.sh [revision]   (default: origin/main)
set -euo pipefail
cd "$(dirname "$0")/.."

git -C rusty_waveshare_drivers fetch origin
rev="$(git -C rusty_waveshare_drivers rev-parse --verify "${1:-origin/main}^{commit}")"
git -C rusty_waveshare_drivers checkout --quiet --detach "$rev"
nix flake lock --override-input rusty-waveshare-drivers "github:motschel123/rusty_waveshare_drivers/$rev"
git add rusty_waveshare_drivers flake.lock
echo "Driver is at $rev"
