//! Device authorization responses, served raw so that their exact JSON is under test.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::auth::oauth::Insecure;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

use rscue_loader::auth::RegistryOAuth;

/// Serves one `/login/device/code` request with `body` and returns the verification URI read.
fn verification_uri(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        reader.read_exact(&mut vec![0; length]).unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        reader.get_mut().write_all(response.as_bytes()).unwrap();
    });
    let authorization = RegistryOAuth::new(&host, Insecure::Yes)
        .device_authorization()
        .unwrap();
    server.join().unwrap();
    authorization.verification_uri
}

/// Go's `oauth2` reads the common misspelling `verification_url` when `verification_uri` is
/// missing, and accepts a response carrying both.
#[test]
fn verification_url_is_a_fallback_for_verification_uri() {
    assert_eq!(
        verification_uri(r#"{"device_code":"d","verification_uri":"https://uri"}"#),
        "https://uri"
    );
    assert_eq!(
        verification_uri(r#"{"device_code":"d","verification_url":"https://url"}"#),
        "https://url"
    );
    assert_eq!(
        verification_uri(
            r#"{"device_code":"d","verification_uri":"https://uri","verification_url":"https://url"}"#
        ),
        "https://uri"
    );
}
