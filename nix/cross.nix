# Rust packages for the Raspberry Pi, compiled without emulation.
#
# nixpkgs would compile a Rust compiler for this first. Instead, this combines two
# prebuilt parts of the same version: the compiler of the builder, and the standard
# library of the Raspberry Pi.
{
  nixpkgs,
  buildSystem,
}: let
  native = nixpkgs.legacyPackages.${buildSystem};
  target = nixpkgs.legacyPackages.aarch64-linux;
  cross = native.pkgsCross.aarch64-multiplatform;

  sysroot = native.runCommand "rust-sysroot" {} ''
    mkdir -p $out/lib/rustlib
    ln -s ${native.rustc-unwrapped}/lib/rustlib/* ${target.rustc-unwrapped}/lib/rustlib/aarch64-unknown-linux-gnu \
      $out/lib/rustlib/
  '';
in
  cross.makeRustPlatform {
    inherit (native) cargo;
    rustc = native.wrapRustcWith {
      inherit (native) rustc-unwrapped;
      inherit sysroot;
    };
  }
