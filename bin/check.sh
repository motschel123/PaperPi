#!/usr/bin/env bash
# Runs all checks that don't need the Raspberry Pi.
set -euo pipefail
cd "$(dirname "$0")/.."

check_driver_revision() {
  local submodule_rev flake_rev
  submodule_rev="$(git ls-files --stage rusty_waveshare_drivers | cut -d' ' -f2)"
  flake_rev="$(nix eval --raw --impure --expr \
    '(builtins.fromJSON (builtins.readFile ./flake.lock)).nodes.rusty-waveshare-drivers.locked.rev')"
  if [[ "$submodule_rev" != "$flake_rev" ]]; then
    echo "The driver submodule is at $submodule_rev, but flake.lock has $flake_rev." >&2
    echo "Fix with bin/update-driver.sh" >&2
    return 1
  fi
}

check_nix_style() {
  local nix_files=()
  while IFS= read -r file; do nix_files+=("$file"); done < <(git ls-files '*.nix')
  alejandra --quiet --check "${nix_files[@]}" &&
    statix check . &&
    deadnix --fail "${nix_files[@]}" &&
    shellcheck bin/*.sh
}

check_rust() {
  cargo fmt --check --package paperpi &&
    cargo clippy --quiet --package paperpi --all-targets -- --deny warnings &&
    cargo test --quiet --package paperpi
}

if [[ -z "${PAPERPI_DEV_SHELL:-}" ]]; then
  exec nix develop --command "$0"
fi

names=("driver revision" "nix style" "rust" "nix flake check")
check_driver_revision & pids=("$!")
check_nix_style & pids+=("$!")
check_rust & pids+=("$!")
nix flake check & pids+=("$!")

failed=0
for i in "${!pids[@]}"; do
  if ! wait "${pids[$i]}"; then
    echo "FAILED: ${names[$i]}" >&2
    failed=1
  fi
done
((failed == 0)) && echo "All checks passed"
exit "$failed"
