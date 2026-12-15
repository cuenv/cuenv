//! Docker/OCI credential lookup (`ociauth` parity): config file precedence, `auths` decoding and
//! normalisation, and `credsStore` / `credHelpers` dispatch, with a fake credential helper.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rscue_loader::auth::{
    CredentialEntry, CredentialHelper, CredentialHelperError, DockerConfig, Environment,
};

/// Answers from a fixed table; records `(helper, server)` calls.
#[derive(Default)]
struct FakeHelper {
    answers: HashMap<String, Result<CredentialEntry, CredentialHelperError>>,
    calls: Mutex<Vec<(String, String)>>,
}

impl FakeHelper {
    fn answer(
        mut self,
        helper: &str,
        result: Result<CredentialEntry, CredentialHelperError>,
    ) -> Self {
        self.answers.insert(helper.to_owned(), result);
        self
    }
}

impl CredentialHelper for FakeHelper {
    fn get(&self, helper: &str, server: &str) -> Result<CredentialEntry, CredentialHelperError> {
        self.calls
            .lock()
            .unwrap()
            .push((helper.to_owned(), server.to_owned()));
        self.answers.get(helper).cloned().unwrap_or_else(|| {
            Err(CredentialHelperError::NotFound(format!(
                "no helper {helper}"
            )))
        })
    }
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn basic(user: &str, pass: &str) -> String {
    STANDARD.encode(format!("{user}:{pass}"))
}

fn user_pass(username: &str, password: &str) -> CredentialEntry {
    CredentialEntry {
        username: username.to_owned(),
        password: password.to_owned(),
        ..CredentialEntry::default()
    }
}

fn load(env: &Environment, helper: FakeHelper) -> DockerConfig {
    DockerConfig::load(env, Arc::new(helper)).unwrap()
}

fn entry(config: &DockerConfig, host: &str) -> CredentialEntry {
    config.entry_for_registry(host).unwrap()
}

#[test]
fn auth_field_is_decoded_and_nul_padding_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let auth = STANDARD.encode("user:secret\0\0");
    write(
        &dir.path().join("config.json"),
        &format!(r#"{{"auths":{{"reg.example":{{"auth":"{auth}"}}}}}}"#),
    );
    let env = Environment::from_vars([("DOCKER_CONFIG", dir.path().to_str().unwrap())]);
    let config = load(&env, FakeHelper::default());
    assert_eq!(entry(&config, "reg.example"), user_pass("user", "secret"));
    assert_eq!(entry(&config, "other.example"), CredentialEntry::default());
}

#[test]
fn config_sources_follow_go_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let runtime = dir.path().join("run");
    let docker_dir = dir.path().join("docker");
    let config = |user: &str| {
        format!(
            r#"{{"auths":{{"reg.example":{{"auth":"{}"}}}}}}"#,
            basic(user, "p")
        )
    };
    write(&runtime.join("containers/auth.json"), &config("runtime"));
    let vars = |extra: &[(&str, String)]| {
        let mut vars = vec![
            ("HOME", home.to_str().unwrap().to_owned()),
            ("USERPROFILE", home.to_str().unwrap().to_owned()),
            ("XDG_RUNTIME_DIR", runtime.to_str().unwrap().to_owned()),
            ("DOCKER_CONFIG", docker_dir.to_str().unwrap().to_owned()),
        ];
        vars.extend(extra.iter().cloned());
        Environment::from_vars(vars)
    };

    // Only the containers auth file exists.
    let user = |env: &Environment| entry(&load(env, FakeHelper::default()), "reg.example").username;
    assert_eq!(user(&vars(&[])), "runtime");

    // DOCKER_CONFIG relocates the Docker config even if the named file doesn't exist.
    write(&home.join(".docker/config.json"), r#"{"auths":{}}"#);
    assert_eq!(user(&vars(&[("DOCKER_CONFIG", String::new())])), "runtime");
    write(&home.join(".docker/config.json"), &config("home"));
    assert_eq!(user(&vars(&[])), "runtime");
    assert_eq!(user(&vars(&[("DOCKER_CONFIG", String::new())])), "home");

    // $DOCKER_CONFIG/config.json comes before that.
    write(&docker_dir.join("config.json"), &config("docker-config"));
    assert_eq!(user(&vars(&[])), "docker-config");

    // $DOCKER_AUTH_CONFIG holds the config itself and comes first.
    assert_eq!(user(&vars(&[("DOCKER_AUTH_CONFIG", config("env"))])), "env");
}

#[test]
fn url_keys_are_normalised_to_hosts() {
    let env = |auths: &str| {
        Environment::from_vars([("DOCKER_AUTH_CONFIG", format!(r#"{{"auths":{{{auths}}}}}"#))])
    };
    let (a, b) = (basic("a", "p"), basic("b", "p"));

    let config = load(
        &env(&format!(
            r#""https://index.docker.io/v1/":{{"auth":"{a}"}}"#
        )),
        FakeHelper::default(),
    );
    assert_eq!(entry(&config, "index.docker.io"), user_pass("a", "p"));

    // An exact host key wins over a URL key for the same host.
    let config = load(
        &env(&format!(
            r#""https://h.example/v1/":{{"auth":"{a}"}},"h.example":{{"auth":"{b}"}}"#
        )),
        FakeHelper::default(),
    );
    assert_eq!(entry(&config, "h.example"), user_pass("b", "p"));

    // ... even when several URL keys name it, which would otherwise be ambiguous.
    let config = load(
        &env(&format!(
            r#""https://h.example/v1/":{{"auth":"{a}"}},"http://h.example":{{"auth":"{a}"}},"h.example":{{"auth":"{b}"}}"#
        )),
        FakeHelper::default(),
    );
    assert_eq!(entry(&config, "h.example"), user_pass("b", "p"));

    // Two URL keys for one host are ambiguous.
    let config = load(
        &env(&format!(
            r#""https://h.example/v1/":{{"auth":"{a}"}},"http://h.example":{{"auth":"{b}"}}"#
        )),
        FakeHelper::default(),
    );
    let err = config
        .entry_for_registry("h.example")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(
            r#"more than one auths entry for "h.example" (http://h.example, https://h.example/v1/)"#
        ),
        "{err}"
    );
}

#[test]
fn identity_and_registry_tokens_map_to_refresh_and_access_tokens() {
    let env = Environment::from_vars([(
        "DOCKER_AUTH_CONFIG",
        r#"{"auths":{"a.example":{"identitytoken":"refresh"},"b.example":{"registrytoken":"access"},"c.example":{"identitytoken":"refresh","username":"u"}}}"#,
    )]);
    let config = load(&env, FakeHelper::default());
    assert_eq!(entry(&config, "a.example").refresh_token, "refresh");
    assert_eq!(entry(&config, "b.example").access_token, "access");
    let err = config
        .entry_for_registry("c.example")
        .unwrap_err()
        .to_string();
    assert!(err.contains("ambiguous auth credentials"), "{err}");
}

#[test]
fn credential_helpers_take_precedence_over_auths() {
    let auths = format!(
        r#""auths":{{"h.example":{{"auth":"{}"}}}}"#,
        basic("from-auths", "p")
    );
    let env = |extra: &str| {
        Environment::from_vars([("DOCKER_AUTH_CONFIG", format!("{{{auths},{extra}}}"))])
    };
    let helper_entry = user_pass("from-helper", "s");
    let helper = |result: Result<CredentialEntry, CredentialHelperError>| {
        FakeHelper::default().answer("store", result)
    };

    // credsStore answers for every host; the helper gets the bare host.
    let fake = Arc::new(helper(Ok(helper_entry.clone())));
    let config = DockerConfig::load(&env(r#""credsStore":"store""#), fake.clone()).unwrap();
    assert_eq!(entry(&config, "h.example"), helper_entry);
    assert_eq!(
        *fake.calls.lock().unwrap(),
        [("store".to_owned(), "h.example".to_owned())]
    );

    // A missing credsStore helper falls back to auths; other helper errors do not.
    let not_found = || Err(CredentialHelperError::NotFound("missing".into()));
    let config = load(&env(r#""credsStore":"store""#), helper(not_found()));
    assert_eq!(entry(&config, "h.example"), user_pass("from-auths", "p"));
    let config = load(
        &env(r#""credsStore":"store""#),
        helper(Err(CredentialHelperError::Failed("boom".into()))),
    );
    let err = config
        .entry_for_registry("h.example")
        .unwrap_err()
        .to_string();
    assert!(err.contains("boom"), "{err}");

    // A credHelpers entry is explicit: even a missing helper is an error.
    let config = load(
        &env(r#""credHelpers":{"h.example":"store"}"#),
        helper(not_found()),
    );
    let err = config
        .entry_for_registry("h.example")
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing"), "{err}");
    let config = load(
        &env(r#""credHelpers":{"h.example":"store"}"#),
        helper(Ok(helper_entry.clone())),
    );
    assert_eq!(entry(&config, "h.example"), helper_entry);
}

#[test]
fn invalid_configs_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("{", "invalid config file"),
        (
            r#"{"auths":{"h.example":{"auth":"%%%"}}}"#,
            "cannot decode auth field for \"h.example\": invalid base64-encoded string",
        ),
        (
            &format!(
                r#"{{"auths":{{"h.example":{{"auth":"{}"}}}}}}"#,
                STANDARD.encode(":p")
            ),
            "no username found",
        ),
    ];
    for (contents, expected) in cases {
        write(&dir.path().join("config.json"), contents);
        let env = Environment::from_vars([("DOCKER_CONFIG", dir.path().to_str().unwrap())]);
        let err = DockerConfig::load(&env, Arc::new(FakeHelper::default()))
            .expect_err("load must fail")
            .to_string();
        assert!(err.contains(expected), "{contents}: {err}");
    }
    let env = Environment::from_vars([("DOCKER_AUTH_CONFIG", "nope")]);
    let err = DockerConfig::load(&env, Arc::new(FakeHelper::default()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("invalid config"), "{err}");
}
