use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rscue_loader::auth::Environment;
use rscue_loader::{CueRegistryConfig, OciDescriptor, OciRegistryClient, UreqOciRegistryClient};

#[derive(Debug, PartialEq, Eq)]
struct Request {
    start: String,
    content_type: String,
    range: String,
    expect: String,
    body: Vec<u8>,
}

fn registry(responses: &[&str]) -> (UreqOciRegistryClient, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config =
        CueRegistryConfig::parse(&format!("{}+insecure", listener.local_addr().unwrap())).unwrap();
    let responses: Vec<String> = responses
        .iter()
        .map(|response| (*response).to_owned())
        .collect();
    let server = thread::spawn(move || {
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
    });
    let client = UreqOciRegistryClient::with_environment(
        config,
        Environment::from_vars::<String, String>([]),
    );
    (client, server)
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut input = BufReader::new(stream);
    let mut start = String::new();
    input.read_line(&mut start).unwrap();
    let (mut content_type, mut range, mut expect) = (String::new(), String::new(), String::new());
    let mut length = 0;
    loop {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "content-type" => content_type = value.trim().to_owned(),
            "content-range" | "range" => range = value.trim().to_owned(),
            "expect" => expect = value.trim().to_owned(),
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
                body: Vec::new(),
            },
            Request {
                start: "PUT /v2/example.test/pkg/blobs/uploads/id?token=abc%2Fdef?&digest=sha256%3A1abe08ebecf1c18cab71f6fe28aaddf20268f85bad78bb9a72f88ca47c874662".into(),
                content_type: "application/octet-stream".into(),
                range: "0-65536".into(),
                expect: "100-continue".into(),
                body: Vec::new(),
            },
        ],
    );
}

#[test]
fn push_manifest_without_a_tag_uses_the_content_digest() {
    // Go's PushManifest derives the request reference and returned descriptor from the bytes.
    let media_type = "application/vnd.oci.image.manifest.v1+json";
    let digest = "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a";
    let (client, server) = registry(&["201 Created"]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "")
        .unwrap();

    let descriptor = client.push_manifest(&loc, b"{}", media_type).unwrap();

    assert_eq!(
        descriptor,
        OciDescriptor {
            digest: digest.into(),
            media_type: media_type.into(),
            size: 2,
            artifact_type: None,
        }
    );
    assert_eq!(
        server.join().unwrap(),
        [Request {
            start: format!("PUT /v2/example.test/pkg/manifests/{digest}"),
            content_type: media_type.into(),
            range: String::new(),
            expect: "100-continue".into(),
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
            rscue_loader::LoaderError::RegistryError { message, .. }
                if message == "invalid Location URL found in response"
        ),
        "{error:?}"
    );
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn chunked_upload_honors_server_minimum_and_uses_updated_location() {
    // Go's BlobWriter sends the pending write and the write that crosses the
    // buffer limit together, then commits the remaining data with PUT.
    let digest = "sha256:36bbe50ed96841d10443bcb670d6554f0a34b761be67ec9c4a8ad2c0c44ca42c";
    let (client, server) = registry(&[
        "202 Accepted\r\nLocation: /uploads/one?known=1\r\nOCI-Chunk-Min-Length: 3",
        "202 Accepted\r\nLocation: two?known=2",
        "201 Created\r\nLocation: /v2/example.test/pkg/blobs/sha256:36bbe50ed96841d10443bcb670d6554f0a34b761be67ec9c4a8ad2c0c44ca42c",
    ]);
    let loc = client
        .resolve_publish_location("example.test/pkg", "v0.0.1")
        .unwrap();

    let descriptor = client
        .push_blob_chunked(&loc, digest, 2, &[b"ab", b"cd", b"e"])
        .unwrap();

    assert_eq!(
        descriptor,
        OciDescriptor {
            digest: digest.into(),
            media_type: "application/octet-stream".into(),
            size: 5,
            artifact_type: None,
        }
    );
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].start,
        "POST /v2/example.test/pkg/blobs/uploads/"
    );
    assert_eq!(
        requests[1],
        Request {
            start: "PATCH /uploads/one?known=1".into(),
            content_type: String::new(),
            range: "0-3".into(),
            expect: "100-continue".into(),
            body: b"abcd".to_vec(),
        }
    );
    assert_eq!(requests[2], Request {
        start: "PUT /uploads/two?known=2&digest=sha256%3A36bbe50ed96841d10443bcb670d6554f0a34b761be67ec9c4a8ad2c0c44ca42c".into(),
        content_type: String::new(),
        range: "4-4".into(),
        expect: "100-continue".into(),
        body: b"e".to_vec(),
    });
}
