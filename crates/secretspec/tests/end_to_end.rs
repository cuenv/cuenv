//! Resolvers against stand-ins for the real stores: a fake `op` executable and
//! a local Infisical server. They prove the whole path (cuenv reference ->
//! SecretSpec provider -> store), including the Infisical OIDC login.

use cuenv_secrets::{SecretError, SecretResolver, SecretSpec};
use cuenv_secretspec::{InfisicalResolver, OnePasswordResolver};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type RequestLog = Arc<Mutex<Vec<Recorded>>>;

fn block_on<T>(future: impl std::future::Future<Output = T>) -> Result<T, std::io::Error> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(future))
}

/// Variables that could select another Infisical login than the test sets.
const CLEARED_INFISICAL: [&str; 7] = [
    "INFISICAL_TOKEN",
    "INFISICAL_CLIENT_ID",
    "INFISICAL_CLIENT_SECRET",
    "INFISICAL_AUTH_JWT",
    "INFISICAL_JWT",
    "INFISICAL_JWT_FILE",
    "INFISICAL_ORGANIZATION_SLUG",
];

fn infisical_env<'a>(set: &[(&'a str, &'a str)]) -> Vec<(&'a str, Option<&'a str>)> {
    let mut vars: Vec<(&str, Option<&str>)> = CLEARED_INFISICAL
        .iter()
        .filter(|name| !set.iter().any(|(set_name, _)| set_name == *name))
        .map(|name| (*name, None))
        .collect();
    vars.extend(set.iter().map(|(name, value)| (*name, Some(*value))));
    vars
}

#[cfg(unix)]
#[test]
fn onepassword_reads_through_the_op_cli_with_vault_section_and_field() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir()?;
    let log = directory.path().join("op.log");
    let script = directory.path().join("op");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$1\" in\n  read) printf 's3cret-value' ;;\n  \
             vault) echo '[]' ;;\n  whoami) echo ok ;;\n  *) exit 1 ;;\nesac\n",
            log.display()
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;

    let path = format!(
        "{}:{}",
        directory.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let value = temp_env::with_vars([("PATH", Some(path.as_str()))], || {
        let resolver = OnePasswordResolver::try_new()?;
        let spec =
            SecretSpec::new(r#"{"ref":"op://Rawkode Academy/Database/Credentials/password"}"#);
        Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve("DB_PASSWORD", &spec))??)
    })?;

    assert_eq!(value, "s3cret-value");
    let calls = std::fs::read_to_string(&log)?;
    assert!(
        calls.contains("read --no-newline op://Rawkode Academy/Database/Credentials/password"),
        "{calls}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn onepassword_reports_a_missing_op_cli_as_a_resolution_failure() -> TestResult {
    let directory = tempfile::tempdir()?;
    let empty_path = directory
        .path()
        .to_str()
        .ok_or("the temporary directory is not UTF-8")?;
    let result = temp_env::with_vars([("PATH", Some(empty_path))], || {
        let resolver = OnePasswordResolver::try_new()?;
        let spec = SecretSpec::new("op://Vault/Item/field");
        Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve("TOKEN", &spec))?)
    })?;
    assert!(
        matches!(result, Err(SecretError::ResolutionFailed { .. })),
        "{result:?}"
    );
    Ok(())
}

struct Recorded {
    request_line: String,
    headers: String,
    body: String,
}

/// Read one HTTP request: its head and body.
fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<(String, String)>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let (head, mut body) = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).to_string();
            break (head, buffer[end + 4..].to_vec());
        }
    };
    let length = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|value| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while body.len() < length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Ok(Some((head, String::from_utf8_lossy(&body).to_string())))
}

/// A one-thread HTTP server answering Infisical's login and secret read.
fn infisical_server(login_path: &'static str) -> std::io::Result<(u16, RequestLog)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let Ok(Some((head, body))) = read_request(&mut stream) else {
                continue;
            };
            let (request_line, headers) = head.split_once("\r\n").unwrap_or((&head, ""));
            let response = if request_line.starts_with(&format!("POST {login_path} ")) {
                r#"{"accessToken":"test-token","expiresIn":3600}"#
            } else if request_line.starts_with("GET /api/v4/secrets/DATABASE_HOST?") {
                r#"{"secret":{"secretKey":"DATABASE_HOST","secretValue":"db.internal","secretValueHidden":false}}"#
            } else {
                r#"{"message":"unexpected request"}"#
            };
            if let Ok(mut recorded) = seen.lock() {
                recorded.push(Recorded {
                    request_line: request_line.to_string(),
                    headers: headers.to_string(),
                    body,
                });
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{response}",
                response.len()
            );
        }
    });
    Ok((port, requests))
}

fn oidc_source(project: &str, port: u16) -> String {
    format!(
        r#"{{"projectId":"{project}","environment":"prod","secretName":"DATABASE_HOST","apiUrl":"http://127.0.0.1:{port}"}}"#
    )
}

#[test]
fn infisical_logs_in_with_oidc_and_reads_the_secret() -> TestResult {
    let (port, requests) = infisical_server("/api/v1/auth/oidc-auth/login")?;
    let source = oidc_source("6575a392d7a5ef0555ade86b", port);
    let vars = infisical_env(&[
        ("INFISICAL_MACHINE_IDENTITY_ID", "identity-1"),
        ("INFISICAL_JWT", "header.payload.signature"),
    ]);
    let value = temp_env::with_vars(vars, || {
        let resolver = InfisicalResolver::try_new()?;
        let spec = SecretSpec::new(source.clone());
        Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve("DATABASE_HOST", &spec))??)
    })?;

    assert_eq!(value, "db.internal");
    let requests = requests
        .lock()
        .map_err(|_| "the request log was poisoned")?;
    assert_eq!(requests.len(), 2, "one login, one read");
    let login = &requests[0];
    assert!(
        login
            .request_line
            .starts_with("POST /api/v1/auth/oidc-auth/login "),
        "{}",
        login.request_line
    );
    assert!(login.body.contains("identity-1"), "{}", login.body);
    assert!(
        login.body.contains("header.payload.signature"),
        "{}",
        login.body
    );
    let read = &requests[1];
    assert!(
        read.request_line
            .starts_with("GET /api/v4/secrets/DATABASE_HOST?")
    );
    assert!(
        read.request_line.contains("environment=prod"),
        "{}",
        read.request_line
    );
    assert!(
        read.request_line
            .contains("projectId=6575a392d7a5ef0555ade86b"),
        "{}",
        read.request_line
    );
    assert!(
        read.headers
            .to_ascii_lowercase()
            .contains("authorization: bearer test-token"),
        "{}",
        read.headers
    );
    Ok(())
}

#[test]
fn infisical_logs_in_once_for_many_secrets() -> TestResult {
    let (port, requests) = infisical_server("/api/v1/auth/oidc-auth/login")?;
    let source = oidc_source("proj", port);
    let vars = infisical_env(&[
        ("INFISICAL_MACHINE_IDENTITY_ID", "identity-1"),
        ("INFISICAL_JWT", "jwt"),
    ]);
    temp_env::with_vars(vars, || {
        let resolver = InfisicalResolver::try_new()?;
        for _ in 0..3 {
            let value =
                block_on(resolver.resolve("DATABASE_HOST", &SecretSpec::new(source.clone())))??;
            assert_eq!(value, "db.internal");
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })?;
    let logins = requests
        .lock()
        .map_err(|_| "the request log was poisoned")?
        .iter()
        .filter(|recorded| recorded.request_line.starts_with("POST "))
        .count();
    assert_eq!(logins, 1, "the access token is reused across reads");
    Ok(())
}

#[test]
fn the_earlier_jwt_variable_still_logs_in() -> TestResult {
    let (port, requests) = infisical_server("/api/v1/auth/oidc-auth/login")?;
    let source = oidc_source("proj", port);
    let vars = infisical_env(&[
        ("INFISICAL_MACHINE_IDENTITY_ID", "identity-1"),
        ("INFISICAL_AUTH_JWT", "old.name.jwt"),
    ]);
    let value = temp_env::with_vars(vars, || {
        let resolver = InfisicalResolver::try_new()?;
        Ok::<_, Box<dyn std::error::Error>>(block_on(
            resolver.resolve("DATABASE_HOST", &SecretSpec::new(source.clone())),
        )??)
    })?;
    assert_eq!(value, "db.internal");
    let requests = requests
        .lock()
        .map_err(|_| "the request log was poisoned")?;
    assert!(
        requests
            .iter()
            .any(|recorded| recorded.body.contains("old.name.jwt")),
        "the login carries the JWT from INFISICAL_AUTH_JWT"
    );
    Ok(())
}

#[test]
fn an_infisical_personal_secret_is_read_by_the_native_resolver() -> TestResult {
    let (port, requests) = infisical_server("/api/v1/auth/oidc-auth/login")?;
    let source = format!(
        r#"{{"projectId":"proj","environment":"prod","secretName":"DATABASE_HOST","type":"personal","apiUrl":"http://127.0.0.1:{port}"}}"#
    );
    let vars = infisical_env(&[
        ("INFISICAL_MACHINE_IDENTITY_ID", "identity-1"),
        ("INFISICAL_JWT", "new.name.jwt"),
    ]);
    let value = temp_env::with_vars(vars, || {
        let resolver = InfisicalResolver::try_new()?;
        Ok::<_, Box<dyn std::error::Error>>(block_on(
            resolver.resolve("DATABASE_HOST", &SecretSpec::new(source.clone())),
        )??)
    })?;
    assert_eq!(value, "db.internal");
    let requests = requests
        .lock()
        .map_err(|_| "the request log was poisoned")?;
    assert!(
        requests
            .iter()
            .any(|recorded| recorded.request_line.contains("type=personal")),
        "the read asks for the personal secret"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_withheld_onepassword_credential_the_host_sets_never_reaches_op() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir()?;
    let script = directory.path().join("op");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase \"$1\" in\n  read) if [ -z \"$OP_SERVICE_ACCOUNT_TOKEN\" ]; then printf absent; else printf present; fi ;;\n  *) echo ok ;;\nesac\n",
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let path = format!(
        "{}:{}",
        directory.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let withheld: std::collections::BTreeSet<String> =
        std::iter::once("OP_SERVICE_ACCOUNT_TOKEN".to_string()).collect();
    let value = temp_env::with_vars(
        [
            ("PATH", Some(path.as_str())),
            ("OP_SERVICE_ACCOUNT_TOKEN", Some("host-token")),
        ],
        || {
            let resolver = OnePasswordResolver::try_new()?;
            let spec = SecretSpec::new("op://Vault/Item/field");
            Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve_with_options(
                cuenv_secrets::ResolveSecret {
                    name: "TOKEN",
                    spec: &spec,
                    withheld_env: &withheld,
                },
            ))??)
        },
    )?;
    assert_eq!(value, "absent", "op ran without the reserved variable");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_onepassword_attribute_reference_is_read_by_op_directly() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir()?;
    let log = directory.path().join("op.log");
    let script = directory.path().join("op");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$1\" in\n  read) printf '123456' ;;\n  *) echo ok ;;\nesac\n",
            log.display()
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let path = format!(
        "{}:{}",
        directory.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let value = temp_env::with_vars([("PATH", Some(path.as_str()))], || {
        let resolver = OnePasswordResolver::try_new()?;
        let spec = SecretSpec::new("op://Vault/Login/one-time password?attribute=otp");
        Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve("OTP", &spec))??)
    })?;
    assert_eq!(value, "123456");
    let calls = std::fs::read_to_string(&log)?;
    assert!(calls.contains("?attribute=otp"), "{calls}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_service_account_without_op_is_read_by_the_native_sdk_resolver() -> TestResult {
    let directory = tempfile::tempdir()?;
    let empty_path = directory
        .path()
        .to_str()
        .ok_or("the temporary directory is not UTF-8")?;
    let home = directory.path().join("home");
    let result = temp_env::with_vars(
        [
            ("PATH", Some(empty_path)),
            ("OP_SERVICE_ACCOUNT_TOKEN", Some("ops_token")),
            ("XDG_CACHE_HOME", home.to_str()),
            ("HOME", home.to_str()),
        ],
        || {
            let resolver = OnePasswordResolver::try_new()?;
            let spec = SecretSpec::new("op://Vault/Item/field");
            Ok::<_, Box<dyn std::error::Error>>(block_on(resolver.resolve("TOKEN", &spec))?)
        },
    )?;
    // The SecretSpec provider would have asked for `op` first; the native
    // resolver, with no SDK installed in the empty cache, falls to its own
    // `op` message.
    let error = result
        .err()
        .ok_or("the read cannot succeed without op or the SDK")?;
    assert!(
        error.to_string().contains("1Password CLI not found"),
        "{error}"
    );
    Ok(())
}
