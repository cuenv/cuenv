//! Tests.
use rscue_loader::testing::MockRegistry;

const REPO: &str = "/v2/foo";
const DIGEST: &str = "sha256:b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

#[test]
fn blob_uploaded_in_one_put_can_be_read() {
    let registry = MockRegistry::start();
    let url = format!("http://{}", registry.host());
    let client = agent();
    let start = client
        .post(format!("{url}{REPO}/blobs/uploads/"))
        .send_empty()
        .unwrap();
    assert_eq!(start.status(), 202);
    assert_eq!(start.headers()["range"], "0-0");
    let location = start.headers()["location"].to_str().unwrap();
    let upload = client
        .put(format!(
            "{url}{location}?digest={}",
            DIGEST.replace(':', "%3A")
        ))
        .header("Content-Type", "application/octet-stream")
        .header("Content-Range", "0-10")
        .send(b"hello world")
        .unwrap();
    assert_eq!(upload.status(), 201);
    assert_eq!(upload.headers()["docker-content-digest"], DIGEST);

    let blob_url = format!("{url}{REPO}/blobs/{DIGEST}");
    let head = client.head(&blob_url).call().unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], "11");
    assert_eq!(head.headers()["docker-content-digest"], DIGEST);
    let mut get = client.get(blob_url).call().unwrap();
    assert_eq!(get.body_mut().read_to_vec().unwrap(), b"hello world");
}

#[test]
fn chunked_upload_appends_the_final_put_to_the_patched_bytes() {
    let registry = MockRegistry::start();
    let url = format!("http://{}", registry.host());
    let client = agent();
    let start = client
        .post(format!("{url}{REPO}/blobs/uploads/"))
        .send_empty()
        .unwrap();
    let location = start.headers()["location"].to_str().unwrap();
    let patch = client
        .patch(format!("{url}{location}"))
        .header("Content-Range", "0-5")
        .send(b"hello ")
        .unwrap();
    assert_eq!(patch.status(), 202);
    assert_eq!(patch.headers()["range"], "0-5");

    let location = patch.headers()["location"].to_str().unwrap();
    let upload = client
        .put(format!(
            "{url}{location}?digest={}",
            DIGEST.replace(':', "%3A")
        ))
        .header("Content-Range", "6-10")
        .send(b"world")
        .unwrap();
    assert_eq!(upload.status(), 201);
    assert_eq!(upload.headers()["docker-content-digest"], DIGEST);
}

#[test]
fn manifest_tags_allow_identical_republish_and_reject_changes() {
    let registry = MockRegistry::start();
    let url = format!("http://{}{REPO}/manifests/latest", registry.host());
    let client = agent();
    let put = |body| client.put(&url).send(body).unwrap();
    let first = put("foo");
    assert_eq!(first.status(), 201);
    assert_eq!(
        first.headers()["docker-content-digest"],
        "sha256:2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae"
    );
    assert_eq!(put("foo").status(), 201);

    let mut denied = put("bar");
    assert_eq!(denied.status(), 403);
    let error = denied.body_mut().read_to_string().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&error).unwrap(),
        serde_json::json!({
            "errors": [{
                "code": "DENIED",
                "message": "requested access to the resource is denied: cannot overwrite tag"
            }]
        })
    );
    let mut resolved = client.get(url).call().unwrap();
    assert_eq!(resolved.body_mut().read_to_string().unwrap(), "foo");
}

#[test]
fn a_pull_token_cannot_start_an_upload() {
    let registry = MockRegistry::start();
    registry.require_bearer_token("token");
    let url = format!("http://{}", registry.host());
    let client = agent();
    let token = |actions| {
        let mut response = client
            .get(format!("{url}/token"))
            .query("scope", format!("repository:foo:{actions}"))
            .call()
            .unwrap();
        let body = response.body_mut().read_to_string().unwrap();
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let start = |token| {
        client
            .post(format!("{url}{REPO}/blobs/uploads/"))
            .header("Authorization", format!("Bearer {token}"))
            .send_empty()
            .unwrap()
    };
    let pull = token("pull");
    let denied = start(&pull);
    assert_eq!(denied.status(), 401);
    assert!(
        denied.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .ends_with(r#"scope="repository:foo:pull,push""#)
    );

    let push = token("pull,push");
    assert_eq!(start(&push).status(), 202);
    assert_eq!(start(&pull).status(), 401);
}
