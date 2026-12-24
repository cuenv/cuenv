//! The GitHub release upload, run against a stateful stand-in for the GitHub
//! API: a normal publish, a publish that fails part-way, and the retry.
//!
//! The stand-in keeps GitHub's rules that matter here: a release is found by
//! tag, an asset name can be uploaded to a release only once (422
//! `already_exists`), and an upload that dies leaves nothing behind.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use cuenv_github::release::{GitHubReleaseBackend, GitHubReleaseConfig};
use cuenv_release::artifact::{PackagedArtifact, Target};
use cuenv_release::backends::{BackendContext, ReleaseBackend};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Stored {
    /// Every release, drafts included, in creation order.
    releases: Vec<Release>,
    next_id: u64,
    /// Asset names whose upload is answered with this status (`0` = drop the
    /// connection) for as long as the fault stands.
    faults: BTreeMap<String, u16>,
    /// Every request seen, as `METHOD path`.
    log: Vec<String>,
}

struct Release {
    tag: String,
    id: u64,
    draft: bool,
    assets: BTreeMap<String, Vec<u8>>,
    /// Assets whose upload never finished: GitHub keeps them in the `starter`
    /// state, and their name stays taken until they are deleted.
    starters: BTreeSet<String>,
}

type State = Arc<Mutex<Stored>>;

struct Request {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 8192];
    let body_start = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..read]);
        if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..body_start]).to_string();
    let mut first = head.lines().next()?.split_whitespace();
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0);
    while raw.len() < body_start + length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    let (path, query) = target
        .split_once('?')
        .map_or((target.clone(), String::new()), |(p, q)| {
            (p.to_string(), q.to_string())
        });
    Some(Request {
        method,
        path,
        query,
        body: raw[body_start..body_start + length].to_vec(),
    })
}

struct AssetRow<'a> {
    id: u64,
    name: &'a str,
    bytes: &'a [u8],
    /// Whether the upload never finished.
    starter: bool,
}

fn asset_json(base: &str, row: &AssetRow<'_>) -> Value {
    let AssetRow {
        id,
        name,
        bytes,
        starter,
    } = *row;
    json!({
        "url": format!("{base}/repos/o/r/releases/assets/{id}"),
        "browser_download_url": format!("https://github.example/o/r/releases/download/t/{name}"),
        "id": id,
        "node_id": format!("RA_{id}"),
        "name": name,
        "label": null,
        "state": if starter { "starter" } else { "uploaded" },
        "content_type": "application/octet-stream",
        "size": bytes.len(),
        "digest": format!("sha256:{}", hex::encode(Sha256::digest(bytes))),
        "download_count": 0,
        "created_at": "2026-12-24T00:00:00Z",
        "updated_at": "2026-12-24T00:00:00Z",
    })
}

fn release_json(base: &str, release: &Release) -> Value {
    let tag = &release.tag;
    let assets: Vec<Value> = release
        .assets
        .iter()
        .enumerate()
        .map(|(index, (name, bytes))| {
            let id = release.id * 1000 + index as u64;
            asset_json(
                base,
                &AssetRow {
                    id,
                    name,
                    bytes,
                    starter: release.starters.contains(name),
                },
            )
        })
        .collect();
    json!({
        "url": format!("{base}/repos/o/r/releases/{}", release.id),
        "html_url": format!("https://github.example/o/r/releases/tag/{tag}"),
        "assets_url": format!("{base}/repos/o/r/releases/{}/assets", release.id),
        "upload_url": format!("{base}/uploads/repos/o/r/releases/{}/assets{{?name,label}}", release.id),
        "id": release.id,
        "node_id": format!("R_{}", release.id),
        "tag_name": tag,
        "target_commitish": "main",
        "draft": release.draft,
        "prerelease": false,
        "assets": assets,
    })
}

fn respond(status: &str, body: &Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn not_found() -> String {
    respond("404 Not Found", &json!({"message": "Not Found"}))
}

/// `None` drops the connection without an answer.
fn handle(state: &State, base: &str, request: &Request) -> Option<String> {
    let mut stored = state.lock().unwrap();
    stored
        .log
        .push(format!("{} {}", request.method, request.path));
    let segments: Vec<&str> = request.path.trim_matches('/').split('/').collect();
    match (request.method.as_str(), segments.as_slice()) {
        // A release found by tag is a published one: GitHub does not show a
        // draft there.
        ("GET", ["repos", "o", "r", "releases", "tags", tag]) => Some(
            stored
                .releases
                .iter()
                .find(|release| release.tag == *tag && !release.draft)
                .map_or_else(not_found, |release| {
                    respond("200 OK", &release_json(base, release))
                }),
        ),
        ("GET", ["repos", "o", "r", "releases"]) => {
            let all: Vec<Value> = stored
                .releases
                .iter()
                .rev()
                .map(|release| release_json(base, release))
                .collect();
            Some(respond("200 OK", &Value::Array(all)))
        }
        ("POST", ["repos", "o", "r", "releases"]) => {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let tag = body["tag_name"].as_str().unwrap().to_string();
            let draft = body["draft"].as_bool().unwrap_or(false);
            // A published tag can have one release; drafts are not tied to a tag.
            if !draft && stored.releases.iter().any(|r| r.tag == tag && !r.draft) {
                return Some(respond(
                    "422 Unprocessable Entity",
                    &json!({"message": "Validation Failed", "errors": [
                        {"resource": "Release", "code": "already_exists", "field": "tag_name"}
                    ]}),
                ));
            }
            stored.next_id += 1;
            let release = Release {
                tag,
                id: stored.next_id,
                draft,
                assets: BTreeMap::new(),
                starters: BTreeSet::new(),
            };
            let answer = respond("201 Created", &release_json(base, &release));
            stored.releases.push(release);
            Some(answer)
        }
        ("GET", ["repos", "o", "r", "releases", id]) => {
            let id: u64 = id.parse().unwrap();
            Some(
                stored
                    .releases
                    .iter()
                    .find(|release| release.id == id)
                    .map_or_else(not_found, |release| {
                        respond("200 OK", &release_json(base, release))
                    }),
            )
        }
        ("POST", ["uploads", "repos", "o", "r", "releases", id, "assets"]) => {
            let id: u64 = id.parse().unwrap();
            let name = request
                .query
                .split('&')
                .find_map(|pair| pair.strip_prefix("name="))
                .unwrap()
                .to_string();
            match stored.faults.get(&name).copied() {
                Some(0) => return None,
                Some(status) => {
                    return Some(respond(
                        &format!("{status} Injected"),
                        &json!({"message": "injected failure"}),
                    ));
                }
                None => {}
            }
            let Some(release) = stored.releases.iter_mut().find(|r| r.id == id) else {
                return Some(not_found());
            };
            if release.assets.contains_key(&name) {
                return Some(respond(
                    "422 Unprocessable Entity",
                    &json!({"message": "Validation Failed", "errors": [
                        {"resource": "ReleaseAsset", "code": "already_exists", "field": "name"}
                    ]}),
                ));
            }
            let answer = respond(
                "201 Created",
                &asset_json(
                    base,
                    &AssetRow {
                        id: id * 1000,
                        name: &name,
                        bytes: &request.body,
                        starter: false,
                    },
                ),
            );
            release.assets.insert(name, request.body.clone());
            Some(answer)
        }
        ("DELETE", ["repos", "o", "r", "releases", "assets", id]) => {
            // Asset ids are `release * 1000 + position`, as `release_json` names them.
            let id: u64 = id.parse().unwrap();
            let Some(release) = stored.releases.iter_mut().find(|r| r.id == id / 1000) else {
                return Some(not_found());
            };
            let name = release.assets.keys().nth((id % 1000) as usize).cloned();
            Some(name.map_or_else(not_found, |name| {
                release.assets.remove(&name);
                release.starters.remove(&name);
                "HTTP/1.1 204 No Content\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
                    .to_string()
            }))
        }
        _ => Some(not_found()),
    }
}

async fn serve() -> (String, State) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = State::default();
    let (served_base, served_state) = (base.clone(), Arc::clone(&state));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (base, state) = (served_base.clone(), Arc::clone(&served_state));
            tokio::spawn(async move {
                let Some(request) = read_request(&mut socket).await else {
                    return;
                };
                if let Some(answer) = handle(&state, &base, &request) {
                    let _ = socket.write_all(answer.as_bytes()).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, state)
}

fn artifact(dir: &Path, name: &str, contents: &str) -> PackagedArtifact {
    let archive_path = dir.join(name);
    std::fs::write(&archive_path, contents).unwrap();
    let checksum_path = dir.join(format!("{name}.sha256"));
    std::fs::write(&checksum_path, format!("{contents:.8}  {name}\n")).unwrap();
    PackagedArtifact {
        target: Target::LinuxX64,
        archive_path,
        checksum_path,
        archive_name: name.to_string(),
        sha256: "0".repeat(64),
    }
}

fn backend(base: &str) -> GitHubReleaseBackend {
    GitHubReleaseBackend::new(GitHubReleaseConfig::new("o", "r", "test-token").with_api_base(base))
}

/// The one release for `tag`; fails when there are none or several.
fn only_release<T>(state: &State, tag: &str, read: impl FnOnce(&mut Release) -> T) -> T {
    let mut stored = state.lock().unwrap();
    let mut matching = stored.releases.iter_mut().filter(|r| r.tag == tag);
    let release = matching.next().expect("no release for the tag");
    assert!(matching.next().is_none(), "several releases for {tag}");
    read(release)
}

fn assets(state: &State, tag: &str) -> Vec<String> {
    only_release(state, tag, |release| {
        release.assets.keys().cloned().collect()
    })
}

fn three_artifacts(dir: &Path) -> Vec<PackagedArtifact> {
    vec![
        artifact(dir, "cuenv-linux-x64", "linux x64 binary"),
        artifact(dir, "cuenv-linux-arm64", "linux arm64 binary"),
        artifact(dir, "cuenv-darwin-arm64", "darwin arm64 binary"),
    ]
}

const ALL_SIX: [&str; 6] = [
    "cuenv-darwin-arm64",
    "cuenv-darwin-arm64.sha256",
    "cuenv-linux-arm64",
    "cuenv-linux-arm64.sha256",
    "cuenv-linux-x64",
    "cuenv-linux-x64.sha256",
];

#[tokio::test]
async fn a_publish_creates_the_release_and_uploads_every_asset_with_its_digest() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());

    let result = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .unwrap();

    assert!(result.success, "{}", result.message);
    assert_eq!(assets(&state, "1.0.0"), ALL_SIX);
    assert_eq!(
        only_release(&state, "1.0.0", |r| r.assets["cuenv-linux-x64"].clone()),
        b"linux x64 binary"
    );
}

#[tokio::test]
async fn a_publish_that_fails_part_way_can_be_retried_to_completion() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    // The second artifact's upload is refused: the first is already up.
    state
        .lock()
        .unwrap()
        .faults
        .insert("cuenv-linux-arm64".into(), 403);

    let first = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await;
    assert!(first.is_err(), "the refused upload must fail the publish");
    assert_eq!(
        assets(&state, "1.0.0"),
        ["cuenv-linux-x64", "cuenv-linux-x64.sha256"],
        "the assets before the failure stay on the release"
    );

    // The fault clears and the same publish runs again.
    state.lock().unwrap().faults.clear();
    let retry = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .expect("retrying the same publish must finish it");

    assert!(retry.success, "{}", retry.message);
    assert_eq!(assets(&state, "1.0.0"), ALL_SIX);
}

#[tokio::test]
async fn a_connection_dropped_mid_upload_is_an_error_and_the_retry_finishes() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    state
        .lock()
        .unwrap()
        .faults
        .insert("cuenv-darwin-arm64.sha256".into(), 0);

    let first = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await;
    assert!(first.is_err());

    state.lock().unwrap().faults.clear();
    let retry = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .expect("retry");
    assert!(retry.success, "{}", retry.message);
    assert_eq!(assets(&state, "1.0.0"), ALL_SIX);
}

#[tokio::test]
async fn a_retry_never_replaces_an_asset_whose_bytes_differ() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .unwrap();

    // The same version rebuilt into different bytes must not overwrite the
    // release silently.
    std::fs::write(&artifacts[0].archive_path, "a different linux x64 binary").unwrap();
    let again = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await;

    let error = again.expect_err("changed bytes under the same name must be refused");
    assert!(error.to_string().contains("cuenv-linux-x64"), "{error}");
    assert_eq!(
        only_release(&state, "1.0.0", |r| r.assets["cuenv-linux-x64"].clone()),
        b"linux x64 binary"
    );
}

#[tokio::test]
async fn a_retry_removes_an_upload_that_never_finished_and_redoes_it() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .unwrap();
    // A dead upload of the second artifact: present by name, but cut short.
    {
        only_release(&state, "1.0.0", |release| {
            release
                .assets
                .insert("cuenv-linux-arm64".into(), b"linux".to_vec());
            release.starters.insert("cuenv-linux-arm64".into());
        });
    }

    let retry = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .expect("a dead upload must not block the retry");

    assert!(retry.success, "{}", retry.message);
    assert_eq!(assets(&state, "1.0.0"), ALL_SIX);
    assert_eq!(
        only_release(&state, "1.0.0", |r| r.assets["cuenv-linux-arm64"].clone()),
        b"linux arm64 binary"
    );
}

#[tokio::test]
async fn bytes_that_differ_at_the_same_size_are_still_different() {
    let (base, _state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .unwrap();

    std::fs::write(&artifacts[0].archive_path, "LINUX X64 BINARY").unwrap();
    let again = backend(&base)
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await;

    assert!(again.is_err(), "same size, other digest: must be refused");
}

#[tokio::test]
async fn a_retry_finds_the_draft_release_it_made_instead_of_making_another() {
    let (base, state) = serve().await;
    let dir = tempfile::TempDir::new().unwrap();
    let artifacts = three_artifacts(dir.path());
    let draft = || {
        GitHubReleaseBackend::new(
            GitHubReleaseConfig::new("o", "r", "test-token")
                .with_api_base(&base)
                .with_draft(),
        )
    };
    state
        .lock()
        .unwrap()
        .faults
        .insert("cuenv-linux-arm64".into(), 403);
    assert!(
        draft()
            .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
            .await
            .is_err()
    );

    state.lock().unwrap().faults.clear();
    let retry = draft()
        .publish(&BackendContext::new("cuenv", "1.0.0"), &artifacts)
        .await
        .expect("retry");

    assert!(retry.success, "{}", retry.message);
    // `only_release` fails on a second release for the tag.
    assert_eq!(assets(&state, "1.0.0"), ALL_SIX);
}
