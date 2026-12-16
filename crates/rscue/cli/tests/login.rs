//! `rscue login` end to end (expected output and files checked against Go `cue` v0.18.0).
#![expect(
    clippy::expect_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::path::Path;
use std::process::{Command, Output};

use rscue_loader::testing::{DeviceLogin, MockRegistry};

/// Registry argument, extra arguments and expected message.
type Case<'a> = (Option<&'a str>, &'a [&'a str], &'a str);

fn rscue_login(config_dir: &Path, registry: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rscue"));
    command
        .arg("login")
        .args(args)
        .env("CUE_CONFIG_DIR", config_dir)
        .env_remove("CUE_REGISTRY");
    if let Some(registry) = registry {
        command.env("CUE_REGISTRY", registry);
    }
    command.output().expect("run rscue")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn token_flag_stores_logins_like_go() {
    let dir = tempfile::tempdir().unwrap();
    let logins = dir.path().join("logins.json");

    let out = rscue_login(
        dir.path(),
        None,
        &["127.0.0.1:5000", "--token", "appv1_secret"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("Login for 127.0.0.1:5000 stored in {}\n", logins.display())
    );

    // A second login keeps the first; the file matches Go's byte for byte.
    let out = rscue_login(dir.path(), None, &["other.example", "--token", "abcv12_x"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&logins).unwrap(),
        "{\n\t\"registries\": {\n\t\t\"127.0.0.1:5000\": {\n\t\t\t\"access_token\": \"appv1_secret\"\n\t\t},\n\t\t\"other.example\": {\n\t\t\t\"access_token\": \"abcv12_x\"\n\t\t}\n\t}\n}\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&logins).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn login_errors_match_go() {
    let dir = tempfile::tempdir().unwrap();
    let cases: [Case; 5] = [
        (
            None,
            &["a.example", "--token="],
            "the --token flag needs a non-empty string",
        ),
        (
            None,
            &["a.example", "--token", "nope"],
            "unknown token format, expected a prefix like appv1_",
        ),
        (
            None,
            &["a.example", "--token", "appv1_"],
            "unknown token format, expected a prefix like appv1_",
        ),
        (
            Some("example.com/x=b.example,a.example"),
            &["--token", "appv1_x"],
            "need a single CUE registry to log into",
        ),
        (
            Some("none"),
            &["--token", "appv1_x"],
            "no CUE registry to log into",
        ),
    ];
    for (registry, args, expected) in cases {
        let out = rscue_login(dir.path(), registry, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&out).contains(expected),
            "{args:?}: {}",
            stderr(&out)
        );
    }
    assert!(!dir.path().join("logins.json").exists());
}

#[test]
fn login_reports_an_unavailable_config_directory() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rscue"))
        .arg("login")
        .current_dir(dir.path())
        .env("CUE_REGISTRY", "r.example")
        .env_remove("CUE_CONFIG_DIR")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("APPDATA")
        .output()
        .unwrap();
    let reason = if cfg!(windows) {
        "%AppData% is not defined"
    } else if cfg!(target_os = "macos") {
        "$HOME is not defined"
    } else {
        "neither $XDG_CONFIG_HOME nor $HOME are defined"
    };
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, [] as [u8; 0]);
    assert_eq!(
        stderr(&out),
        format!(
            "cannot find the path to store CUE registry logins: cannot determine system config directory (consider setting $CUE_CONFIG_DIR): {reason}\n"
        )
    );
}

/// Registry parse errors print as Go `cue` v0.18.0 prints them: bare for the argument, which has
/// no catch-all default, and as a bad `CUE_REGISTRY` value otherwise.
#[test]
fn registry_errors_match_go() {
    let dir = tempfile::tempdir().unwrap();
    let cases: [Case; 4] = [
        (
            None,
            &["example.com/x=a.example"],
            "no default catch-all registry provided",
        ),
        (
            None,
            &["nodot"],
            r#"invalid registry "nodot": invalid host name "nodot" in registry"#,
        ),
        (
            None,
            &["a.example/UPPER"],
            r#"invalid registry "a.example/UPPER": invalid reference syntax ("a.example/UPPER")"#,
        ),
        (
            Some("nodot"),
            &[],
            r#"bad value for registry: invalid registry "nodot": invalid host name "nodot" in registry"#,
        ),
    ];
    for (registry, args, expected) in cases {
        let mut args = args.to_vec();
        args.extend(["--token", "appv1_x"]);
        let out = rscue_login(dir.path(), registry, &args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = stderr(&out);
        let line = err.lines().next().unwrap_or_default();
        assert!(
            line.ends_with(expected) && !line.contains("OCI registry error"),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn device_flow_stores_the_granted_token() {
    let registry = MockRegistry::start();
    registry.enable_device_login(DeviceLogin {
        device_code: "dev-code".into(),
        user_code: "ABCD-1234".into(),
        access_token: "granted".into(),
        refresh_token: "refresh".into(),
        expires_in: 3600,
        // Each poll tries two auth styles, so 2 pending answers make the client poll again.
        pending_polls: 2,
    });
    let dir = tempfile::tempdir().unwrap();
    let host = registry.host();

    // Without an argument, CUE_REGISTRY names the registry.
    let out = rscue_login(dir.path(), Some(&host), &[]);

    assert!(out.status.success(), "{}", stderr(&out));
    let logins = dir.path().join("logins.json");
    assert_eq!(
        stdout(&out),
        format!(
            "Enter the code ABCD-1234 via: http://{host}/login/device\nOr just open: http://{host}/login/device?code=ABCD-1234\n\nLogin for {host} stored in {}\n",
            logins.display()
        )
    );
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&logins).unwrap()).unwrap();
    let login = &stored["registries"][&host];
    assert_eq!(login["access_token"], "granted");
    assert_eq!(login["refresh_token"], "refresh");
    assert_eq!(login["token_type"], "Bearer");
    // Stored in UTC, truncated to whole seconds.
    let expiry = login["expiry"].as_str().unwrap();
    assert!(expiry.ends_with('Z') && !expiry.contains('.'), "{expiry}");
}
