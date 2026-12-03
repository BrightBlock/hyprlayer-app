//! The server reads the published changelog through the redirect a webview
//! can't follow, and answers empty when it can't, so the desktop falls back.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const CHANGELOG: &str = r#"{"versions":[
  {"version":"0.9.3","date":"2026-12-02","summary":"Update notices say what changed.","notes":["One.","Two."]},
  {"version":"0.9.2","date":"2026-12-01","summary":"Older."}
]}"#;

struct Stub {
    url: String,
    redirects: Arc<AtomicUsize>,
    served: Arc<AtomicUsize>,
    broken: Arc<AtomicBool>,
}

/// The site's shape: `/changelog.json` redirects, and only the target answers.
async fn changelog_stub() -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the changelog stub");
    let base = format!("http://{}", listener.local_addr().expect("stub address"));
    let stub = Stub {
        url: format!("{base}/changelog.json"),
        redirects: Arc::default(),
        served: Arc::default(),
        broken: Arc::default(),
    };
    let (redirects, served, broken) = (
        stub.redirects.clone(),
        stub.served.clone(),
        stub.broken.clone(),
    );
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (redirects, served, broken) = (redirects.clone(), served.clone(), broken.clone());
            let base = base.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..read]);
                let response = if head.starts_with("GET /changelog.json ") {
                    redirects.fetch_add(1, Ordering::SeqCst);
                    format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {base}/updates/changelog.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else if head.starts_with("GET /updates/changelog.json ")
                    && broken.load(Ordering::SeqCst)
                {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else if head.starts_with("GET /updates/changelog.json ") {
                    served.fetch_add(1, Ordering::SeqCst);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{CHANGELOG}",
                        CHANGELOG.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    stub
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_notes() {
    let stub = changelog_stub().await;
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_RELEASE_NOTES_URL", stub.url.clone());
    let mut j = Journey::new("release_notes", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("the server says in its hello that it answers release notes");
    let features = client.server_features();
    j.guard(
        "the hello lists release_notes",
        features.release_notes,
        json!({ "release_notes": features.release_notes }),
    );

    j.step("the changelog is read through its redirect");
    let notes = j
        .call(&client, Request::GetReleaseNotes {})
        .await
        .expect("get_release_notes");
    let versions: Vec<&str> = notes
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["version"].as_str())
        .collect();
    j.guard(
        "the newest release comes first with its summary and notes",
        versions == ["0.9.3", "0.9.2"]
            && notes[0]["summary"] == "Update notices say what changed."
            && notes[0]["notes"] == json!(["One.", "Two."])
            && notes[1]["notes"] == json!([]),
        notes.clone(),
    );
    j.guard(
        "the fetch followed the redirect to the file",
        stub.redirects.load(Ordering::SeqCst) == 1 && stub.served.load(Ordering::SeqCst) == 1,
        json!({
            "redirects": stub.redirects.load(Ordering::SeqCst),
            "served": stub.served.load(Ordering::SeqCst),
        }),
    );

    j.step("a changelog the server can't read answers empty, so the desktop falls back");
    stub.broken.store(true, Ordering::SeqCst);
    let notes = j
        .call(&client, Request::GetReleaseNotes {})
        .await
        .expect("get_release_notes while the site is down");
    j.guard(
        "an unreadable changelog is an empty list, not an error",
        notes == Value::Array(vec![]),
        notes.clone(),
    );

    j.finish();
}
