{
  description = "A fast, standalone Rust implementation of the CUE configuration language";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;

      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];

      forAllSystems =
        f:
        lib.genAttrs systems (
          system:
          f {
            inherit system;
            pkgs = nixpkgs.legacyPackages.${system};
          }
        );

      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);

      mkRscue =
        {
          lib,
          rustPlatform,
          aws-lc,
          cmake,
          pkg-config,
          versionCheckHook,
        }:
        rustPlatform.buildRustPackage {
          pname = "rscue";
          version = cargoToml.workspace.package.version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./crates
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [
            cmake
            pkg-config
          ];

          buildInputs = [
            aws-lc
          ];

          dontUseCmakeConfigure = true;

          cargoBuildFlags = [
            "-p"
            "rscue-cli"
          ];

          cargoTestFlags = [
            "--workspace"
            "--exclude"
            "rscue-conformance"
          ];

          nativeInstallCheckInputs = [ versionCheckHook ];
          versionCheckProgramArg = "version";
          doInstallCheck = true;

          meta = {
            description = "Fast, standalone Rust implementation of the CUE configuration language evaluator, validator, exporter, and CLI";
            homepage = cargoToml.workspace.package.repository;
            license = with lib.licenses; [
              mit
              asl20
            ];
            mainProgram = "rscue";
          };
        };
    in
    {
      overlays = {
        default = self.overlays.rscue;
        rscue = final: _prev: {
          rscue = final.callPackage mkRscue {
            inherit (final.rustPackages_1_100) rustPlatform;
          };
        };
      };

      packages = forAllSystems (
        { pkgs, system }:
        {
          default = self.packages.${system}.rscue;
          rscue = pkgs.callPackage mkRscue {
            inherit (pkgs.rustPackages_1_100) rustPlatform;
          };
        }
      );

      apps = forAllSystems (
        { system, ... }:
        {
          default = self.apps.${system}.rscue;
          rscue = {
            type = "app";
            program = lib.getExe self.packages.${system}.rscue;
            meta = self.packages.${system}.rscue.meta;
          };
        }
      );

      checks = forAllSystems (
        { system, ... }:
        {
          rscue = self.packages.${system}.rscue;
        }
      );

      devShells = forAllSystems (
        { pkgs, ... }:
        {
          default = pkgs.mkShell {
            buildInputs = [ pkgs.aws-lc ];

            packages = with pkgs; [
              rustPackages_1_100.cargo
              rustPackages_1_100.clippy
              cmake
              cue
              jq
              nixfmt
              pkg-config
              rust-analyzer
              rustPackages_1_100.rustc
              rustPackages_1_100.rustfmt
            ];

            env = {
              AWS_LC_SYS_USE_SYSTEM = "1";
              RUST_SRC_PATH = "${pkgs.rustPackages_1_100.rustPlatform.rustLibSrc}";
            };
          };
        }
      );

      formatter = forAllSystems ({ pkgs, ... }: pkgs.nixfmt-tree);
    };
}
