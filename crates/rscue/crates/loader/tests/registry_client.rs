//! `UreqOciRegistryClient` against the in-process [`MockRegistry`] under `inline:` / `file:` configs.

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

fn client(spec: &str) -> UreqOciRegistryClient {
    UreqOciRegistryClient::new(CueRegistryConfig::parse(spec).unwrap())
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
