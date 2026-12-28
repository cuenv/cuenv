use super::{NixReads, devenv, flakes};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// A checkout holding `files`, and what its flake at the root reads.
fn reads(files: &[(&str, &str)]) -> NixReads {
    let root = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    flakes(root.path(), &[PathBuf::new()])
}

fn paths(reads: &NixReads) -> BTreeSet<&str> {
    reads
        .paths
        .iter()
        .map(|path| path.to_str().expect("utf-8"))
        .collect()
}

#[test]
fn a_flake_without_local_files_reads_nothing_more() {
    let found = reads(&[(
        "flake.nix",
        r#"{
          description = "x"; # ./commented/out.nix
          /* ./also/commented.nix */
          inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
          outputs = { self, nixpkgs }: {
            devShells.default = nixpkgs.mkShell { buildInputs = [ ]; };
            note = "see ./not/a/path in a string";
            script = ''
              cp ./also/not/a/path .
            '';
            nixpkgs-path = <nixpkgs/lib>;
          };
        }"#,
    )]);
    assert_eq!(found, NixReads::default(), "{found:?}");
}

#[test]
fn a_path_literal_and_what_it_imports_are_read() {
    let found = reads(&[
        (
            "flake.nix",
            r"{ outputs = { self }: { shell = import ./nix/shell.nix { }; data = builtins.readFile ./nix/data.json; }; }",
        ),
        ("nix/shell.nix", "{ }: import ../tools/tools.nix"),
        ("tools/tools.nix", "{ x = ./extra.txt; }"),
        ("tools/unrelated.txt", "x"),
    ]);
    assert_eq!(found.unknown, None, "{found:?}");
    assert_eq!(
        paths(&found),
        BTreeSet::from([
            "nix/data.json",
            "nix/shell.nix",
            "tools/extra.txt",
            "tools/tools.nix"
        ]),
    );
}

#[test]
fn a_directory_is_read_with_every_nix_file_in_it() {
    let found = reads(&[
        ("flake.nix", "{ x = import ./modules; }"),
        ("modules/default.nix", "{ }"),
        ("modules/deep/more.nix", "{ y = ../../other/other.nix; }"),
        ("other/other.nix", "{ }"),
    ]);
    assert_eq!(found.unknown, None, "{found:?}");
    assert!(paths(&found).contains("modules"), "{found:?}");
    assert!(paths(&found).contains("other/other.nix"), "{found:?}");
}

#[test]
fn a_path_without_a_leading_dot_is_a_path_too() {
    let found = reads(&[
        ("flake.nix", "{ x = import nix/shell.nix; }"),
        ("nix/shell.nix", "{ }"),
    ]);
    assert_eq!(
        paths(&found),
        BTreeSet::from(["nix/shell.nix"]),
        "{found:?}"
    );
}

#[test]
fn a_path_in_an_interpolation_is_read() {
    let found = reads(&[(
        "flake.nix",
        r#"{ x = "${./nix/file.txt}"; y = ''a ${./nix/other.txt} b''; }"#,
    )]);
    assert_eq!(
        paths(&found),
        BTreeSet::from(["nix/file.txt", "nix/other.txt"]),
        "{found:?}"
    );
}

#[test]
fn the_flakes_own_directory_is_everything_it_holds() {
    for text in [
        "{ src = ./.; }",
        "{ outputs = { self }: { src = self; }; }",
        r#"{ outputs = { self }: { x = self + "/file"; }; }"#,
        r#"{ outputs = { self }: { x = "${self}/file"; }; }"#,
        "{ outputs = { self }: { x = self.outPath; }; }",
        "{ outputs = { self, ... }: { x = ./nix/../.; }; }",
    ] {
        let found = reads(&[("flake.nix", text)]);
        assert!(
            found.paths.contains(std::path::Path::new("")),
            "{text}: {found:?}"
        );
    }
    let found = reads(&[(
        "flake.nix",
        "{ outputs = { self, nixpkgs }: { x = self.packages; y = self.lastModified; }; }",
    )]);
    assert_eq!(found, NixReads::default(), "{found:?}");
}

#[test]
fn what_the_text_cannot_say_is_unknown() {
    for (text, reason) in [
        (r"{ x = ./dir/${name}; }", "interpolation"),
        (r#"{ inputs.local.url = "path:./sub"; }"#, "local path"),
        (r#"{ inputs.local.url = "git+file:../x"; }"#, "local path"),
        ("{ x = /etc/hosts; }", "absolute path"),
        ("{ x = ~/file; }", "home directory"),
        ("{ x = ../../outside.nix; }", "outside the checkout"),
        ("{ x = builtins.getFlake \"x\"; }", "getFlake"),
        ("{ x = \"unclosed; }", "not closed"),
    ] {
        let found = reads(&[("flake.nix", text)]);
        let said = found.unknown.clone().unwrap_or_default();
        assert!(said.contains(reason), "{text}: {said}");
    }
}

#[test]
fn a_missing_flake_reads_nothing() {
    assert_eq!(reads(&[("other.txt", "x")]), NixReads::default());
}

#[test]
fn the_flakes_of_every_directory_given_are_read() {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(root.path().join("apps/web")).expect("mkdir");
    std::fs::write(root.path().join("flake.nix"), "{ x = ./one.nix; }").expect("write");
    std::fs::write(root.path().join("apps/web/flake.nix"), "{ x = ./two.nix; }").expect("write");
    let found = flakes(
        root.path(),
        &[
            PathBuf::from("apps/web"),
            PathBuf::from("apps"),
            PathBuf::new(),
        ],
    );
    assert_eq!(
        paths(&found),
        BTreeSet::from(["apps/web/two.nix", "one.nix"])
    );
}

#[test]
fn a_devenv_shell_reads_its_nix_files_and_the_local_files_it_imports() {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(root.path().join("app/modules")).expect("mkdir");
    std::fs::write(
        root.path().join("app/devenv.nix"),
        "{ imports = [ ./modules/extra.nix ]; }",
    )
    .expect("write");
    std::fs::write(
        root.path().join("app/modules/extra.nix"),
        "{ x = ./data.json; }",
    )
    .expect("write");
    std::fs::write(
        root.path().join("app/devenv.yaml"),
        "inputs:\n  nixpkgs:\n    url: github:cachix/devenv-nixpkgs/rolling\nimports:\n  - ./shared\n  - nixpkgs/foo\n",
    )
    .expect("write");
    let found = devenv(root.path(), std::path::Path::new("app"));
    assert_eq!(found.unknown, None, "{found:?}");
    assert_eq!(
        paths(&found),
        BTreeSet::from([
            "app/modules/extra.nix",
            "app/modules/data.json",
            "app/shared"
        ]),
    );

    std::fs::write(
        root.path().join("app/devenv.yaml"),
        "inputs:\n  local:\n    url: path:../elsewhere\n",
    )
    .expect("write");
    let found = devenv(root.path(), std::path::Path::new("app"));
    assert!(
        found
            .unknown
            .is_some_and(|said| said.contains("local path"))
    );
}
