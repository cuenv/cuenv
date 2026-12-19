//! Registry authentication end to end: `UreqOciRegistryClient` against the [`MockRegistry`], with
//! `logins.json` and Docker config passed in through an [`Environment`] (Go `modconfig` +
//! `ociauth` parity).
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::loader::{
    CueModuleRegistryNewArgs, CuePackageLoaderNewArgs, PackageLoaderLoadPackageArgs,
};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rscue_core::{InMemorySourceMap, OsFileSystem, VecDiagnosticSink};
use rscue_loader::auth::Environment;
use rscue_loader::testing::{MockRegistry, OAuthRefresh, RecordedRequest, TokenCredential};
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CueModuleRegistry, CuePackageLoader, CueRegistryConfig,
    DefaultBuildFilter, FastHeaderScanner, LoadOptions, LoaderError, OciRegistryClient,
    PackageLoader, UreqOciRegistryClient,
};

const MODULE: &str = "example.com/demo";
const VERSION: &str = "v0.1.0";

struct Setup {
    registry: MockRegistry,
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let registry = MockRegistry::start();
        let files = [
            (
                "cue.mod/module.cue",
                "module: \"example.com/demo@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("x.cue", "package demo\n"),
        ];
        registry.push_module(MODULE, VERSION, &files);
        Self {
            registry,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn config_dir(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    fn logins_path(&self) -> PathBuf {
        self.config_dir().join("logins.json")
    }

    fn write_logins(&self, json: &str) {
        std::fs::create_dir_all(self.config_dir()).unwrap();
        std::fs::write(self.logins_path(), json).unwrap();
    }

    /// An environment with private config and home directories, plus `extra`.
    fn env(&self, extra: &[(&str, String)]) -> Environment {
        let home = self.dir.path().join("home").display().to_string();
        let mut vars = vec![
            ("CUE_CONFIG_DIR", self.config_dir().display().to_string()),
            ("HOME", home.clone()),
            ("USERPROFILE", home),
        ];
        vars.extend(extra.iter().cloned());
        Environment::from_vars(vars)
    }

    fn docker_auths(&self, entry: &str) -> Environment {
        let host = self.registry.host();
        self.env(&[(
            "DOCKER_AUTH_CONFIG",
            format!(r#"{{"auths":{{"{host}":{entry}}}}}"#),
        )])
    }

    fn client(&self, env: Environment) -> UreqOciRegistryClient {
        UreqOciRegistryClient::with_environment(
            CueRegistryConfig::parse(&self.registry.host()).unwrap(),
            env,
        )
    }

    fn requests_to(&self, path: &str) -> Vec<RecordedRequest> {
        self.registry
            .recorded_requests()
            .into_iter()
            .filter(|r| r.target.split('?').next() == Some(path))
            .collect()
    }

    fn import_error(&self, env: Environment) -> String {
        let registry = CueModuleRegistry::new(CueModuleRegistryNewArgs {
            fs: OsFileSystem,
            mod_parser: CueModFileParser,
            registry: self.client(env),
            allow_disk_cache_write: true,
        });
        let mut loader = CuePackageLoader::new(CuePackageLoaderNewArgs {
            registry,
            scanner: FastHeaderScanner,
            mod_parser: CueModFileParser,
            filter: DefaultBuildFilter,
        });
        let work = self.dir.path();
        std::fs::create_dir(work.join("cue.mod")).unwrap();
        std::fs::write(
            work.join("cue.mod/module.cue"),
            "module: \"test.org\"\nlanguage: version: \"v0.8.0\"\ndeps: \"example.com/demo\": v: \"v0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            work.join("main.cue"),
            "package main\nimport \"example.com/demo\"\n",
        )
        .unwrap();
        let options = LoadOptions {
            writable_cache: Some(CueCacheLayout::from_cue_cache_dir(work.join("cache"))),
            ..Default::default()
        };
        loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: work,
                target: ".",
                options: &options,
                source_map: &mut InMemorySourceMap::new(),
                diagnostics: &mut VecDiagnosticSink::new(),
            })
            .unwrap_err()
            .to_string()
    }
}

fn fetch(client: &UreqOciRegistryClient) -> Result<(), String> {
    client
        .fetch_module_archive(MODULE, VERSION)
        .map(drop)
        .map_err(|e| e.to_string())
}

fn basic_header(user: &str, pass: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{user}:{pass}")))
}

fn form_value(body: &str, key: &str) -> Option<String> {
    body.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.replace("%3A", ":").replace("%2F", "/").replace('+', " "))
    })
}

#[test]
fn docker_basic_credentials_are_exchanged_for_a_bearer_token() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("tok");
    setup
        .registry
        .require_token_credentials(TokenCredential::basic("user", "pw"));
    let auth = STANDARD.encode("user:pw");
    let client = setup.client(setup.docker_auths(&format!(r#"{{"auth":"{auth}"}}"#)));

    fetch(&client).unwrap();

    // One token serves the manifest and both blobs.
    let token_requests = setup.requests_to("/token");
    assert_eq!(token_requests.len(), 1, "{token_requests:?}");
    assert_eq!(token_requests[0].method, "GET");
    assert_eq!(
        token_requests[0].authorization.as_deref(),
        Some(basic_header("user", "pw").as_str())
    );
    assert!(
        token_requests[0]
            .target
            .contains("scope=repository%3Aexample.com%2Fdemo%3Apull"),
        "{}",
        token_requests[0].target
    );

    // Without credentials the token server refuses.
    let anonymous = Setup::new();
    anonymous.registry.require_bearer_token("tok");
    anonymous
        .registry
        .require_token_credentials(TokenCredential::basic("user", "pw"));
    let err = fetch(&anonymous.client(anonymous.env(&[]))).unwrap_err();
    assert!(err.contains("401"), "{err}");
}

#[test]
fn basic_challenge_is_answered_with_docker_credentials() {
    let setup = Setup::new();
    setup.registry.require_basic_auth("user", "pw");
    let auth = STANDARD.encode("user:pw");
    let client = setup.client(setup.docker_auths(&format!(r#"{{"auth":"{auth}"}}"#)));

    fetch(&client).unwrap();

    // After the first challenge, Basic credentials are sent up front.
    let requests = setup.registry.recorded_requests();
    let unauthorized = requests
        .iter()
        .filter(|r| r.authorization.is_none())
        .count();
    assert_eq!(unauthorized, 1, "{requests:?}");
    assert_eq!(
        setup.requests_to("/token"),
        [] as [rscue_loader::testing::RecordedRequest; 0]
    );
}

#[test]
fn rejected_basic_credentials_report_the_registry_and_import() {
    let setup = Setup::new();
    setup.registry.require_basic_auth("user", "pw");
    let err = setup.import_error(setup.docker_auths(r#"{"username":"user","password":"wrong"}"#));
    let host = setup.registry.host();
    assert_eq!(
        err,
        format!(
            "test.org@v0: import failed: cannot find package \"example.com/demo\": module example.com/demo@v0.1.0 in registry \"{host}\": 401 Unauthorized: authentication required: invalid user-password credentials:\n    ./main.cue:2:8"
        )
    );
}

#[test]
fn podman_credentials_fill_hosts_missing_from_docker_config() {
    let setup = Setup::new();
    setup.registry.require_basic_auth("someone", "something");
    let docker = setup.dir.path().join("dockerconfig");
    let runtime = setup.dir.path().join("xdgrun");
    std::fs::create_dir(&docker).unwrap();
    std::fs::create_dir_all(runtime.join("containers")).unwrap();
    std::fs::write(
        docker.join("config.json"),
        r#"{"auths":{"unrelated.example.com":{"username":"someone","password":"something"}}}"#,
    )
    .unwrap();
    let host = setup.registry.host();
    std::fs::write(
        runtime.join("containers/auth.json"),
        format!(r#"{{"auths":{{"{host}":{{"username":"someone","password":"something"}}}}}}"#),
    )
    .unwrap();
    let client = setup.client(setup.env(&[
        ("DOCKER_CONFIG", docker.display().to_string()),
        ("XDG_RUNTIME_DIR", runtime.display().to_string()),
    ]));

    fetch(&client).unwrap();
}

#[test]
fn identity_token_is_exchanged_with_a_refresh_grant() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("tok");
    setup
        .registry
        .require_token_credentials(TokenCredential::RefreshToken("idtok".into()));
    let client = setup.client(setup.docker_auths(r#"{"identitytoken":"idtok"}"#));

    fetch(&client).unwrap();

    let posts = setup.requests_to("/token");
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].method, "POST");
    let body = &posts[0].body;
    assert_eq!(
        form_value(body, "grant_type").as_deref(),
        Some("refresh_token")
    );
    assert_eq!(form_value(body, "refresh_token").as_deref(), Some("idtok"));
    assert_eq!(
        form_value(body, "client_id").as_deref(),
        Some("cuelabs-ociauth")
    );
    assert_eq!(form_value(body, "service").as_deref(), Some("mock"));
    assert_eq!(
        form_value(body, "scope").as_deref(),
        Some("repository:example.com/demo:pull")
    );
}

#[test]
fn refresh_grant_not_found_falls_back_to_a_token_get() {
    let setup = Setup::new();
    // The token server has no refresh grant support: POST answers 404.
    setup.registry.require_bearer_token("tok");
    let client = setup.client(setup.docker_auths(r#"{"identitytoken":"idtok"}"#));

    fetch(&client).unwrap();

    let methods: Vec<String> = setup
        .requests_to("/token")
        .into_iter()
        .map(|r| r.method)
        .collect();
    assert_eq!(methods, ["POST", "GET"]);
}

#[test]
fn registry_token_is_sent_without_a_challenge() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("regtok");
    let client = setup.client(setup.docker_auths(r#"{"registrytoken":"regtok"}"#));

    fetch(&client).unwrap();

    let requests = setup.registry.recorded_requests();
    assert!(
        requests
            .iter()
            .all(|r| r.authorization.as_deref() == Some("Bearer regtok")),
        "{requests:?}"
    );
}

#[test]
fn rejected_cached_token_is_replaced_before_expiry() {
    let setup = Setup::new();
    let client = setup.client(setup.env(&[]));
    setup.registry.require_bearer_token("original");
    fetch(&client).unwrap();

    setup.registry.require_bearer_token("replacement");
    fetch(&client).unwrap();
    fetch(&client).unwrap();

    // Only the original challenge and the first rejection should need token exchanges.
    assert_eq!(setup.requests_to("/token").len(), 2);
}

#[test]
fn rejected_fresh_token_is_an_error() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("good");
    setup.registry.set_issued_token("bad");

    let err = fetch(&setup.client(setup.env(&[]))).unwrap_err();

    assert!(
        err.contains("unauthorized response with freshly acquired auth token"),
        "{err}"
    );
}

fn write_login(setup: &Setup, access_token: &str) {
    let host = setup.registry.host();
    setup.write_logins(&format!(
        r#"{{"registries":{{"{host}":{{"access_token":"{access_token}","token_type":"bearer"}}}}}}"#
    ));
}

fn authorizations(setup: &Setup) -> Vec<Option<String>> {
    setup
        .registry
        .recorded_requests()
        .into_iter()
        .map(|r| r.authorization)
        .collect()
}

#[test]
fn cue_login_token_is_sent_up_front() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("login-tok");
    setup.registry.set_issued_token("anonymous");
    write_login(&setup, "login-tok");

    fetch(&setup.client(setup.env(&[]))).unwrap();

    assert!(
        authorizations(&setup)
            .iter()
            .all(|a| a.as_deref() == Some("Bearer login-tok")),
        "{:?}",
        setup.registry.recorded_requests()
    );
}

/// Go layers the login token's transport over `ociauth`, which replaces the header whenever it
/// holds a token of its own, such as a Docker `registrytoken`.
#[test]
fn docker_registry_token_replaces_the_login_token() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("docker-tok");
    write_login(&setup, "login-tok");

    fetch(&setup.client(setup.docker_auths(r#"{"registrytoken":"docker-tok"}"#))).unwrap();

    assert!(
        authorizations(&setup)
            .iter()
            .all(|a| a.as_deref() == Some("Bearer docker-tok")),
        "{:?}",
        setup.registry.recorded_requests()
    );
}

/// A refused login token still gets `ociauth`'s challenge handling.
#[test]
fn challenge_on_a_logged_in_host_is_answered() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("tok");
    write_login(&setup, "stale-login");

    fetch(&setup.client(setup.env(&[]))).unwrap();

    let auths = authorizations(&setup);
    assert_eq!(auths[0].as_deref(), Some("Bearer stale-login"), "{auths:?}");
    assert_eq!(setup.requests_to("/token").len(), 1);
}

/// `credsStore` credentials reach the token server: a real `docker-credential-*` program on the
/// client's `PATH`.
#[cfg(unix)]
#[test]
fn credential_helper_credentials_are_exchanged_for_a_bearer_token() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new();
    setup.registry.require_bearer_token("tok");
    setup
        .registry
        .require_token_credentials(TokenCredential::basic("helper-user", "helper-pw"));
    let bin = setup.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let helper = bin.join("docker-credential-fake");
    std::fs::write(
        &helper,
        "#!/bin/sh
cat >/dev/null
printf '{\"Username\":\"helper-user\",\"Secret\":\"helper-pw\"}'
",
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = setup.env(&[
        ("DOCKER_AUTH_CONFIG", r#"{"credsStore":"fake"}"#.to_owned()),
        (
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        ),
    ]);

    fetch(&setup.client(env)).unwrap();

    assert_eq!(
        setup.requests_to("/token")[0].authorization.as_deref(),
        Some(basic_header("helper-user", "helper-pw").as_str())
    );
}

/// A huge `expires_in` is capped at `i32::MAX` seconds (about 68 years) like Go's `oauth2`,
/// instead of overflowing the expiry.
#[test]
fn refreshed_login_with_huge_lifetime_is_capped() {
    let setup = Setup::new();
    let host = setup.registry.host();
    setup.registry.require_bearer_token("new-tok");
    setup.registry.set_oauth_refresh(OAuthRefresh {
        refresh_token: "r1".into(),
        access_token: "new-tok".into(),
        expires_in: u64::MAX,
    });
    setup.write_logins(&format!(
        r#"{{"registries":{{"{host}":{{"access_token":"old","refresh_token":"r1","expiry":"2001-01-01T00:00:00Z"}}}}}}"#
    ));

    fetch(&setup.client(setup.env(&[]))).unwrap();

    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(setup.logins_path()).unwrap()).unwrap();
    let year = year_of(stored["registries"][&host]["expiry"].as_str().unwrap());
    let now = year_of(&chrono::Utc::now().to_rfc3339());
    assert!((now + 67..=now + 69).contains(&year), "{year}");
}

#[test]
fn expired_login_is_refreshed_and_written_back() {
    let setup = Setup::new();
    let host = setup.registry.host();
    setup.registry.require_bearer_token("new-tok");
    setup.registry.set_oauth_refresh(OAuthRefresh {
        refresh_token: "r1".into(),
        access_token: "new-tok".into(),
        expires_in: 3600,
    });
    setup.write_logins(&format!(
        r#"{{"registries":{{
            "{host}":{{"access_token":"old-tok","refresh_token":"r1","expiry":"2001-01-01T00:00:00Z"}},
            "other.example":{{"access_token":"keep"}}
        }}}}"#
    ));

    fetch(&setup.client(setup.env(&[]))).unwrap();

    let refreshes = setup.requests_to("/login/oauth/token");
    assert_eq!(refreshes.len(), 1, "{refreshes:?}");
    assert_eq!(
        form_value(&refreshes[0].body, "grant_type").as_deref(),
        Some("refresh_token")
    );
    assert_eq!(
        form_value(&refreshes[0].body, "refresh_token").as_deref(),
        Some("r1")
    );

    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(setup.logins_path()).unwrap()).unwrap();
    let login = &stored["registries"][&host];
    assert_eq!(login["access_token"], "new-tok");
    // The server sent no new refresh token, so the old one is kept.
    assert_eq!(login["refresh_token"], "r1");
    let expiry = year_of(login["expiry"].as_str().unwrap());
    assert!(expiry > 2001, "{login}");
    assert_eq!(
        stored["registries"]["other.example"]["access_token"],
        "keep"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(setup.logins_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // A new client uses the stored token without refreshing again.
    fetch(&setup.client(setup.env(&[]))).unwrap();
    assert_eq!(setup.requests_to("/login/oauth/token").len(), 1);
}

fn year_of(rfc3339: &str) -> i32 {
    rfc3339[..4].parse().unwrap()
}

#[test]
fn expired_login_without_refresh_token_is_an_error() {
    let setup = Setup::new();
    let host = setup.registry.host();
    setup.write_logins(&format!(
        r#"{{"registries":{{"{host}":{{"access_token":"old","expiry":"2001-01-01T00:00:00Z"}}}}}}"#
    ));

    let err = fetch(&setup.client(setup.env(&[]))).unwrap_err();

    assert!(
        err.contains("token expired and refresh token is not set"),
        "{err}"
    );
}

#[test]
fn invalid_logins_file_is_an_error() {
    let cases = [
        (
            r#"{"registries":{"x.example":{"token_type":"bearer"}}}"#,
            "missing access_token for registry x.example",
        ),
        ("{", "cannot load CUE registry logins"),
    ];
    for (contents, expected) in cases {
        let setup = Setup::new();
        setup.write_logins(contents);
        let err = fetch(&setup.client(setup.env(&[]))).unwrap_err();
        assert!(err.contains(expected), "{contents}: {err}");
    }
}

#[test]
fn malformed_logins_reports_the_registry_map_type() {
    let setup = Setup::new();
    setup.write_logins(r#"{"registries": "unexpected json"}"#);

    let err = setup
        .client(setup.env(&[]))
        .fetch_module_manifest(MODULE, VERSION)
        .unwrap_err();
    let LoaderError::AuthError { message } = err else {
        panic!("{err}");
    };
    assert_eq!(
        message,
        "cannot load CUE registry logins: json: cannot unmarshal string into Go struct field Logins.registries of type map[string]cueconfig.RegistryLogin"
    );
}

#[test]
fn bearer_challenge_without_a_realm_reports_the_request_url() {
    let setup = Setup::new();
    setup.registry.require_static_bearer_token("login-tok");
    let host = setup.registry.host();

    let err = setup.import_error(setup.env(&[]));

    assert_eq!(
        err,
        format!(
            "test.org@v0: import failed: cannot find package \"example.com/demo\": module example.com/demo@v0.1.0 in registry \"{host}\": cannot do HTTP request: Get \"http://{host}/v2/example.com/demo/manifests/v0.1.0\": malformed Www-Authenticate header (missing realm):\n    ./main.cue:2:8"
        )
    );
}

#[test]
fn logins_file_defaults_to_the_os_config_dir() {
    let setup = Setup::new();
    setup.registry.require_bearer_token("login-tok");
    // Anonymous token requests get a token the registry refuses, so only the login works.
    setup.registry.set_issued_token("anonymous");
    let root = setup.dir.path();
    let home = root.join("home");
    let config_dir: PathBuf = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else if cfg!(windows) {
        root.join("appdata")
    } else {
        root.join("xdg")
    };
    let logins = config_dir.join("cue").join("logins.json");
    std::fs::create_dir_all(logins.parent().unwrap()).unwrap();
    std::fs::write(
        &logins,
        format!(
            r#"{{"registries":{{"{}":{{"access_token":"login-tok"}}}}}}"#,
            setup.registry.host()
        ),
    )
    .unwrap();
    let path_string = |p: &Path| p.display().to_string();
    let env = Environment::from_vars([
        ("HOME", path_string(&home)),
        ("USERPROFILE", path_string(&home)),
        ("XDG_CONFIG_HOME", path_string(&root.join("xdg"))),
        ("APPDATA", path_string(&root.join("appdata"))),
    ]);

    fetch(&setup.client(env)).unwrap();
}
