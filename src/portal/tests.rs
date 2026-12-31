//! Talks to the real server over a socket on this PC.
use tokio::net::TcpStream;

use super::*;
use crate::settings::Settings;
use crate::state::Hub;

struct Rig {
    hub: SharedHub,
    app: App,
    addr: SocketAddr,
    dir: PathBuf,
}

async fn rig() -> Rig {
    let dir = files::test_dir();
    let settings = Settings { chosen_folder: Some(dir.join("saved")), ..Default::default() };
    let (hub, commands) = Hub::new(settings, dir.join("settings.json"));
    std::mem::forget(commands);
    let app = App::new(hub.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router();
    tokio::spawn(async move { axum::serve(listener, router).await });
    Rig { hub, app, addr, dir }
}

struct Answer {
    code: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Rig {
    async fn ask(&self, method: &str, path: &str, cookie: &str, extra: &str, body: &[u8]) -> Answer {
        let mut socket = TcpStream::connect(self.addr).await.unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: pc\r\nConnection: close\r\nCookie: a=b; {COOKIE}={cookie}\r\n\
             User-Agent: Mozilla/5.0 (Linux; Android 10; K) Mobile\r\nContent-Length: {}\r\n{extra}\r\n",
            body.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        let _ = socket.write_all(body).await;
        let mut answer = Vec::new();
        let _ = socket.read_to_end(&mut answer).await;
        let split = answer.windows(4).position(|w| w == b"\r\n\r\n").expect("an answer") + 4;
        let head = String::from_utf8(answer[..split].to_vec()).unwrap();
        Answer { code: head[9..12].parse().unwrap(), head, body: answer[split..].to_vec() }
    }

    async fn json(&self, method: &str, path: &str, cookie: &str, body: Value) -> Answer {
        self.ask(method, path, cookie, "Content-Type: application/json\r\n", body.to_string().as_bytes()).await
    }

    async fn pair(&self) -> String {
        let pin = self.hub.read().portal.pin.clone();
        let answer = self.json("POST", "/api/pair", "", json!({ "pin": pin })).await;
        assert_eq!(answer.code, 200);
        assert!(answer.head.contains("HttpOnly; SameSite=Strict"));
        answer.head.split(&format!("{COOKIE}=")).nth(1).unwrap().split(';').next().unwrap().to_owned()
    }

    async fn put(&self, id: &str, cookie: &str, offset: usize, bytes: &[u8], sum: Option<&str>) -> Answer {
        let right: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        let extra = format!("X-SHA256: {}\r\n", sum.unwrap_or(&right));
        self.ask("PUT", &format!("/api/upload/{id}?offset={offset}"), cookie, &extra, bytes).await
    }

    fn saved(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.join("saved"))
            .map(|dir| dir.map(|entry| file_name(&entry.unwrap().path())).collect())
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn nothing_works_without_pairing() {
    let rig = rig().await;
    rig.hub.add_files(vec![std::env::current_exe().unwrap()]);
    let file = rig.hub.read().queue[0].id.clone();
    for (method, path) in [
        ("GET", "/api/state".to_owned()),
        ("GET", format!("/api/file/{file}")),
        ("POST", "/api/upload".into()),
        ("PUT", "/api/upload/x?offset=0".into()),
        ("POST", "/api/logout".into()),
    ] {
        for cookie in ["", "made-up"] {
            assert_eq!(rig.ask(method, &path, cookie, "", b"").await.code, 401, "{method} {path}");
        }
    }
    let page = rig.ask("GET", "/", "", "", b"").await;
    assert_eq!(page.code, 200);
    assert!(!String::from_utf8(page.body).unwrap().contains("{{NAME}}"));
}

#[tokio::test]
async fn guessing_pins_is_stopped() {
    let rig = rig().await;
    let first = rig.hub.read().portal.pin.clone();
    let wrong = if first == "000000" { "111111" } else { "000000" };
    for _ in 0..WRONG_PINS {
        assert_eq!(rig.json("POST", "/api/pair", "", json!({ "pin": wrong })).await.code, 403);
    }
    let now = rig.hub.read().portal.pin.clone();
    assert_eq!(rig.json("POST", "/api/pair", "", json!({ "pin": now })).await.code, 429);
    rig.hub.update(|state| state.portal.locked_until = None);
    rig.pair().await;

    rig.hub.update(|state| state.portal.pin_until = Instant::now());
    let expired = rig.hub.read().portal.pin.clone();
    assert_eq!(rig.json("POST", "/api/pair", "", json!({ "pin": expired })).await.code, 403);
}

#[tokio::test]
async fn an_upload_survives_damage_and_repeats() {
    let rig = rig().await;
    let me = rig.pair().await;
    let bytes: Vec<u8> = (0..CHUNK + 1000).map(|n| (n % 251) as u8).collect();
    let new = json!({ "name": "../Tatil fotoğrafı.jpg", "size": bytes.len() });
    let id = rig.json("POST", "/api/upload", &me, new).await.json()["id"].as_str().unwrap().to_owned();

    assert_eq!(rig.put(&id, &me, 0, &bytes[..CHUNK], Some("0000")).await.code, 422);
    assert!(!rig.hub.read().integrity_ok);
    assert_eq!(rig.put(&id, &me, 0, &bytes[..CHUNK], None).await.json()["received"], CHUNK);
    assert!(rig.hub.read().integrity_ok);
    // The same part once more, as after a lost answer, changes nothing.
    assert_eq!(rig.put(&id, &me, 0, &bytes[..CHUNK], None).await.json()["received"], CHUNK);
    assert_eq!(rig.saved().len(), 1, "only the partial file so far");
    // Another paired phone can't touch it, and it can't grow past its size.
    let other = rig.pair().await;
    assert_eq!(rig.put(&id, &other, CHUNK, &bytes[CHUNK..], None).await.code, 410);
    assert_eq!(rig.put(&id, &me, CHUNK, &[1; 1001], None).await.code, 400);

    assert_eq!(rig.put(&id, &me, CHUNK, &bytes[CHUNK..], None).await.code, 200);
    assert_eq!(rig.saved(), ["Tatil fotoğrafı.jpg"]);
    assert_eq!(std::fs::read(rig.dir.join("saved/Tatil fotoğrafı.jpg")).unwrap(), bytes);
    let state = rig.hub.read();
    assert_eq!(state.transfers[0].phase, Phase::Done);
    assert_eq!((state.files_received, state.bytes_moved), (1, bytes.len() as u64));
}

#[tokio::test]
async fn cancelled_uploads_leave_nothing_and_empty_files_arrive() {
    let rig = rig().await;
    let me = rig.pair().await;
    let start = |name: &'static str, size: u64| rig.json("POST", "/api/upload", &me, json!({ "name": name, "size": size }));

    let id = start("a.bin", 10).await.json()["id"].as_str().unwrap().to_owned();
    rig.put(&id, &me, 0, b"12345", None).await;
    rig.hub.read().transfers[0].cancel.cancel();
    assert_eq!(rig.put(&id, &me, 5, b"67890", None).await.code, 410);
    rig.app.drop_uploads(|upload| upload.cancel.is_cancelled(), "").await;
    assert_eq!(rig.hub.read().transfers[0].phase, Phase::Cancelled);

    let id = start("b.bin", 10).await.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(rig.ask("DELETE", &format!("/api/upload/{id}"), &me, "", b"").await.code, 204);
    assert!(rig.saved().is_empty());

    assert_eq!(start("empty.txt", 0).await.code, 200);
    assert_eq!(rig.saved(), ["empty.txt"]);
    assert_eq!(start("huge.bin", u64::MAX).await.code, 507);
}

#[tokio::test]
async fn downloads_whole_and_in_part() {
    let rig = rig().await;
    let me = rig.pair().await;
    let path = rig.dir.join("yaz tatili ş.txt");
    std::fs::write(&path, b"0123456789").unwrap();
    rig.hub.add_files(vec![path]);
    let news = rig.ask("GET", "/api/state", &me, "", b"").await.json();
    assert_eq!(news["files"][0]["name"], "yaz tatili ş.txt");
    assert_eq!(news["you"], "Android Phone");
    let link = format!("/api/file/{}", news["files"][0]["id"].as_str().unwrap());

    let whole = rig.ask("GET", &link, &me, "", b"").await;
    assert_eq!((whole.code, whole.body.as_slice()), (200, &b"0123456789"[..]));
    assert!(whole.head.contains("filename*=UTF-8''yaz%20tatili%20%C5%9F.txt"));
    let rest = rig.ask("GET", &link, &me, "Range: bytes=7-\r\n", b"").await;
    assert_eq!((rest.code, rest.body.as_slice()), (206, &b"789"[..]));
    assert!(rest.head.contains("bytes 7-9/10"));
    assert_eq!(rig.hub.read().transfers[1].phase, Phase::Done);

    rig.hub.update(|state| state.queue.clear());
    assert_eq!(rig.ask("GET", &link, &me, "", b"").await.code, 404);
    // Disconnected in the window, or the portal switched off.
    rig.hub.update(|state| state.portal.on = false);
    assert_eq!(rig.ask("GET", "/api/state", &me, "", b"").await.code, 401);
}
