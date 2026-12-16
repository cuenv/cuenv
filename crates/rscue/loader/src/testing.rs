//! In-process mock OCI Distribution registry for tests (`mock-registry` feature).
//!
//! Serves and accepts CUE module artifacts (`manifests`, `blobs`, `tags/list`) over plain HTTP on
//! `127.0.0.1`, optionally behind Basic or Bearer auth and repository access restrictions, with an
//! OCI token server (`/token`) and the CUE registry's OAuth endpoints (`/login/oauth/token`,
//! `/login/device/code`). Every request is recorded.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;

use crate::auth::scope::Scope;
use crate::registry::{
    CUE_MODULE_ARTIFACT_TYPE, CUE_MODULE_FILE_MEDIA_TYPE, DownloadedModuleArchive,
    IMAGE_MANIFEST_MEDIA_TYPE, ZIP_MEDIA_TYPE, sha256_digest,
};

/// Predicate deciding which request paths a mock registry allows.
type AllowFn = Box<dyn Fn(&str) -> bool + Send + Sync>;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Default)]
struct State {
    /// `(repository, digest)` → blob bytes.
    blobs: HashMap<(String, String), Vec<u8>>,
    uploads: HashMap<(String, String), Vec<u8>>,
    next_upload: u64,
    /// `(repository, tag or digest)` → manifest JSON.
    manifests: HashMap<(String, String), Manifest>,
    /// Exact request target, including the query, → scripted tags page.
    tag_pages: HashMap<String, (Vec<String>, Option<String>)>,
    /// Path without its query → method → scripted OCI response.
    oci_responses: HashMap<String, HashMap<String, Response>>,
    bearer_token: Option<String>,
    unscoped_push_challenge: bool,
    push_tokens: HashMap<String, Scope>,
    issued_token: Option<String>,
    token_error: Option<Response>,
    direct_auth: Option<DirectAuth>,
    token_credential: Option<TokenCredential>,
    repository_access: Option<RepositoryAccess>,
    oauth_refresh: Option<OAuthRefresh>,
    device_login: Option<DeviceLogin>,
    device_polls: usize,
    response_delay: Duration,
    oci_error: Option<Response>,
    compress_responses: bool,
    requests: Vec<RecordedRequest>,
}

#[derive(Clone)]
struct Manifest {
    media_type: String,
    bytes: Vec<u8>,
}

struct StateStoreManifestArgs<'a0, 'a1, 'a2> {
    repository: &'a0 str,
    reference: &'a1 str,
    digest: &'a2 str,
    manifest: Manifest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    Yes,
    No,
}

impl State {
    fn store_manifest(
        &mut self,
        StateStoreManifestArgs {
            repository,
            reference,
            digest,
            manifest,
        }: StateStoreManifestArgs<'_, '_, '_>,
    ) {
        if reference != digest {
            self.manifests.insert(
                (repository.to_owned(), reference.to_owned()),
                manifest.clone(),
            );
        }
        self.manifests
            .insert((repository.to_owned(), digest.to_owned()), manifest);
    }

    fn bearer_authorizes(
        &self,
        authorization: Option<&str>,
        repository: &str,
        write: WriteMode,
    ) -> bool {
        let write = matches!(write, WriteMode::Yes);
        if self.unscoped_push_challenge && !write {
            return true;
        }
        let Some(expected) = &self.bearer_token else {
            return true;
        };
        let Some(token) = authorization.and_then(|value| value.strip_prefix("Bearer ")) else {
            return false;
        };
        if !write && token == expected {
            return true;
        }
        self.push_tokens.get(token).is_some_and(|granted| {
            let required = if write {
                Scope::repository_push(repository)
            } else {
                Scope::repository_pull(repository)
            };
            granted.contains(&required)
        })
    }
}

struct RepositoryAccess {
    allowed: AllowFn,
    deny_with_unauthorized: bool,
}

enum DirectAuth {
    Basic(String),
    Bearer(String),
}

impl DirectAuth {
    fn expected(&self) -> &str {
        match self {
            Self::Basic(header) | Self::Bearer(header) => header,
        }
    }

    fn challenge(&self) -> &'static str {
        match self {
            Self::Basic(_) => "Basic service=registry",
            Self::Bearer(_) => "Bearer service=registry",
        }
    }

    fn invalid(&self) -> &'static str {
        match self {
            Self::Basic(_) => "invalid user-password credentials",
            Self::Bearer(_) => "invalid bearer credentials",
        }
    }
}

/// A request the mock received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRequest {
    /// The method.
    pub method: String,
    /// Path and query.
    pub target: String,
    /// The authorization.
    pub authorization: Option<String>,
    /// The accept.
    pub accept: Vec<String>,
    /// The body.
    pub body: String,
}

/// What the `/token` server requires before issuing a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenCredential {
    /// `GET /token` with this Basic `Authorization` header.
    Basic {
        /// The username.
        username: String,
        /// The password.
        password: String,
    },
    /// `POST /token` with `grant_type=refresh_token` and this refresh token.
    RefreshToken(String),
}

impl TokenCredential {
    #[must_use]
    /// Returns the basic.
    pub fn basic(username: &str, password: &str) -> Self {
        Self::Basic {
            username: username.to_owned(),
            password: password.to_owned(),
        }
    }
}

/// A refresh grant `POST /login/oauth/token` accepts (CUE registry OAuth, used by `cue login`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthRefresh {
    /// The refresh token.
    pub refresh_token: String,
    /// The access token.
    pub access_token: String,
    /// The expires in.
    pub expires_in: u64,
}

/// An OAuth device authorization `POST /login/device/code` starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceLogin {
    /// The device code.
    pub device_code: String,
    /// The user code.
    pub user_code: String,
    /// Issued once the device code is polled after `pending_polls` "authorization_pending" answers.
    pub access_token: String,
    /// The refresh token.
    pub refresh_token: String,
    /// The expires in.
    pub expires_in: u64,
    /// The pending polls.
    pub pending_polls: usize,
}

/// A mock OCI registry listening on an ephemeral `127.0.0.1` port; shut down on drop.
pub struct MockRegistry {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

/// Arguments for [`respond_to_oci_request`].
pub struct MockRegistryRespondToOciRequestArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    /// The `method` argument.
    pub method: &'a0 str,
    /// The `path` argument.
    pub path: &'a1 str,
    /// The `status` argument.
    pub status: &'static str,
    /// The `headers` argument.
    pub headers: &'a2 [(&'static str, &'a3 str)],
    /// The `body` argument.
    pub body: &'a4 [u8],
}

/// Arguments for [`push_module_with_config_media_type`].
pub struct MockRegistryPushModuleWithConfigMediaTypeArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    K: AsRef<str>,
    V: AsRef<[u8]>,
> {
    /// The `repository` argument.
    pub repository: &'a0 str,
    /// The `tag` argument.
    pub tag: &'a1 str,
    /// The `files` argument.
    pub files: &'a2 [(K, V)],
    /// The `media_type` argument.
    pub media_type: &'a3 str,
}

/// The `DenyWithUnauthorized` switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenyWithUnauthorized {
    /// Enabled.
    Yes,
    /// Disabled.
    No,
}

impl MockRegistry {
    /// Starts the registry on a background thread.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "invariant checked by the surrounding code; the message names it"
    )]
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock registry");
        let addr = listener.local_addr().expect("mock registry address");
        let state = Arc::new(Mutex::new(State::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_thread = {
            let (state, shutdown) = (Arc::clone(&state), Arc::clone(&shutdown));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        let state = Arc::clone(&state);
                        std::thread::spawn(move || {
                            let _ = serve(stream, addr, &state);
                        });
                    }
                }
            })
        };
        Self {
            addr,
            state,
            shutdown,
            accept_thread: Some(accept_thread),
        }
    }

    /// `127.0.0.1:<port>`, usable directly in `CUE_REGISTRY` (localhost defaults to insecure).
    #[must_use]
    pub fn host(&self) -> String {
        self.addr.to_string()
    }

    /// Returns a fixed OCI error from registry operations after direct authentication.
    pub fn fail_oci_requests(&self, code: &str, message: &str) {
        let status = match code {
            "BLOB_UNKNOWN"
            | "BLOB_UPLOAD_UNKNOWN"
            | "MANIFEST_BLOB_UNKNOWN"
            | "MANIFEST_UNKNOWN"
            | "NAME_UNKNOWN" => "404 Not Found",
            "DIGEST_INVALID" | "MANIFEST_INVALID" | "NAME_INVALID" | "SIZE_INVALID"
            | "UNSUPPORTED" => "400 Bad Request",
            "BLOB_UPLOAD_INVALID" | "RANGE_INVALID" => "416 Requested Range Not Satisfiable",
            "UNAUTHORIZED" => "401 Unauthorized",
            "DENIED" => "403 Forbidden",
            "TOOMANYREQUESTS" => "429 Too Many Requests",
            _ => "500 Internal Server Error",
        };
        let mut error = serde_json::json!({ "code": code });
        if !message.is_empty() {
            error["message"] = serde_json::json!(message);
        }
        let response = json_response(status, serde_json::json!({ "errors": [error] }));
        self.lock().oci_error = Some(response);
    }

    /// Scripts the response to an OCI operation after direct authentication.
    pub fn respond_to_oci_request(
        &self,
        MockRegistryRespondToOciRequestArgs {
            method,
            path,
            status,
            headers,
            body,
        }: MockRegistryRespondToOciRequestArgs<'_, '_, '_, '_, '_>,
    ) {
        self.lock()
            .oci_responses
            .entry(path.to_owned())
            .or_default()
            .insert(
                method.to_owned(),
                Response {
                    status,
                    headers: headers
                        .iter()
                        .map(|&(name, value)| (name, value.to_owned()))
                        .collect(),
                    body: body.to_vec(),
                },
            );
    }

    /// Sends gzip responses without Content-Length when the client accepts gzip.
    pub fn compress_responses(&self) {
        self.lock().compress_responses = true;
    }

    /// Requires `Authorization: Bearer <token>` for pulls and a repository-scoped token for pushes.
    /// `/token` issues tokens anonymously unless [`Self::require_token_credentials`] says otherwise.
    pub fn require_bearer_token(&self, token: &str) {
        let mut state = self.lock();
        state.bearer_token = Some(token.to_owned());
        state.push_tokens.clear();
    }

    /// Allows anonymous pulls and requires a token for pushes without advertising a scope.
    pub fn require_bearer_token_for_push(&self, token: &str) {
        self.require_bearer_token(token);
        self.lock().unscoped_push_challenge = true;
    }

    /// Makes `/token` issue `token` instead of the one the registry requires.
    pub fn set_issued_token(&self, token: &str) {
        self.lock().issued_token = Some(token.to_owned());
    }

    /// Refuses requests to the token server with a plain-text forbidden response.
    pub fn deny_token_requests(&self, message: &str) {
        self.lock().token_error = Some(Response::new(
            "403 Forbidden",
            "text/plain",
            message.as_bytes().to_vec(),
        ));
    }

    /// Requires credentials at the `/token` realm. Without a refresh token configured,
    /// `POST /token` answers 404, like a token server without refresh grant support.
    pub fn require_token_credentials(&self, credential: TokenCredential) {
        self.lock().token_credential = Some(credential);
    }

    /// Requires `Authorization: Basic` with these credentials, challenging missing credentials.
    pub fn require_basic_auth(&self, username: &str, password: &str) {
        let header = crate::auth::basic_auth(username, password);
        self.lock().direct_auth = Some(DirectAuth::Basic(header));
    }

    /// Requires a preconfigured Bearer token, with no token server in the challenge.
    pub fn require_static_bearer_token(&self, token: &str) {
        self.lock().direct_auth = Some(DirectAuth::Bearer(format!("Bearer {token}")));
    }

    /// Denies authenticated requests to repositories rejected by `allowed`, using
    /// either a Bearer challenge (401) or a forbidden response (403).
    pub fn restrict_repositories(
        &self,
        allowed: impl Fn(&str) -> bool + Send + Sync + 'static,
        deny_with_unauthorized: DenyWithUnauthorized,
    ) {
        let deny_with_unauthorized = matches!(deny_with_unauthorized, DenyWithUnauthorized::Yes);
        self.lock().repository_access = Some(RepositoryAccess {
            allowed: Box::new(allowed),
            deny_with_unauthorized,
        });
    }

    /// Accepts this refresh grant at `/login/oauth/token`.
    pub fn set_oauth_refresh(&self, refresh: OAuthRefresh) {
        self.lock().oauth_refresh = Some(refresh);
    }

    /// Serves the OAuth device flow at `/login/device/code` and `/login/oauth/token`.
    pub fn enable_device_login(&self, login: DeviceLogin) {
        self.lock().device_login = Some(login);
    }

    /// Delays every response, widening race windows in concurrency tests.
    pub fn set_response_delay(&self, delay: Duration) {
        self.lock().response_delay = delay;
    }

    /// Serves a tag list page at an exact request target, optionally with an OCI Link header.
    pub fn set_tag_page(&self, target: &str, tags: &[impl AsRef<str>], link: Option<&str>) {
        self.lock().tag_pages.insert(
            target.to_owned(),
            (
                tags.iter().map(|tag| tag.as_ref().to_owned()).collect(),
                link.map(str::to_owned),
            ),
        );
    }

    /// Stores a CUE module artifact at `repository:tag`. `files` must contain `cue.mod/module.cue`.
    pub fn push_module<K: AsRef<str>, V: AsRef<[u8]>>(
        &self,
        repository: &str,
        tag: &str,
        files: &[(K, V)],
    ) {
        self.push_module_with_config_media_type(MockRegistryPushModuleWithConfigMediaTypeArgs {
            repository,
            tag,
            files,
            media_type: CUE_MODULE_ARTIFACT_TYPE,
        });
    }

    /// Stores a module artifact with a custom manifest config media type.
    pub fn push_module_with_config_media_type<K: AsRef<str>, V: AsRef<[u8]>>(
        &self,
        MockRegistryPushModuleWithConfigMediaTypeArgs {
            repository,
            tag,
            files,
            media_type,
        }: MockRegistryPushModuleWithConfigMediaTypeArgs<'_, '_, '_, '_, K, V>,
    ) {
        let DownloadedModuleArchive {
            module_file_bytes: module_file,
            zip_bytes,
        } = module_archive(files);
        let config = b"{}".to_vec();
        let mut state = self.lock();
        let mut descriptor = |media_type: &str, bytes: Vec<u8>| {
            let digest = sha256_digest(&bytes);
            let size = bytes.len();
            state
                .blobs
                .insert((repository.to_owned(), digest.clone()), bytes);
            serde_json::json!({ "mediaType": media_type, "digest": digest, "size": size })
        };
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": IMAGE_MANIFEST_MEDIA_TYPE,
            "config": descriptor(media_type, config),
            "layers": [
                descriptor(ZIP_MEDIA_TYPE, zip_bytes),
                descriptor(CUE_MODULE_FILE_MEDIA_TYPE, module_file),
            ],
        })
        .to_string()
        .into_bytes();
        state.store_manifest(StateStoreManifestArgs {
            repository,
            reference: tag,
            digest: &sha256_digest(&manifest),
            manifest: Manifest {
                media_type: IMAGE_MANIFEST_MEDIA_TYPE.to_owned(),
                bytes: manifest,
            },
        });
    }

    /// Request lines received so far, as `"<METHOD> <target>"`.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        self.lock()
            .requests
            .iter()
            .map(|r| format!("{} {}", r.method, r.target))
            .collect()
    }

    /// Requests received so far, with their `Authorization` header and body.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.lock().requests.clone()
    }

    /// Returns the original manifest bytes for a repository tag or digest.
    #[must_use]
    pub fn manifest_bytes(&self, repository: &str, reference: &str) -> Option<Vec<u8>> {
        self.lock()
            .manifests
            .get(&(repository.to_owned(), reference.to_owned()))
            .map(|manifest| manifest.bytes.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for MockRegistry {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Builds a module archive (zip of `files`, where names ending in `/` are directory entries, plus the `cue.mod/module.cue` bytes, which `files` must contain).
#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
pub fn module_archive<K: AsRef<str>, V: AsRef<[u8]>>(files: &[(K, V)]) -> DownloadedModuleArchive {
    let module_file_bytes = files
        .iter()
        .find(|(name, _)| name.as_ref() == "cue.mod/module.cue")
        .map(|(_, bytes)| bytes.as_ref().to_vec())
        .expect("module files must include cue.mod/module.cue");
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        for (name, bytes) in files {
            let options = zip::write::SimpleFileOptions::default();
            // A name ending in `/` is written as a directory entry.
            if name.as_ref().ends_with('/') {
                zip.add_directory(name.as_ref(), options).expect("zip dir");
                continue;
            }
            zip.start_file(name.as_ref(), options).expect("zip entry");
            zip.write_all(bytes.as_ref()).expect("zip write");
        }
        zip.finish().expect("zip finish");
    }
    DownloadedModuleArchive {
        module_file_bytes,
        zip_bytes,
    }
}

/// Decodes an `application/x-www-form-urlencoded` body.
fn parse_form(body: &str) -> HashMap<String, String> {
    form_pairs(body).collect()
}

fn form_pairs(body: &str) -> impl Iterator<Item = (String, String)> {
    let decode = |s: &str| {
        let bytes = s.replace('+', " ").into_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            match (bytes[i], hex) {
                (b'%', Some(byte)) => {
                    out.push(byte);
                    i += 3;
                }
                (byte, _) => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(move |(k, v)| (decode(k), decode(v)))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn json_response(status: &'static str, body: serde_json::Value) -> Response {
    Response::new(status, "application/json", body.to_string().into_bytes())
}

#[derive(Clone)]
struct Response {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Response {
    fn new(status: &'static str, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", content_type.to_owned())],
            body,
        }
    }

    fn not_found() -> Self {
        Self::new(
            "404 Not Found",
            "application/json",
            br#"{"errors":[{"code":"NOT_FOUND"}]}"#.to_vec(),
        )
    }
}

fn serve(mut stream: TcpStream, addr: SocketAddr, state: &Mutex<State>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    if reader.fill_buf()?.first() == Some(&0x16) {
        // Reply to a TLS handshake on this plain HTTP listener as Go's net/http does.
        return stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
    }
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
    );
    let mut authorization = None;
    let mut accept = Vec::new();
    let mut content_length = 0u64;
    let mut content_range = String::new();
    let mut content_type = "application/octet-stream".to_owned();
    let mut expect_continue = false;
    let mut accepts_gzip = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim().to_owned();
            match name.trim().to_ascii_lowercase().as_str() {
                "authorization" => authorization = Some(value),
                "accept" => accept.push(value),
                "content-length" => content_length = value.parse().unwrap_or(0),
                "content-range" => content_range = value,
                "content-type" => content_type = value,
                "expect" => expect_continue = value.eq_ignore_ascii_case("100-continue"),
                "accept-encoding" => accepts_gzip |= value.contains("gzip"),
                _ => {}
            }
        }
    }
    if expect_continue {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }
    let mut body = Vec::new();
    reader
        .by_ref()
        .take(content_length.min(MAX_BODY_BYTES))
        .read_to_end(&mut body)?;
    let request = RecordedRequest {
        method: method.clone(),
        target,
        authorization,
        accept,
        body: String::from_utf8_lossy(&body).into_owned(),
    };

    let (mut response, delay, compress) = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        let response = route(RouteArgs {
            state: &mut state,
            addr,
            request: &request,
            body,
            content_range: &content_range,
            content_type: &content_type,
        });
        state.requests.push(request);
        (response, state.response_delay, state.compress_responses)
    };
    std::thread::sleep(delay);
    write!(
        stream,
        "HTTP/1.1 {}\r\nConnection: close\r\n",
        response.status
    )?;
    let has_content_length = response
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Content-Length"));
    if compress && accepts_gzip && method != "HEAD" && !has_content_length {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&response.body)?;
        response.body = encoder.finish()?;
        write!(stream, "Content-Encoding: gzip\r\n")?;
    } else if !has_content_length {
        write!(stream, "Content-Length: {}\r\n", response.body.len())?;
    }
    for (name, value) in &response.headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    if method != "HEAD" {
        stream.write_all(&response.body)?;
    }
    stream.flush()
}

/// An OCI Distribution v2 endpoint under `/v2/`, split into repository and reference.
enum Endpoint<'a> {
    Ping,
    Manifest {
        repository: &'a str,
        reference: &'a str,
    },
    Blob {
        repository: &'a str,
        digest: &'a str,
    },
    Upload {
        repository: &'a str,
        id: &'a str,
    },
    Tags {
        repository: &'a str,
    },
}

impl<'a> Endpoint<'a> {
    /// Parses the path after `/v2/`. References never contain `/`, so the endpoint kind is read
    /// from the end; repository names may themselves contain `manifests` or `blobs` elements.
    fn parse(rest: &'a str) -> Option<Self> {
        if rest.is_empty() {
            return Some(Self::Ping);
        }
        if let Some(repository) = rest.strip_suffix("/tags/list") {
            return Some(Self::Tags { repository });
        }
        let (head, reference) = rest.rsplit_once('/')?;
        if let Some(repository) = head.strip_suffix("/manifests") {
            return Some(Self::Manifest {
                repository,
                reference,
            });
        }
        if let Some(repository) = head.strip_suffix("/blobs/uploads") {
            return Some(Self::Upload {
                repository,
                id: reference,
            });
        }
        let repository = head.strip_suffix("/blobs")?;
        Some(Self::Blob {
            repository,
            digest: reference,
        })
    }

    fn repository(&self) -> &'a str {
        match self {
            Self::Ping => "",
            Self::Manifest { repository, .. }
            | Self::Blob { repository, .. }
            | Self::Upload { repository, .. }
            | Self::Tags { repository } => repository,
        }
    }
}

struct RouteArgs<'a0, 'a1, 'a2, 'a3> {
    state: &'a0 mut State,
    addr: SocketAddr,
    request: &'a1 RecordedRequest,
    body: Vec<u8>,
    content_range: &'a2 str,
    content_type: &'a3 str,
}

fn route(
    RouteArgs {
        state,
        addr,
        request,
        body,
        content_range,
        content_type,
    }: RouteArgs<'_, '_, '_, '_>,
) -> Response {
    let target = request.target.as_str();
    let authorization = request.authorization.as_deref();
    let path = target.split_once('?').map_or(target, |(p, _)| p);
    match (request.method.as_str(), path) {
        (_, "/token") => return token_endpoint(state, request),
        ("POST", "/login/oauth/token") => return oauth_token_endpoint(state, &request.body),
        ("POST", "/login/device/code") => return device_code_endpoint(state, addr),
        _ => {}
    }
    if let Some(auth) = &state.direct_auth
        && authorization != Some(auth.expected())
    {
        return direct_auth_error(authorization, auth.challenge(), auth.invalid());
    }
    let Some(resource) = path.strip_prefix("/v2/") else {
        return Response::not_found();
    };
    if let Some(response) = state
        .oci_responses
        .get(path)
        .and_then(|methods| methods.get(&request.method))
    {
        return response.clone();
    }
    if !resource.is_empty()
        && let Some(error) = &state.oci_error
    {
        return error.clone();
    }
    let Some(endpoint) = Endpoint::parse(resource) else {
        return Response::not_found();
    };
    let write = matches!(request.method.as_str(), "POST" | "PATCH" | "PUT");
    if !state.bearer_authorizes(
        authorization,
        endpoint.repository(),
        if write { WriteMode::Yes } else { WriteMode::No },
    ) {
        return bearer_challenge(BearerChallengeArgs {
            addr,
            repository: endpoint.repository(),
            write,
            unscoped: state.unscoped_push_challenge,
        });
    }
    if let Some(access) = &state.repository_access
        && !endpoint.repository().is_empty()
        && !(access.allowed)(endpoint.repository())
    {
        return if access.deny_with_unauthorized {
            bearer_challenge(BearerChallengeArgs {
                addr,
                repository: endpoint.repository(),
                write,
                unscoped: state.unscoped_push_challenge,
            })
        } else {
            json_response(
                "403 Forbidden",
                serde_json::json!({ "errors": [{ "code": "DENIED" }] }),
            )
        };
    }
    match endpoint {
        Endpoint::Ping => Response::new("200 OK", "application/json", b"{}".to_vec()),
        Endpoint::Manifest {
            repository,
            reference,
        } => {
            if request.method == "PUT" {
                return put_manifest(PutManifestArgs {
                    state,
                    repository,
                    reference,
                    content_type,
                    body,
                });
            }
            match state
                .manifests
                .get(&(repository.to_owned(), reference.to_owned()))
            {
                Some(manifest) => {
                    let mut response =
                        Response::new("200 OK", &manifest.media_type, manifest.bytes.clone());
                    response
                        .headers
                        .push(("Docker-Content-Digest", sha256_digest(&manifest.bytes)));
                    response
                }
                // Like real registries, so clients can tell a missing tag from a missing route.
                None => json_response(
                    "404 Not Found",
                    serde_json::json!({ "errors": [{ "code": "MANIFEST_UNKNOWN" }] }),
                ),
            }
        }
        Endpoint::Blob { repository, digest } => {
            match state.blobs.get(&(repository.to_owned(), digest.to_owned())) {
                Some(blob) => {
                    let mut response =
                        Response::new("200 OK", "application/octet-stream", blob.clone());
                    response
                        .headers
                        .push(("Docker-Content-Digest", digest.to_owned()));
                    response
                }
                None => Response::not_found(),
            }
        }
        Endpoint::Upload { repository, id } => {
            let query = target.split_once('?').map_or("", |(_, query)| query);
            upload(UploadArgs {
                state,
                repository,
                id,
                method: &request.method,
                query,
                body,
                content_range,
            })
        }
        Endpoint::Tags { repository } => {
            if let Some((tags, link)) = state.tag_pages.get(target) {
                let mut response = json_response(
                    "200 OK",
                    serde_json::json!({ "name": repository, "tags": tags }),
                );
                if let Some(link) = link {
                    response.headers.push(("Link", link.clone()));
                }
                return response;
            }
            let mut tags: Vec<&str> = state
                .manifests
                .keys()
                .filter(|(repo, reference)| repo == repository && !reference.starts_with("sha256:"))
                .map(|(_, tag)| tag.as_str())
                .collect();
            if tags.is_empty() {
                return Response::not_found();
            }
            tags.sort_unstable();
            let body = serde_json::json!({ "name": repository, "tags": tags });
            Response::new("200 OK", "application/json", body.to_string().into_bytes())
        }
    }
}

struct PutManifestArgs<'a0, 'a1, 'a2, 'a3> {
    state: &'a0 mut State,
    repository: &'a1 str,
    reference: &'a2 str,
    content_type: &'a3 str,
    body: Vec<u8>,
}

fn put_manifest(
    PutManifestArgs {
        state,
        repository,
        reference,
        content_type,
        body,
    }: PutManifestArgs<'_, '_, '_, '_>,
) -> Response {
    let digest = sha256_digest(&body);
    if reference.starts_with("sha256:") && reference != digest {
        return json_response(
            "400 Bad Request",
            serde_json::json!({ "errors": [{ "code": "DIGEST_INVALID" }] }),
        );
    }
    if let Some(previous) = state
        .manifests
        .get(&(repository.to_owned(), reference.to_owned()))
    {
        let reason = if previous.bytes != body {
            "cannot overwrite tag"
        } else if previous.media_type != content_type {
            "mismatched media type"
        } else {
            return created_response(format!("/v2/{repository}/manifests/{digest}"), digest);
        };
        return json_response(
            "403 Forbidden",
            serde_json::json!({ "errors": [{
                "code": "DENIED",
                "message": format!("requested access to the resource is denied: {reason}"),
            }] }),
        );
    }
    state.store_manifest(StateStoreManifestArgs {
        repository,
        reference,
        digest: &digest,
        manifest: Manifest {
            media_type: content_type.to_owned(),
            bytes: body,
        },
    });
    created_response(format!("/v2/{repository}/manifests/{digest}"), digest)
}

struct UploadArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    state: &'a0 mut State,
    repository: &'a1 str,
    id: &'a2 str,
    method: &'a3 str,
    query: &'a4 str,
    body: Vec<u8>,
    content_range: &'a5 str,
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn upload(
    UploadArgs {
        state,
        repository,
        id,
        method,
        query,
        body,
        content_range,
    }: UploadArgs<'_, '_, '_, '_, '_, '_>,
) -> Response {
    match (method, id) {
        ("POST", "") => {
            state.next_upload += 1;
            let id = state.next_upload.to_string();
            state
                .uploads
                .insert((repository.to_owned(), id.clone()), Vec::new());
            let mut response = upload_response(repository, &id, 0);
            response
                .headers
                .push(("OCI-Chunk-Min-Length", "8192".to_owned()));
            response
        }
        ("PATCH" | "PUT", _) => {
            let key = (repository.to_owned(), id.to_owned());
            let Some(bytes) = state.uploads.get_mut(&key) else {
                return Response::not_found();
            };
            if !valid_upload_range(content_range, bytes.len(), body.len()) {
                return json_response(
                    "416 Requested Range Not Satisfiable",
                    serde_json::json!({ "errors": [{ "code": "RANGE_INVALID" }] }),
                );
            }
            bytes.extend_from_slice(&body);
            if method == "PATCH" {
                return upload_response(repository, id, bytes.len());
            }
            let digest = sha256_digest(bytes);
            let bytes = state
                .uploads
                .remove(&key)
                .expect("upload was just accessed");
            if parse_form(query).get("digest") != Some(&digest) {
                return json_response(
                    "400 Bad Request",
                    serde_json::json!({ "errors": [{ "code": "DIGEST_INVALID" }] }),
                );
            }
            state
                .blobs
                .insert((repository.to_owned(), digest.clone()), bytes);
            created_response(format!("/v2/{repository}/blobs/{digest}"), digest)
        }
        _ => Response::not_found(),
    }
}

fn upload_response(repository: &str, id: &str, size: usize) -> Response {
    let mut response = Response::new("202 Accepted", "application/octet-stream", Vec::new());
    response
        .headers
        .push(("Location", format!("/v2/{repository}/blobs/uploads/{id}")));
    response
        .headers
        .push(("Range", format!("0-{}", size.saturating_sub(1))));
    response
}

fn valid_upload_range(range: &str, offset: usize, size: usize) -> bool {
    if range.is_empty() {
        return offset == 0 || size == 0;
    }
    let end = (offset + size).saturating_sub(1);
    range == format!("{offset}-{end}")
}

fn created_response(location: String, digest: String) -> Response {
    let mut response = Response::new("201 Created", "application/octet-stream", Vec::new());
    response.headers.push(("Location", location));
    response.headers.push(("Docker-Content-Digest", digest));
    response
}

fn direct_auth_error(authorization: Option<&str>, challenge: &str, invalid: &str) -> Response {
    let missing = authorization.is_none_or(str::is_empty);
    let detail = if missing { "no credentials" } else { invalid };
    let mut response = json_response(
        "401 Unauthorized",
        serde_json::json!({ "errors": [{
            "code": "UNAUTHORIZED",
            "message": format!("authentication required: {detail}"),
        }] }),
    );
    if missing {
        response
            .headers
            .push(("WWW-Authenticate", challenge.to_owned()));
    }
    response
}

struct BearerChallengeArgs<'a0> {
    addr: SocketAddr,
    repository: &'a0 str,
    write: bool,
    unscoped: bool,
}

fn bearer_challenge(
    BearerChallengeArgs {
        addr,
        repository,
        write,
        unscoped,
    }: BearerChallengeArgs<'_>,
) -> Response {
    let mut response = Response::new("401 Unauthorized", "application/json", Vec::new());
    let mut challenge = format!("Bearer realm=\"http://{addr}/token\",service=\"mock\"");
    if !unscoped {
        let actions = if write { "pull,push" } else { "pull" };
        let _ = write!(challenge, ",scope=\"repository:{repository}:{actions}\"");
    }
    response.headers.push(("WWW-Authenticate", challenge));
    response
}

/// The OCI token server: `GET` issues tokens (to Basic credentials if required), `POST` handles
/// refresh grants.
fn token_endpoint(state: &mut State, request: &RecordedRequest) -> Response {
    if let Some(error) = &state.token_error {
        return error.clone();
    }
    let unauthorized = || json_response("401 Unauthorized", serde_json::json!({}));
    if request.method == "POST" {
        let Some(TokenCredential::RefreshToken(expected)) = &state.token_credential else {
            return Response::not_found();
        };
        let form = parse_form(&request.body);
        if form.get("grant_type").map(String::as_str) != Some("refresh_token")
            || form.get("refresh_token") != Some(expected)
        {
            return unauthorized();
        }
    } else {
        match &state.token_credential {
            Some(TokenCredential::Basic { username, password })
                if request.authorization.as_deref()
                    != Some(crate::auth::basic_auth(username, password).as_str()) =>
            {
                return unauthorized();
            }
            Some(TokenCredential::RefreshToken(_)) => return unauthorized(),
            _ => {}
        }
    }
    let mut token = state
        .issued_token
        .clone()
        .or_else(|| state.bearer_token.clone())
        .unwrap_or_default();
    let scopes = if request.method == "POST" {
        &request.body
    } else {
        request
            .target
            .split_once('?')
            .map_or("", |(_, query)| query)
    };
    let scopes = form_pairs(scopes)
        .filter_map(|(key, value)| (key == "scope").then_some(value))
        .collect::<Vec<_>>()
        .join(" ");
    if state.bearer_token.as_deref() == Some(&token)
        && scopes.split_whitespace().any(|scope| {
            scope
                .strip_prefix("repository:")
                .and_then(|s| s.split_once(':'))
                .is_some_and(|(_, actions)| actions.split(',').any(|action| action == "push"))
        })
    {
        token = format!("{token}-push-{}", state.push_tokens.len() + 1);
        state
            .push_tokens
            .insert(token.clone(), Scope::parse(&scopes));
    }
    json_response(
        "200 OK",
        serde_json::json!({ "token": token, "expires_in": 300 }),
    )
}

/// The CUE registry's OAuth token endpoint: refresh grants and device code polls.
fn oauth_token_endpoint(state: &mut State, body: &str) -> Response {
    let form = parse_form(body);
    let error = |code: &str| json_response("400 Bad Request", serde_json::json!({ "error": code }));
    match form.get("grant_type").map(String::as_str) {
        Some("refresh_token") => match &state.oauth_refresh {
            Some(refresh) if form.get("refresh_token") == Some(&refresh.refresh_token) => {
                json_response(
                    "200 OK",
                    serde_json::json!({
                        "access_token": refresh.access_token,
                        "token_type": "Bearer",
                        "expires_in": refresh.expires_in,
                    }),
                )
            }
            _ => error("invalid_grant"),
        },
        Some("urn:ietf:params:oauth:grant-type:device_code") => {
            let Some(login) = state.device_login.clone() else {
                return error("invalid_grant");
            };
            if form.get("device_code") != Some(&login.device_code) {
                return error("invalid_grant");
            }
            state.device_polls += 1;
            if state.device_polls <= login.pending_polls {
                return error("authorization_pending");
            }
            json_response(
                "200 OK",
                serde_json::json!({
                    "access_token": login.access_token,
                    "token_type": "Bearer",
                    "refresh_token": login.refresh_token,
                    "expires_in": login.expires_in,
                }),
            )
        }
        _ => error("unsupported_grant_type"),
    }
}

fn device_code_endpoint(state: &State, addr: SocketAddr) -> Response {
    let Some(login) = &state.device_login else {
        return Response::not_found();
    };
    json_response(
        "200 OK",
        serde_json::json!({
            "device_code": login.device_code,
            "user_code": login.user_code,
            "verification_uri": format!("http://{addr}/login/device"),
            "verification_uri_complete": format!("http://{addr}/login/device?code={}", login.user_code),
            "expires_in": 600,
            "interval": 1,
        }),
    )
}
