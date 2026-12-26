{
  config,
  lib,
  ...
}: let
  rootKeys = config.users.users.root.openssh.authorizedKeys.keys;
in {
  networking.hostName = "paperpi";
  time.timeZone = "Europe/Berlin";

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "prohibit-password";
    };
  };
  users.users.root.openssh.authorizedKeys.keys = import ./ssh-keys.nix;
  warnings = lib.optional (rootKeys == []) "Nobody can log in to this PaperPi. Add your public SSH key to nix/hosts/ssh-keys.nix.";

  # Makes the Pi reachable as paperpi.local
  services.avahi = {
    enable = true;
    nssmdns4 = true;
    publish = {
      enable = true;
      addresses = true;
    };
  };

  nix.settings.experimental-features = ["nix-command" "flakes"];

  system.stateVersion = "26.05";
}
