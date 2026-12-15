//! Module CLI argument expectations recorded from Go CUE v0.18.0.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::path::Path;
use std::process::{Command, Output};

fn rscue(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rscue"))
        .args(args)
        .current_dir(dir)
        .env("CUE_REGISTRY", "r.example")
        .env("CUE_CACHE_DIR", dir.join("cache"))
        .output()
        .unwrap()
}

#[test]
fn mod_argument_errors_match_go() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["-C", "missing", "mod", "tidy", "--bogus"],
            "chdir missing: no such file or directory\n",
        ),
        (
            &["mod"],
            "mod must be run as one of its subcommands\nRun 'cue help mod' for known subcommands.\n",
        ),
        (
            &["mod", "bogus", "--bogus"],
            "mod must be run as one of its subcommands: unknown subcommand \"bogus\"\nRun 'cue help mod' for known subcommands.\n",
        ),
        (
            &["mod", "help"],
            "mod must be run as one of its subcommands: unknown subcommand \"help\"\nRun 'cue help mod' for known subcommands.\n",
        ),
        (
            &["mod", "--bogus", "init"],
            "mod must be run as one of its subcommands\nRun 'cue help mod' for known subcommands.\n",
        ),
        (&["mod", "init", "--bogus"], "unknown flag: --bogus\n"),
        (&["mod", "resolve", "--bogus=x"], "unknown flag: --bogus\n"),
        (&["mod", "tidy", "--bogus"], "unknown flag: --bogus\n"),
        (
            &["-C", ".", "mod", "init", "-fz"],
            "unknown shorthand flag: 'z' in -z\n",
        ),
        (
            &["mod", "init", "--source"],
            "flag needs an argument: --source\n",
        ),
        (
            &["mod", "init", "--source", "--bogus"],
            "unrecognized source kind \"--bogus\"\n",
        ),
        (
            &["mod", "init", "--force=no", "--force=false"],
            "invalid argument \"no\" for \"-f, --force\" flag: must be true or false\n",
        ),
        (
            &["mod", "resolve", "--deps="],
            "invalid argument \"\" for \"--deps\" flag: must be true or false\n",
        ),
        (
            &["mod", "tidy", "--local-only=bogus"],
            "invalid argument \"bogus\" for \"--local-only\" flag: must be true or false\n",
        ),
        (
            &["mod", "tidy", "--check", "false"],
            "accepts 0 arg(s), received 1\n",
        ),
        (
            &["mod", "init", "-C", "."],
            "invalid argument \".\" for \"-C, --chdir\" flag: must be the first argument\n",
        ),
    ];
    for (args, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let output = rscue(dir.path(), args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            *expected,
            "{args:?}"
        );
        assert!(!dir.path().join("cue.mod").exists(), "{args:?}");
    }
}

#[test]
fn mod_boolean_flags_use_pflag_spellings() {
    for flags in [
        &["--force"][..],
        &["--force=false"],
        &["--force=true"],
        &["-f=False"],
        &["-f", "--force=0", "--force=1"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let output = rscue(
            dir.path(),
            &["mod", "init"]
                .into_iter()
                .chain(flags.iter().copied())
                .collect::<Vec<_>>(),
        );
        assert!(output.status.success(), "{flags:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).unwrap(),
            "module: \"cue.example\"\nlanguage: version: \"v0.18.0\"\n"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let output = rscue(
        dir.path(),
        &[
            "mod",
            "-E",
            "resolve",
            "--deps=T",
            "x.example@v0.1.0",
            "--deps=F",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"r.example/x.example:v0.1.0\n");

    let path = dir.path().join("cue.mod/module.cue");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    let unformatted = "module:\"x.example\"\nlanguage:{version:\"v0.18.0\"}\n";
    std::fs::write(&path, unformatted).unwrap();
    let output = rscue(dir.path(), &["mod", "tidy", "--check"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), unformatted);
    let output = rscue(dir.path(), &["mod", "tidy", "--check=0"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "module: \"x.example\"\nlanguage: version: \"v0.18.0\"\n"
    );
}

#[test]
fn mod_help_uses_cobra_usage() {
    let dir = tempfile::tempdir().unwrap();
    let output = rscue(dir.path(), &["mod", "help", "--help"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Mod groups commands which operate on CUE modules.\n"));
    assert!(stdout.contains("Usage:\n  cue mod <cmd> [arguments] [flags]\n  cue mod [command]\n"));
    assert!(
        stdout
            .ends_with("Use \"cue mod [command] --help\" for more information about a command.\n")
    );

    for (subcommand, usage) in [
        ("init", "[module] [flags]"),
        ("resolve", "[<modulepath>[@<version>] ...] [flags]"),
        ("tidy", "[flags]"),
    ] {
        let output = rscue(dir.path(), &["mod", subcommand, "--help=1"]);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(&format!("\nUsage:\n  cue mod {subcommand} {usage}\n")));
        assert!(stdout.contains("--help[=true|false]"));
        assert!(stdout.contains("Global Flags:\n  -E, --all-errors[=true|false]"));
    }
}
