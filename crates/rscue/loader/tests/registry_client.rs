//! `UreqOciRegistryClient` against the in-process [`MockRegistry`] under `inline:` / `file:` configs.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::auth::Environment;
use rscue_loader::testing::MockRegistry;
use rscue_loader::{CueRegistryConfig, OciRegistryClient, UreqOciRegistryClient};

const FOO_BAR_SHA256: &str = "dbf7edcf4f2656b247021ceb4752f7f960ef4853ca10167e4a42717f4c303348";
const OTHER_SHA256: &str = "30d8281b0775a762f3fcd2d70486ef429d4035bb0a24548526dbdb854f872779";

fn module_files(module: &str, body: &str) -> Vec<(String, String)> {
    vec![
        (
            "cue.mod/module.cue".to_owned(),
            format!("module: \"{module}@v0\"\nlanguage: version: \"v0.18.0\"\n"),
        ),
        ("x.cue".to_owned(), body.to_owned()),
    ]
}

/// A client that sees no credentials, whatever the developer's own Docker config or logins hold.
fn client(spec: &str) -> UreqOciRegistryClient {
    UreqOciRegistryClient::with_environment(
        CueRegistryConfig::parse(spec).unwrap(),
        Environment::from_vars([("CUE_CONFIG_DIR", "/nonexistent/rscue-test-config")]),
    )
}

const TAGS_FIRST_PAGE: &str = "/v2/example.com/foo/bar/tags/list?n=1000";
const TAGS_LAST_PAGE: &str = "/v2/example.com/foo/bar/tags/list?last=v0.2.0&n=1000";
const TAGS_LINK_PAGE: &str = "/v2/example.com/foo/bar/tags/list?n=50&last=v0.2.0";

fn full_tags_page() -> Vec<String> {
    (0..999)
        .map(|n| format!("ignored-{n:03}"))
        .chain(["v0.2.0".to_owned()])
        .collect()
}

#[test]
fn listing_ignores_noncanonical_module_tags_after_removing_the_prefix() {
    let registry = MockRegistry::start();
    registry.set_tag_page(
        TAGS_FIRST_PAGE,
        &[
            "rel-",
            "rel-v1",
            "rel-v1.0",
            "rel-v1.0.0",
            "rel-v1.1.0-rc.1",
        ],
        None,
    );
    let client = client(&format!(
        r#"inline:defaultRegistry: {{registry: "{}", prefixForTags: "rel-"}}"#,
        registry.host()
    ));
    assert_eq!(
        client.list_module_versions("example.com/foo/bar").unwrap(),
        ["v1.0.0", "v1.1.0-rc.1"]
    );
}

#[test]
fn listing_follows_link_after_a_full_page_and_stops_on_a_short_page() {
    let registry = MockRegistry::start();
    registry.set_tag_page(
        TAGS_FIRST_PAGE,
        &full_tags_page(),
        Some(r#"<../tags/./list?n=50&last=v0.2.0>; rel="next""#),
    );
    registry.set_tag_page(TAGS_LINK_PAGE, &["v0.10.0"], Some("<ignored>; rel=next"));

    assert_eq!(
        client(&registry.host())
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.2.0", "v0.10.0"]
    );
    assert_eq!(
        registry.requests(),
        [
            format!("GET {TAGS_FIRST_PAGE}"),
            format!("GET {TAGS_LINK_PAGE}"),
        ]
    );
}

#[test]
fn listing_without_link_uses_the_last_tag_after_a_full_page() {
    let registry = MockRegistry::start();
    registry.set_tag_page(TAGS_FIRST_PAGE, &full_tags_page(), None);
    registry.set_tag_page(TAGS_LAST_PAGE, &["v0.10.0"], None);

    assert_eq!(
        client(&registry.host())
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.2.0", "v0.10.0"]
    );
    assert_eq!(
        registry.requests(),
        [
            format!("GET {TAGS_FIRST_PAGE}"),
            format!("GET {TAGS_LAST_PAGE}"),
        ]
    );
}

#[test]
fn listing_stops_on_an_empty_final_page() {
    let registry = MockRegistry::start();
    registry.set_tag_page(TAGS_FIRST_PAGE, &full_tags_page(), None);
    registry.set_tag_page(TAGS_LAST_PAGE, &[] as &[&str], Some("<ignored>; rel=next"));

    assert_eq!(
        client(&registry.host())
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.2.0"]
    );
    assert_eq!(
        registry.requests(),
        [
            format!("GET {TAGS_FIRST_PAGE}"),
            format!("GET {TAGS_LAST_PAGE}"),
        ]
    );
}

#[test]
fn listing_stops_when_the_registry_returns_more_than_requested() {
    let registry = MockRegistry::start();
    let mut tags = full_tags_page();
    tags.push("v0.3.0".to_owned());
    registry.set_tag_page(TAGS_FIRST_PAGE, &tags, Some("invalid Link"));

    assert_eq!(
        client(&registry.host())
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.2.0", "v0.3.0"]
    );
    assert_eq!(registry.requests(), [format!("GET {TAGS_FIRST_PAGE}")]);
}

#[test]
fn listing_follows_cross_host_links_without_forwarding_credentials() {
    let registry = MockRegistry::start();
    let other = MockRegistry::start();
    registry.require_bearer_token("registry-token");
    registry.set_tag_page(
        TAGS_FIRST_PAGE,
        &full_tags_page(),
        Some(&format!(
            "<http://{}{TAGS_LINK_PAGE}>; rel=next",
            other.host()
        )),
    );
    other.set_tag_page(TAGS_LINK_PAGE, &["v0.10.0"], None);

    assert_eq!(
        client(&registry.host())
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.2.0", "v0.10.0"]
    );
    assert_eq!(
        registry
            .recorded_requests()
            .last()
            .unwrap()
            .authorization
            .as_deref(),
        Some("Bearer registry-token"),
    );
    let requests = other.recorded_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, TAGS_LINK_PAGE);
    assert_eq!(requests[0].authorization, None);
}

#[test]
fn inline_hash_as_tag_config_lists_and_fetches_only_matching_module() {
    let registry = MockRegistry::start();
    let foo = module_files("example.com/foo/bar", "package bar\nx: 1\n");
    registry.push_module("shared", &format!("m-{FOO_BAR_SHA256}-v0.2.0"), &foo);
    registry.push_module("shared", &format!("m-{FOO_BAR_SHA256}-v0.10.0"), &foo);
    registry.push_module("shared", &format!("m-{OTHER_SHA256}-v9.0.0"), &foo);
    registry.push_module("shared", "unrelated", &foo);

    let client = client(&format!(
        r#"inline:defaultRegistry: {{registry: "{}/shared", pathEncoding: "hashAsTag", prefixForTags: "m-"}}"#,
        registry.host()
    ));

    assert_eq!(
        client.list_module_versions("example.com/foo/bar").unwrap(),
        ["v0.2.0", "v0.10.0"]
    );
    let archive = client
        .fetch_module_archive("example.com/foo/bar", "v0.10.0")
        .unwrap();
    assert_eq!(archive.module_file_bytes, foo[0].1.as_bytes());
    assert!(registry.requests().contains(&format!(
        "GET /v2/shared/manifests/m-{FOO_BAR_SHA256}-v0.10.0"
    )));
}

#[test]
fn file_config_with_strip_prefix_fetches_through_bearer_auth() {
    let registry = MockRegistry::start();
    registry.require_bearer_token("s3cret");
    let files = module_files("example.com/team/lib", "package lib\n");
    registry.push_module("cue/lib", "v1.0.0", &files);

    let dir = std::env::temp_dir().join(format!("rscue-regclient-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("registry.cue");
    std::fs::write(
        &path,
        format!(
            "moduleRegistries: \"example.com/team\": {{\n\tregistry: \"{}/cue\"\n\tstripPrefix: true\n}}\ndefaultRegistry: registry: \"none\"\n",
            registry.host()
        ),
    )
    .unwrap();
    let client = client(&format!("file:{}", path.display()));
    std::fs::remove_dir_all(&dir).unwrap();

    let archive = client
        .fetch_module_archive("example.com/team/lib", "v1.0.0")
        .unwrap();
    assert_eq!(archive.module_file_bytes, files[0].1.as_bytes());
    assert!(
        client
            .fetch_module_archive("cue.dev/elsewhere", "v1.0.0")
            .is_err()
    );
    let requests = registry.requests();
    assert!(requests.iter().any(|r| r.starts_with("GET /token")));
    assert!(requests.contains(&"GET /v2/cue/lib/manifests/v1.0.0".to_owned()));
}

#[test]
fn hash_as_repo_and_path_tag_prefix_configs_fetch_through_client() {
    let registry = MockRegistry::start();
    let files = module_files("example.com/foo/bar", "package bar\n");
    registry.push_module(&format!("mods/{FOO_BAR_SHA256}"), "v1.2.0", &files);
    registry.push_module("plain/example.com/foo/bar", "rel-v0.3.0", &files);
    registry.push_module("plain/example.com/foo/bar", "v9.9.9", &files);

    let hashed = client(&format!(
        r#"inline:defaultRegistry: {{registry: "{}/mods", pathEncoding: "hashAsRepo"}}"#,
        registry.host()
    ));
    assert_eq!(
        hashed.list_module_versions("example.com/foo/bar").unwrap(),
        ["v1.2.0"]
    );
    hashed
        .fetch_module_archive("example.com/foo/bar", "v1.2.0")
        .unwrap();

    let prefixed = client(&format!(
        r#"inline:defaultRegistry: {{registry: "{}/plain", prefixForTags: "rel-"}}"#,
        registry.host()
    ));
    assert_eq!(
        prefixed
            .list_module_versions("example.com/foo/bar")
            .unwrap(),
        ["v0.3.0"]
    );
    prefixed
        .fetch_module_archive("example.com/foo/bar", "v0.3.0")
        .unwrap();
}

#[test]
fn bearer_challenge_scopes_full_repository_name() {
    let registry = MockRegistry::start();
    registry.require_bearer_token("t");
    let files = module_files("example.com/manifests/app", "package app\n");
    registry.push_module("example.com/manifests/app", "v0.1.0", &files);

    client(&registry.host())
        .fetch_module_archive("example.com/manifests/app", "v0.1.0")
        .unwrap();

    assert!(
        registry
            .requests()
            .iter()
            .any(|r| r.starts_with("GET /token")
                && r.contains("scope=repository%3Aexample.com%2Fmanifests%2Fapp%3Apull"))
    );
}
