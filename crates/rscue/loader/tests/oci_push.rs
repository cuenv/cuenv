//! Tests.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rscue_loader::auth::Environment;
use rscue_loader::{
    CueRegistryConfig, LoaderError, OciDescriptor, OciPushClient, OciRegistryClient,
    UreqOciRegistryClient,
};

const EMPTY_JSON_DIGEST: &str =
    "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a";

#[derive(Debug, PartialEq, Eq)]
struct Request {
    start: String,
    content_type: String,
    range: String,
    expect: String,
    authorization: String,
    body: Vec<u8>,
}

fn registry(responses: &[&str]) -> (UreqOciRegistryClient, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config =
        CueRegistryConfig::parse(&format!("{}+insecure", listener.local_addr().unwrap())).unwrap();
    let client = UreqOciRegistryClient::with_environment(
        config,
        Environment::from_vars::<String, String>([]),
    );
    (client, serve(listener, responses))
}

fn serve(listener: TcpListener, responses: &[&str]) -> JoinHandle<Vec<Request>> {
    let responses: Vec<String> = responses
        .iter()
        .map(|response| (*response).to_owned())
        .collect();
    thread::spawn(move || {
        responses
            .iter()
            .map(|response| {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let request = read_request(&mut stream);
                write!(stream, "HTTP/1.1 {response}\r\nConnection: close\r\n\r\n").unwrap();
                request
            })
            .collect()
    })
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut input = BufReader::new(stream);
    let mut start = String::new();
    input.read_line(&mut start).unwrap();
    let (mut content_type, mut range, mut expect) = (String::new(), String::new(), String::new());
    let mut authorization = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "content-type" => value.trim().clone_into(&mut content_type),
            "content-range" | "range" => value.trim().clone_into(&mut range),
            "expect" => value.trim().clone_into(&mut expect),
            "authorization" => value.trim().clone_into(&mut authorization),
            "content-length" => length = value.trim().parse().unwrap(),
            _ => {}
        }
    }
    if expect == "100-continue" {
        input
            .get_mut()
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .unwrap();
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    Request {
        start: start
            .trim_end_matches("\r\n")
            .trim_end_matches(" HTTP/1.1")
            .to_owned(),
        content_type,
        range,
        expect,
        authorization,
        body,
    }
}

#[test]
fn blob_lookup_uses_a_ranged_get_when_head_omits_the_size() {
    // Go ResolveBlob falls back to a one-byte GET when the HEAD has no Content-Length.
    let (client, server) = registry(&[
        "200 OK",
        "206 Partial Content\r\nContent-Range: bytes 0-0/2",
    ]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();
    let digest = "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a";

    assert!(client.blob_exists(&loc, digest).unwrap());

    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].start,
        format!("HEAD /v2/example.test/pkg/blobs/{digest}")
    );
    assert_eq!(
        requests[1].start,
        format!("GET /v2/example.test/pkg/blobs/{digest}")
    );
    assert_eq!(requests[1].range, "bytes=0-0");
}

#[test]
fn push_blob_keeps_large_uploads_monolithic_and_preserves_location_query() {
    // Request sequence and headers captured from Go ociclient's PushBlob.
    let (client, server) = registry(&[
        "202 Accepted\r\nLocation: ../uploads/id?token=abc%2Fdef?",
        "201 Created",
    ]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();
    let bytes = vec![b'x'; 65_537];
    let desc = OciDescriptor {
        digest: "sha256:1abe08ebecf1c18cab71f6fe28aaddf20268f85bad78bb9a72f88ca47c874662".into(),
        media_type: "application/zip".into(),
        size: 65_537,
        artifact_type: None,
    };

    client.push_blob(&loc, &desc, &bytes).unwrap();

    let mut requests = server.join().unwrap();
    assert!(std::mem::take(&mut requests[1].body) == bytes);
    assert_eq!(
        requests,
        [
            Request {
                start: "POST /v2/example.test/pkg/blobs/uploads/".into(),
                content_type: String::new(),
                range: String::new(),
                expect: String::new(),
                authorization: String::new(),
                body: Vec::new(),
            },
            Request {
                start: "PUT /v2/example.test/pkg/blobs/uploads/id?token=abc%2Fdef?&digest=sha256%3A1abe08ebecf1c18cab71f6fe28aaddf20268f85bad78bb9a72f88ca47c874662".into(),
                content_type: "application/octet-stream".into(),
                range: "0-65536".into(),
                expect: "100-continue".into(),
                authorization: String::new(),
                body: Vec::new(),
            },
        ],
    );
}

#[test]
fn push_manifest_uses_the_destination_tag_and_oci_media_type() {
    let media_type = "application/vnd.oci.image.manifest.v1+json";
    let (client, server) = registry(&["201 Created"]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();

    client.push_manifest(&loc, b"{}").unwrap();

    assert_eq!(
        server.join().unwrap(),
        [Request {
            start: "PUT /v2/example.test/pkg/manifests/v0.0.1".into(),
            content_type: media_type.into(),
            range: String::new(),
            expect: "100-continue".into(),
            authorization: String::new(),
            body: b"{}".to_vec(),
        }]
    );
}

#[test]
fn upload_rejects_a_malformed_location() {
    let (client, server) = registry(&["202 Accepted\r\nLocation: /uploads/bad%2"]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();
    let desc = OciDescriptor {
        digest: "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a".into(),
        media_type: "application/octet-stream".into(),
        size: 2,
        artifact_type: None,
    };

    let error = client.push_blob(&loc, &desc, b"{}").unwrap_err();

    assert!(
        matches!(
            &error,
            LoaderError::RegistryError { message, .. }
                if message == "invalid Location URL found in response"
        ),
        "{error:?}"
    );
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn push_follows_redirects_for_an_empty_post_and_a_replayable_put() {
    // Go follows both hops and resolves the upload Location from the redirected POST.
    let (client, server) = registry(&[
        "307 Temporary Redirect\r\nLocation: /redirected/start",
        "202 Accepted\r\nLocation: finish?state=abc",
        "308 Permanent Redirect\r\nLocation: ?state=def",
        "201 Created",
        "307 Temporary Redirect\r\nLocation: /redirected/tag",
        "201 Created",
    ]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();
    let desc = OciDescriptor {
        digest: EMPTY_JSON_DIGEST.into(),
        media_type: "application/vnd.cue.module.v1+json".into(),
        size: 2,
        artifact_type: None,
    };

    client.push_blob(&loc, &desc, b"{}").unwrap();
    client.push_manifest(&loc, b"{}").unwrap();

    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].start,
        "POST /v2/example.test/pkg/blobs/uploads/"
    );
    assert_eq!(requests[1].start, "POST /redirected/start");
    assert_eq!(
        requests[2].start,
        "PUT /redirected/finish?state=abc&digest=sha256%3A44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
    assert_eq!(requests[3].start, "PUT /redirected/finish?state=def");
    assert_eq!(
        requests[4].start,
        "PUT /v2/example.test/pkg/manifests/v0.0.1"
    );
    assert_eq!(requests[5].start, "PUT /redirected/tag");
    for request in &requests[2..] {
        assert_eq!(request.body, b"{}");
        assert_eq!(request.expect, "100-continue");
    }
    assert_eq!(requests[3].range, "0-1");
    assert_eq!(requests[3].content_type, "application/octet-stream");
    assert_eq!(
        requests[5].content_type,
        "application/vnd.oci.image.manifest.v1+json"
    );
}

#[test]
fn blob_lookup_rejects_unexpected_content_encoding() {
    let (client, server) = registry(&["200 OK\r\nContent-Length: 2\r\nContent-Encoding: br"]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();

    let error = client.blob_exists(&loc, EMPTY_JSON_DIGEST).unwrap_err();

    assert!(matches!(
        error,
        LoaderError::RegistryError { message, .. }
            if message == "unexpected Content-Encoding \"br\""
    ));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn blob_lookup_rejects_gzip_on_partial_content() {
    let (client, server) = registry(&[
        "200 OK\r\nContent-Length: 22\r\nContent-Encoding: gzip",
        "206 Partial Content\r\nContent-Range: bytes 0-0/22\r\nContent-Encoding: gzip",
    ]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();

    // `ureq`'s `gzip` feature is on whenever another workspace member (extism)
    // turns it on: ureq then decodes the body and hides `Content-Encoding`
    // before the client sees it, so the HEAD answer is taken at face value.
    // Without it the header is visible and the ranged GET is refused.
    match client.blob_exists(&loc, EMPTY_JSON_DIGEST) {
        Err(error) => {
            assert!(matches!(
                error,
                LoaderError::RegistryError { message, .. }
                    if message == "unexpected Content-Encoding \"gzip\""
            ));
            assert_eq!(server.join().unwrap()[1].range, "bytes=0-0");
        }
        Ok(exists) => assert!(exists),
    }
}

#[test]
fn push_redirects_that_change_method_drop_the_body_for_later_hops() {
    for status in ["301 Moved Permanently", "302 Found", "303 See Other"] {
        let (client, server) = registry(&[
            &format!("{status}\r\nLocation: /redirected"),
            "308 Permanent Redirect\r\nLocation: /final",
            "201 Created",
        ]);
        let loc = client
            .resolve_publish_location("example.test/pkg", "v0.0.1")
            .unwrap();

        client.push_manifest(&loc, b"{}").unwrap();

        let requests = server.join().unwrap();
        assert_eq!(requests[0].body, b"{}");
        assert_eq!(requests[1].start, "GET /redirected");
        assert_eq!(requests[2].start, "GET /final");
        for request in &requests[1..] {
            assert_eq!(request.body, [] as [u8; 0]);
            assert_eq!(request.content_type, "");
        }
    }
}

#[test]
fn push_stops_at_the_tenth_redirect_and_reports_its_location() {
    let (client, server) = registry(&["307 Temporary Redirect\r\nLocation: /loop"; 10]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();

    let error = client.push_manifest(&loc, b"{}").unwrap_err();

    assert!(matches!(
        error,
        LoaderError::RegistryError { message, .. }
            if message == "cannot do HTTP request: Put \"/loop\": stopped after 10 redirects"
    ));
    assert_eq!(server.join().unwrap().len(), 10);
}

#[test]
fn download_follows_storage_redirects_with_credentials_for_each_authority() {
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let storage = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let storage_addr = storage.local_addr().unwrap();
    let auth_config = format!(r#"{{"auths":{{"{origin_addr}":{{"registrytoken":"origin"}}}}}}"#);
    let client = UreqOciRegistryClient::with_environment(
        CueRegistryConfig::parse(&format!("{origin_addr}+insecure")).unwrap(),
        Environment::from_vars([("DOCKER_AUTH_CONFIG", auth_config)]),
    );
    let origin = serve(
        origin,
        &[
            "302 Found\r\nLocation: /local",
            &format!("307 Temporary Redirect\r\nLocation: http://{storage_addr}/blob"),
        ],
    );
    let storage = serve(storage, &["200 OK\r\nContent-Length: 0"]);
    let digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    assert_eq!(
        client
            .download_blob("example.test/pkg", "v0.0.1", digest)
            .unwrap(),
        [] as [u8; 0]
    );

    let origin = origin.join().unwrap();
    assert_eq!(origin[1].start, "GET /local");
    assert_eq!(origin[0].authorization, "Bearer origin");
    assert_eq!(origin[1].authorization, "Bearer origin");
    let storage = storage.join().unwrap();
    assert_eq!(storage[0].start, "GET /blob");
    assert_eq!(storage[0].authorization, "");
}
