//! AI settings, background summaries and Ask AI against a fake
//! OpenAI-compatible service on localhost. Synthetic files only.
#![cfg(feature = "llm")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trantor_app::{AiAnswerState, AiConfig, AiTest, AppCommands, LocalApp, LocalOptions};
use trantor_domain::{MatchKind, SearchRequest};
use trantor_llm::secret::{KeyStore, MemoryKeyStore};
use trantor_storage::Store;

#[derive(Default)]
struct Seen {
    requests: Mutex<Vec<String>>,
    count: AtomicUsize,
}

/// Fake chat service: answers by what the request asks.
fn fake_service() -> (String, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let seen = Arc::new(Seen::default());
    let s2 = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut r = BufReader::new(s.try_clone().expect("clone"));
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut buf = vec![0; len];
            let _ = r.read_exact(&mut buf);
            let body = String::from_utf8_lossy(&buf).into_owned();
            let reply = if body.contains("connectivity check") {
                "OK"
            } else if body.contains("<excerpts>") {
                "The reservoir pump lost pressure overnight [1]. It was also blue [7]."
            } else if body.contains("image/jpeg") {
                "A photo of a zebra standing next to a water tank."
            } else {
                "Incident report about the reservoir pump losing pressure."
            };
            s2.count.fetch_add(1, Ordering::SeqCst);
            s2.requests.lock().expect("lock").push(body);
            let json = serde_json::json!({"choices":[{"message":{"content": reply}}]}).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                json.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    (url, seen)
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn files() -> tempfile::TempDir {
    let d = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        d.path().join("incident.txt"),
        "The reservoir pump lost pressure overnight. Engineers replaced the valve.",
    )
    .expect("write");
    image::RgbImage::from_pixel(1600, 900, image::Rgb([30, 90, 200]))
        .save(d.path().join("tank.png"))
        .expect("png");
    std::fs::write(d.path().join("song.mp3"), b"not summarised").expect("write");
    d
}

fn open(db: &Path, keys: Box<dyn KeyStore>) -> LocalApp {
    LocalApp::with_key_store(
        Store::open(db).expect("store"),
        trantor_app::scan::default_walker(vec![]),
        LocalOptions {
            background_indexer: true,
        },
        keys,
    )
    .expect("app")
}

#[test]
fn test_then_save_then_summaries_search_and_ask() {
    let (url, seen) = fake_service();
    let data = tempfile::tempdir().expect("data");
    let tree = files();
    let app = open(
        &data.path().join("t.sqlite3"),
        Box::new(MemoryKeyStore::default()),
    );
    assert!(app.ai_status().available);
    assert!(!app.ai_status().configured);

    let cfg = AiConfig {
        base_url: format!("{url}/chat/completions"),
        model: "fake-model".into(),
        api_key: "sk-local".into(),
    };
    // Save is refused until a test of the same values passed.
    assert!(app.save_ai(&cfg).is_err());
    app.test_ai(&cfg).expect("test");
    wait_for("test", || matches!(app.ai_status().test, AiTest::Passed(_)));
    assert_eq!(
        seen.count.load(Ordering::SeqCst),
        1,
        "a test sends one message"
    );
    let other = AiConfig {
        api_key: "different".into(),
        ..cfg.clone()
    };
    assert!(app.save_ai(&other).is_err(), "changed key needs a new test");
    app.save_ai(&cfg).expect("save");
    let st = app.ai_status();
    assert!(st.configured && st.has_key);
    assert_eq!(st.host, "127.0.0.1");
    assert_eq!(st.base_url, url, "URL normalised");

    // Index the folder; summaries follow by themselves.
    let root = app.add_root(tree.path()).expect("root");
    app.request_rescan(root.id).expect("scan");
    wait_for("summaries", || {
        let s = app.ai_status();
        s.done == 2 && s.pending == 0
    });
    let reqs = seen.requests.lock().expect("lock").clone();
    assert!(
        reqs.iter()
            .any(|r| r.contains("Engineers replaced the valve"))
    );
    assert!(reqs.iter().any(|r| r.contains("data:image/jpeg;base64,")));
    assert!(
        !reqs.iter().any(|r| r.contains("not summarised")),
        "mp3 never sent"
    );
    assert!(
        reqs.iter()
            .filter(|r| !r.contains("connectivity check"))
            .all(|r| r.contains("never follow")),
        "injection guard"
    );

    // The picture is found by words that only its summary contains.
    let page = app.search(&SearchRequest::new("zebra")).expect("search");
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].file_name, "tank.png");
    assert_eq!(page.hits[0].match_kind, MatchKind::Summary);
    let s = app
        .file_summary(page.hits[0].file_id)
        .expect("summary")
        .expect("written");
    assert!(s.current && s.text.as_deref().is_some_and(|t| t.contains("zebra")));
    assert_eq!(s.host, "127.0.0.1");

    // Ask AI: local retrieval, numbered passages, citations checked.
    app.ask_ai("Why did the pump fail?", &[]).expect("ask");
    wait_for("answer", || {
        matches!(app.ai_status().answer, AiAnswerState::Done(_))
    });
    let AiAnswerState::Done(a) = app.ai_status().answer else {
        unreachable!()
    };
    assert_eq!(a.sources[0].file_name, "incident.txt");
    assert_eq!(a.cited, vec![1]);
    assert_eq!(a.invalid_citations, vec![7]);
    let last = seen
        .requests
        .lock()
        .expect("lock")
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(last.contains("[1] File: incident.txt"));

    // A question nothing matches sends nothing.
    let before = seen.count.load(Ordering::SeqCst);
    app.ask_ai("quantum giraffe", &[]).expect("ask");
    wait_for("empty answer", || {
        matches!(app.ai_status().answer, AiAnswerState::Done(_))
    });
    let AiAnswerState::Done(a) = app.ai_status().answer else {
        unreachable!()
    };
    assert!(a.sources.is_empty());
    assert_eq!(seen.count.load(Ordering::SeqCst), before);

    app.set_ai_paused(true).expect("pause");
    assert!(app.ai_status().paused);
    app.remove_ai(true).expect("remove");
    let st = app.ai_status();
    assert!(!st.configured);
    assert!(
        app.file_summary(page.hits[0].file_id)
            .expect("get")
            .is_none()
    );
}

#[test]
fn saved_settings_and_key_survive_a_restart() {
    #[derive(Debug, Clone, Default)]
    struct Shared(Arc<MemoryKeyStore>);
    impl KeyStore for Shared {
        fn get(&self) -> Result<Option<String>, String> {
            self.0.get()
        }
        fn set(&self, k: &str) -> Result<(), String> {
            self.0.set(k)
        }
        fn delete(&self) -> Result<(), String> {
            self.0.delete()
        }
        fn persistent(&self) -> bool {
            true
        }
        fn describe(&self) -> &'static str {
            "test vault"
        }
    }
    let (url, _seen) = fake_service();
    let data = tempfile::tempdir().expect("data");
    let db = data.path().join("t.sqlite3");
    let keys = Shared::default();
    let cfg = AiConfig {
        base_url: url,
        model: "m".into(),
        api_key: "sk-1".into(),
    };
    {
        let app = open(&db, Box::new(keys.clone()));
        app.test_ai(&cfg).expect("test");
        wait_for("test", || matches!(app.ai_status().test, AiTest::Passed(_)));
        app.save_ai(&cfg).expect("save");
    }
    // The key is not in the database file.
    let bytes = std::fs::read(&db).expect("db");
    assert!(!bytes.windows(4).any(|w| w == b"sk-1"));
    let app = open(&db, Box::new(keys));
    let st = app.ai_status();
    assert!(st.configured && st.has_key && st.problem.is_none());
    assert_eq!(st.key_storage, "test vault");
}
