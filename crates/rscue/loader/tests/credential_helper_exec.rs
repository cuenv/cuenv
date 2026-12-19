//! Runs real `docker-credential-*` programs (shell scripts on a private `PATH`), like Go
//! `ociauth.ExecHelperWithEnv`. Unix-only: the fake helpers are `sh` scripts.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rscue_loader::auth::{
    CredentialEntry, CredentialHelper, CredentialHelperError, Environment, ExecCredentialHelper,
};

fn install_helper(dir: &Path, name: &str, script: &str) {
    let path = dir.join(format!("docker-credential-{name}"));
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn helper_in(dir: &Path) -> ExecCredentialHelper {
    // The helpers need `cat`, which a Nix sandbox has only on the inherited `PATH`.
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    ExecCredentialHelper::new(Environment::from_vars([("PATH", path)]))
}

#[test]
fn helper_output_maps_to_credentials() {
    let dir = tempfile::tempdir().unwrap();
    // Echo the server read from stdin back as the username, to check what was sent.
    install_helper(
        dir.path(),
        "basic",
        r#"[ "$1" = get ] || exit 3; server=$(cat); printf '{"Username":"%s","Secret":"pw"}' "$server""#,
    );
    install_helper(
        dir.path(),
        "token",
        r#"cat >/dev/null; printf '{"Username":"<token>","Secret":"refresh"}'"#,
    );
    let helper = helper_in(dir.path());

    assert_eq!(
        helper.get("basic", "reg.example:5000").unwrap(),
        CredentialEntry {
            username: "reg.example:5000".into(),
            password: "pw".into(),
            ..CredentialEntry::default()
        }
    );
    assert_eq!(
        helper.get("token", "reg.example").unwrap(),
        CredentialEntry {
            refresh_token: "refresh".into(),
            ..CredentialEntry::default()
        }
    );
}

#[test]
fn helper_failures_are_classified_like_go() {
    let dir = tempfile::tempdir().unwrap();
    install_helper(
        dir.path(),
        "nokeys",
        "cat >/dev/null; echo 'credentials not found in native keychain'; exit 1",
    );
    install_helper(
        dir.path(),
        "broken",
        "cat >/dev/null; echo 'store is locked' >&2; exit 1",
    );
    let helper = helper_in(dir.path());

    assert_eq!(
        helper.get("nokeys", "h.example").unwrap(),
        CredentialEntry::default()
    );
    assert_eq!(
        helper.get("broken", "h.example").unwrap_err(),
        CredentialHelperError::Failed("error getting credentials: store is locked".into())
    );
    assert!(matches!(
        helper.get("absent", "h.example").unwrap_err(),
        CredentialHelperError::NotFound(_)
    ));
}
