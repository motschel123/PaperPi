{
  lib,
  rustPlatform,
  rusty-waveshare-drivers,
}:
rustPlatform.buildRustPackage {
  pname = "paperpi";
  inherit ((lib.importTOML ../crates/paperpi/Cargo.toml).package) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [../Cargo.toml ../Cargo.lock ../crates];
  };
  cargoLock.lockFile = ../Cargo.lock;

  # Submodules aren't part of the flake's source
  postUnpack = ''
    cp -r --no-preserve=mode ${rusty-waveshare-drivers} "$sourceRoot/rusty_waveshare_drivers"
  '';

  meta = {
    description = "Shows a web dashboard on an e-paper panel";
    license = lib.licenses.gpl3Plus;
    mainProgram = "paperpi";
  };
}
