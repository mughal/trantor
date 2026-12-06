//! The client against a tiny fake OpenAI-compatible server on localhost.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use trantor_llm::{Client, Endpoint, LlmErrorKind, Message};

/// Serve one request with `status` and `body`; return the request seen.
fn serve_once(status: u16, body: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut r = BufReader::new(s.try_clone().expect("clone"));
        let mut head = String::new();
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            r.read_line(&mut line).expect("line");
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().expect("len");
            }
            head.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut buf = vec![0; len];
        r.read_exact(&mut buf).expect("body");
        head.push_str(&String::from_utf8_lossy(&buf));
        let _ = tx.send(head);
        let resp = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(resp.as_bytes()).expect("write");
    });
    (url, rx)
}

#[test]
fn test_call_sends_model_and_bearer_key() {
    let (url, rx) = serve_once(
        200,
        r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}]}"#,
    );
    let ep = Endpoint {
        base_url: format!("{url}/"),
        model: "tiny".into(),
    };
    let c = Client::new(&ep, Some("sk-test")).expect("client");
    assert_eq!(c.test().expect("test"), "OK");
    let req = rx.recv().expect("request");
    assert!(req.starts_with("POST /v1/chat/completions"), "{req}");
    assert!(req.contains("Bearer sk-test"));
    assert!(req.contains(r#""model":"tiny""#));
}

#[test]
fn no_key_sends_no_authorization_header() {
    let (url, rx) = serve_once(200, r#"{"choices":[{"message":{"content":"fine"}}]}"#);
    let ep = Endpoint {
        base_url: url,
        model: "m".into(),
    };
    let c = Client::new(&ep, None).expect("client");
    assert_eq!(c.chat(&[Message::user("hi")], 10).expect("chat"), "fine");
    assert!(
        !rx.recv()
            .expect("req")
            .to_ascii_lowercase()
            .contains("authorization")
    );
}

#[test]
fn refused_key_is_reported_plainly() {
    let (url, _rx) = serve_once(401, r#"{"error":{"message":"Incorrect API key"}}"#);
    let c = Client::new(
        &Endpoint {
            base_url: url,
            model: "m".into(),
        },
        Some("bad"),
    )
    .expect("client");
    let e = c.test().expect_err("refused");
    assert_eq!(e.kind, LlmErrorKind::Auth);
    assert!(e.message.contains("Incorrect API key"));
}

#[test]
fn nothing_listening_is_unreachable() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let c = Client::new(
        &Endpoint {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            model: "m".into(),
        },
        None,
    )
    .expect("client");
    assert_eq!(c.test().expect_err("down").kind, LlmErrorKind::Unreachable);
}
