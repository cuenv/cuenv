let
  lock = builtins.fromJSON (builtins.readFile ../flake.lock);
  input =
    name:
    let
      node = lock.nodes.${lock.nodes.${lock.root}.inputs.${name}};
    in
    (builtins.fetchTree (builtins.removeAttrs node.locked [ "lastModified" ])).outPath;

  system = builtins.currentSystem;
  pkgs = import (input "nixpkgs") {
    inherit system;
    overlays = [ (import (input "rust-overlay")) ];
  };
  unstable = import (input "nixpkgs-unstable") { inherit system; };

  # x86_64 Linux cross-compiles the linux-arm64 artifact, which is a static
  # musl binary, so its smoke test runs under qemu with no loader.
  crossCompilesArm = system == "x86_64-linux";
  rust = pkgs.rust-bin.stable."1.100.0".default;
in
pkgs.mkShell {
  packages =
    with pkgs;
    [
      bash
      coreutils
      findutils
      git
      gawk
      gnugrep
      gnused
      go_1_26
      jq
      pkg-config
      rsync
      rust
    ]
    ++ lib.optionals stdenv.isLinux [
      binutils
    ]
    ++ lib.optionals crossCompilesArm [ qemu-user ]
    ++ lib.optionals stdenv.isDarwin [
      darwin.cctools
      darwin.sigtool
    ];

  buildInputs = pkgs.lib.optional pkgs.stdenv.isDarwin pkgs.libiconv;

  SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
}
