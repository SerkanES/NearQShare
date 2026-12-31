//! The web page for phones and PCs without Quick Share. Everything stays on the local network.
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::{Arc, Mutex as SyncMutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::files;
use crate::settings::APP_NAME;
use crate::state::{file_name, new_id, Browser, Kind, Phase, SharedHub, Transfer};

const COOKIE: &str = "nearqshare";
const CHUNK: usize = 4 << 20;
const MAX_UPLOADS: usize = 16;
/// A phone that locks its screen pauses its page. After this long the upload is given up.
const PATIENCE: Duration = Duration::from_secs(300);
const WRONG_PINS: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(30);

struct Upload {
    owner: String,
    transfer: String,
    name: String,
    size: u64,
    partial: PathBuf,
    folder: PathBuf,
    cancel: CancellationToken,
    /// `None` once the upload has ended.
    file: Mutex<Option<Open>>,
    touched: SyncMutex<Instant>,
}

struct Open {
    file: tokio::fs::File,
    received: u64,
}

#[derive(Clone)]
pub struct App {
    hub: SharedHub,
    uploads: Arc<SyncMutex<HashMap<String, Arc<Upload>>>>,
}

struct Fail(StatusCode, String);

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn fail<T>(code: StatusCode, text: impl Into<String>) -> Result<T, Fail> {
    Err(Fail(code, text.into()))
}

fn io_fail(error: std::io::Error) -> Fail {
    log::error!("portal: {error}");
    match error.kind() {
        std::io::ErrorKind::StorageFull => Fail(StatusCode::INSUFFICIENT_STORAGE, "The PC's disk is full.".into()),
        _ => Fail(StatusCode::INTERNAL_SERVER_ERROR, "The PC could not save the file.".into()),
    }
}

/// A request from a paired browser.
struct Paired {
    token: String,
    name: String,
    kind: Kind,
}

fn session(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

impl FromRequestParts<App> for Paired {
    type Rejection = Fail;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Fail> {
        let token = session(&parts.headers).unwrap_or_default().to_owned();
        let mut state = app.hub.read();
        if state.portal.on {
            if let Some(browser) = state.portal.browsers.get_mut(&token) {
                browser.seen = Instant::now();
                return Ok(Paired { token, name: browser.name.clone(), kind: browser.kind });
            }
        }
        fail(StatusCode::UNAUTHORIZED, "Enter the PIN shown on the PC.")
    }
}

/// What the browser says it runs on. Phones no longer give their model.
fn describe(agent: &str) -> (&'static str, Kind) {
    let has = |word| agent.contains(word);
    if has("iPhone") {
        ("iPhone", Kind::Phone)
    } else if has("iPad") {
        ("iPad", Kind::Tablet)
    } else if has("Android") && has("Mobile") {
        ("Android Phone", Kind::Phone)
    } else if has("Android") {
        ("Android Tablet", Kind::Tablet)
    } else if has("Windows") {
        ("Windows PC", Kind::Computer)
    } else if has("Macintosh") {
        ("Mac", Kind::Computer)
    } else if has("Linux") {
        ("Linux PC", Kind::Computer)
    } else {
        ("Web browser", Kind::Computer)
    }
}

#[derive(Deserialize)]
struct GivenPin {
    pin: String,
}

async fn pair(State(app): State<App>, headers: HeaderMap, Json(given): Json<GivenPin>) -> Result<Response, Fail> {
    let agent = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let (name, kind) = describe(agent);
    let token = format!("{}{}", new_id(), new_id());
    app.hub.update(|state| {
        let portal = &mut state.portal;
        let now = Instant::now();
        if let Some(until) = portal.locked_until.filter(|until| *until > now) {
            let wait = (until - now).as_secs() + 1;
            return fail(StatusCode::TOO_MANY_REQUESTS, format!("Too many wrong PINs. Try again in {wait} seconds."));
        }
        if given.pin.trim() != portal.pin || now >= portal.pin_until {
            portal.wrong_pins += 1;
            if portal.wrong_pins >= WRONG_PINS {
                // Six digits hold up only if they can't be tried one after another.
                portal.locked_until = Some(now + LOCKOUT);
                state.renew_pin();
            }
            return fail(StatusCode::FORBIDDEN, "That PIN is wrong or has expired. Check the PC's screen.");
        }
        portal.wrong_pins = 0;
        portal.browsers.insert(token.clone(), Browser { id: new_id(), name: name.into(), kind, seen: now, calls: 0 });
        state.toast(format!("{name} connected."));
        Ok(())
    })?;
    let cookie = format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict");
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

async fn logout(State(app): State<App>, paired: Paired) -> StatusCode {
    app.hub.update(|state| state.portal.browsers.remove(&paired.token));
    app.drop_uploads(|upload| upload.owner == paired.token, "The phone disconnected.").await;
    StatusCode::NO_CONTENT
}

async fn news(State(app): State<App>, paired: Paired) -> Json<Value> {
    // Wakes the window too, so a phone that comes back is listed again.
    app.hub.changed.notify_one();
    let state = app.hub.read();
    Json(json!({
        "pc": state.settings.name(),
        "you": paired.name,
        "kind": paired.kind,
        "calls": state.portal.browsers.get(&paired.token).map_or(0, |browser| browser.calls),
        "files": state.queue,
    }))
}

#[derive(Deserialize)]
struct NewUpload {
    name: String,
    size: u64,
}

async fn begin(State(app): State<App>, paired: Paired, Json(new): Json<NewUpload>) -> Result<Json<Value>, Fail> {
    if app.uploads.lock().unwrap().values().filter(|upload| upload.owner == paired.token).count() >= MAX_UPLOADS {
        return fail(StatusCode::TOO_MANY_REQUESTS, "Too many uploads at once.");
    }
    let folder = app.hub.read().settings.folder();
    tokio::fs::create_dir_all(&folder).await.map_err(io_fail)?;
    if crate::win::free_space(&folder).is_some_and(|free| free <= new.size) {
        return fail(StatusCode::INSUFFICIENT_STORAGE, "There is not enough free space on the PC.");
    }
    let id = new_id();
    let name = files::safe_name(&new.name);
    let partial = folder.join(format!(".nearqshare-{id}.partial"));
    let file = tokio::fs::File::create_new(&partial).await.map_err(io_fail)?;
    let transfer = Transfer::new(format!("{name} from {}", paired.name), paired.kind, false, new.size);
    let upload = Arc::new(Upload {
        owner: paired.token,
        transfer: transfer.id.clone(),
        name,
        size: new.size,
        partial,
        folder,
        cancel: transfer.cancel.clone(),
        file: Mutex::new(Some(Open { file, received: 0 })),
        touched: SyncMutex::new(Instant::now()),
    });
    app.hub.update(|state| {
        state.arrivals += 1;
        state.start(transfer);
    });
    app.uploads.lock().unwrap().insert(id.clone(), upload.clone());
    if new.size == 0 {
        let mut open = upload.file.lock().await;
        app.complete(&id, &upload, &mut open).await?;
    }
    Ok(Json(json!({ "id": id, "chunk": CHUNK })))
}

#[derive(Deserialize)]
struct Offset {
    offset: u64,
}

async fn chunk(
    State(app): State<App>,
    paired: Paired,
    Path(id): Path<String>,
    Query(at): Query<Offset>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, Fail> {
    let upload = app.upload(&id, &paired)?;
    let mut slot = upload.file.lock().await;
    let gone = || Fail(StatusCode::GONE, "This upload was cancelled on the PC.".into());
    if upload.cancel.is_cancelled() {
        return Err(gone());
    }
    let open = slot.as_mut().ok_or_else(gone)?;
    *upload.touched.lock().unwrap() = Instant::now();
    let resume = |received| Ok(Json(json!({ "received": received })));
    if at.offset != open.received {
        // Sent again after a lost answer. The page carries on from here.
        return resume(open.received);
    }
    if body.is_empty() || open.received + body.len() as u64 > upload.size {
        return fail(StatusCode::BAD_REQUEST, "The file changed while it was being sent.");
    }
    let sum: String = Sha256::digest(&body).iter().map(|byte| format!("{byte:02x}")).collect();
    if headers.get("x-sha256").and_then(|value| value.to_str().ok()) != Some(&sum) {
        app.hub.update(|state| state.integrity_ok = false);
        return fail(StatusCode::UNPROCESSABLE_ENTITY, "A part of the file arrived damaged.");
    }
    if let Err(error) = open.file.write_all(&body).await {
        let answer = io_fail(error);
        app.end(&id, &upload, &mut slot, Phase::Failed, Some(answer.1.clone())).await;
        return Err(answer);
    }
    open.received += body.len() as u64;
    let received = open.received;
    app.hub.update(|state| {
        // The damaged part, if there was one, has now arrived intact.
        state.integrity_ok = true;
        if let Some(transfer) = state.transfer(&upload.transfer) {
            transfer.progress(received);
        }
    });
    if received == upload.size {
        app.complete(&id, &upload, &mut slot).await?;
    }
    resume(received)
}

async fn received(State(app): State<App>, paired: Paired, Path(id): Path<String>) -> Result<Json<Value>, Fail> {
    let upload = app.upload(&id, &paired)?;
    let slot = upload.file.lock().await;
    match slot.as_ref() {
        Some(open) => Ok(Json(json!({ "received": open.received }))),
        None => fail(StatusCode::GONE, "This upload has ended."),
    }
}

async fn abandon(State(app): State<App>, paired: Paired, Path(id): Path<String>) -> Result<StatusCode, Fail> {
    let upload = app.upload(&id, &paired)?;
    let mut slot = upload.file.lock().await;
    app.end(&id, &upload, &mut slot, Phase::Cancelled, None).await;
    Ok(StatusCode::NO_CONTENT)
}

impl App {
    pub fn new(hub: SharedHub) -> Self {
        Self { hub, uploads: Default::default() }
    }

    /// Only the browser that started an upload can go on with it.
    fn upload(&self, id: &str, paired: &Paired) -> Result<Arc<Upload>, Fail> {
        match self.uploads.lock().unwrap().get(id) {
            Some(upload) if upload.owner == paired.token => Ok(upload.clone()),
            _ => fail(StatusCode::GONE, "This upload has ended."),
        }
    }

    async fn complete(&self, id: &str, upload: &Upload, slot: &mut Option<Open>) -> Result<(), Fail> {
        let Some(mut open) = slot.take() else { return Ok(()) };
        let saved = async {
            open.file.flush().await?;
            open.file.sync_all().await?;
            // Windows moves a file only once it is closed.
            drop(open.file.into_std().await);
            files::mark_downloaded(&upload.partial);
            files::publish(&upload.partial, &upload.folder, &upload.name)
        };
        let saved = saved.await;
        self.uploads.lock().unwrap().remove(id);
        match saved {
            Ok(_) => {
                self.hub.update(|state| state.finish(&upload.transfer, Phase::Done, None, 1));
                Ok(())
            }
            Err(error) => {
                let answer = io_fail(error);
                let _ = std::fs::remove_file(&upload.partial);
                self.hub.update(|state| {
                    state.finish(&upload.transfer, Phase::Failed, Some(answer.1.clone()), 0)
                });
                Err(answer)
            }
        }
    }

    async fn end(&self, id: &str, upload: &Upload, slot: &mut Option<Open>, phase: Phase, note: Option<String>) {
        if let Some(open) = slot.take() {
            drop(open.file.into_std().await);
            if let Err(error) = std::fs::remove_file(&upload.partial) {
                log::warn!("could not remove {}: {error}", upload.partial.display());
            }
        }
        self.uploads.lock().unwrap().remove(id);
        self.hub.update(|state| state.finish(&upload.transfer, phase, note, 0));
    }

    async fn drop_uploads(&self, which: impl Fn(&Upload) -> bool, note: &str) {
        let chosen: Vec<_> = {
            let uploads = self.uploads.lock().unwrap();
            uploads.iter().filter(|(_, upload)| which(upload)).map(|(id, u)| (id.clone(), u.clone())).collect()
        };
        for (id, upload) in chosen {
            let mut slot = upload.file.lock().await;
            let phase = if upload.cancel.is_cancelled() { Phase::Cancelled } else { Phase::Failed };
            let note = (phase == Phase::Failed).then(|| note.to_owned());
            self.end(&id, &upload, &mut slot, phase, note).await;
        }
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/", get(page))
            .route("/inter-latin.woff2", get(|| async { font(crate::INTER_LATIN) }))
            .route("/inter-latin-ext.woff2", get(|| async { font(crate::INTER_LATIN_EXT) }))
            .route("/api/pair", post(pair))
            .route("/api/logout", post(logout))
            .route("/api/state", get(news))
            .route("/api/upload", post(begin))
            .route("/api/upload/{id}", put(chunk).get(received).delete(abandon))
            .route("/api/file/{id}", get(download))
            .layer(DefaultBodyLimit::max(CHUNK + 1024))
            .with_state(self.clone())
    }
}

async fn page() -> Response {
    let html = include_str!("../ui/portal.html").replace("{{NAME}}", APP_NAME);
    let policy = "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; \
                  worker-src blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        html,
    )
        .into_response()
}

fn font(bytes: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, "font/woff2"), (header::CACHE_CONTROL, "max-age=604800")], bytes).into_response()
}

/// `bytes=5-9` or `bytes=5-`, as phones ask for the rest of a broken-off download.
fn range(headers: &HeaderMap, size: u64) -> Option<(u64, u64)> {
    let (from, to) = headers.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?.split_once('-')?;
    let from: u64 = from.parse().ok()?;
    let to: u64 = if to.is_empty() { size.checked_sub(1)? } else { to.parse().ok()? };
    (from <= to && to < size).then_some((from, to))
}

fn disposition(name: &str) -> HeaderValue {
    let encoded: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    HeaderValue::try_from(format!("attachment; filename*=UTF-8''{encoded}")).expect("only plain characters")
}

async fn download(
    State(app): State<App>,
    paired: Paired,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Fail> {
    let missing = || Fail(StatusCode::NOT_FOUND, "That file is no longer shared.".into());
    let path = {
        let state = app.hub.read();
        let item = state.queue.iter().find(|item| item.id == id).ok_or_else(missing)?;
        item.path.clone()
    };
    let mut file = tokio::fs::File::open(&path).await.map_err(|_| missing())?;
    let size = file.metadata().await.map_err(io_fail)?.len();
    let part = range(&headers, size);
    let (from, length) = part.map_or((0, size), |(from, to)| (from, to - from + 1));
    if from > 0 {
        file.seek(std::io::SeekFrom::Start(from)).await.map_err(io_fail)?;
    }
    let name = file_name(&path);
    let transfer = Transfer::new(format!("{name} to {}", paired.name), paired.kind, true, length);
    let body = Counted {
        inner: ReaderStream::with_capacity(file.take(length), 256 << 10),
        hub: app.hub.clone(),
        cancel: Box::pin(transfer.cancel.clone().cancelled_owned()),
        token: transfer.cancel.clone(),
        transfer: app.hub.update(|state| state.start(transfer)),
        sent: 0,
        length,
    };
    let mut response = Response::new(Body::from_stream(body));
    let set = response.headers_mut();
    set.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    set.insert(header::CONTENT_LENGTH, length.into());
    set.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    set.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    set.insert(header::CONTENT_DISPOSITION, disposition(&name));
    if let Some((from, to)) = part {
        let value = HeaderValue::try_from(format!("bytes {from}-{to}/{size}")).expect("only digits");
        set.insert(header::CONTENT_RANGE, value);
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    Ok(response)
}

/// A download that reports how far it got, and that the window can cancel.
struct Counted {
    inner: ReaderStream<tokio::io::Take<tokio::fs::File>>,
    hub: SharedHub,
    transfer: String,
    token: CancellationToken,
    cancel: Pin<Box<tokio_util::sync::WaitForCancellationFutureOwned>>,
    sent: u64,
    length: u64,
}

impl Stream for Counted {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.cancel.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(std::io::Error::other("cancelled on the PC"))));
        }
        let next = Pin::new(&mut self.inner).poll_next(cx);
        if let Poll::Ready(Some(Ok(bytes))) = &next {
            self.sent += bytes.len() as u64;
            let sent = self.sent;
            self.hub.update(|state| {
                if let Some(transfer) = state.transfer(&self.transfer) {
                    transfer.progress(sent);
                }
            });
        }
        next
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let phase = if self.sent == self.length {
            Phase::Done
        } else if self.token.is_cancelled() {
            Phase::Cancelled
        } else {
            Phase::Failed
        };
        self.hub.update(|state| state.finish(&self.transfer, phase, None, 0));
    }
}

/// The address other devices on the network reach this PC at.
fn lan_address() -> Option<Ipv4Addr> {
    // Connecting a UDP socket sends nothing. It only asks Windows which way out it would take.
    let route = std::net::UdpSocket::bind("0.0.0.0:0").ok().and_then(|socket| {
        socket.connect("192.0.2.1:9").ok()?;
        match socket.local_addr().ok()?.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }
    });
    let usable = |ip: &Ipv4Addr| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified();
    route.filter(usable).or_else(|| {
        if_addrs::get_if_addrs().ok()?.into_iter().find_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if usable(&ip) && ip.is_private() => Some(ip),
            _ => None,
        })
    })
}

/// The chosen port, or the next free one.
async fn bind(port: u16) -> std::io::Result<TcpListener> {
    let mut last = None;
    for port in (port..=u16::MAX).take(10) {
        match TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await {
            Ok(listener) => return Ok(listener),
            Err(error) => last = Some(error),
        }
    }
    Err(last.expect("at least one port was tried"))
}

pub async fn run(hub: SharedHub) {
    let app = App::new(hub.clone());
    let mut config = hub.portal_config.subscribe();
    loop {
        let (on, port) = *config.borrow_and_update();
        hub.update(|state| {
            state.portal.on = on;
            state.portal.error = None;
            state.portal.url.clear();
            if !on {
                state.portal.browsers.clear();
            }
        });
        if !on {
            app.drop_uploads(|_| true, "The web portal was switched off.").await;
            if config.changed().await.is_err() {
                return;
            }
            continue;
        }
        let listener = match bind(port).await {
            Ok(listener) => listener,
            Err(error) => {
                hub.update(|state| {
                    state.portal.error = Some(format!("Port {port} can't be used: {error}. Pick another in Settings."))
                });
                if config.changed().await.is_err() {
                    return;
                }
                continue;
            }
        };
        let port = listener.local_addr().map_or(port, |addr| addr.port());
        tokio::select! {
            result = axum::serve(listener, app.router()).into_future() => log::error!("portal stopped: {result:?}"),
            () = housekeeping(&app, port) => {}
            changed = config.changed() => if changed.is_err() { return },
        }
    }
}

async fn housekeeping(app: &App, port: u16) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut online = 0;
    loop {
        tick.tick().await;
        let url = lan_address().map(|ip| format!("http://{ip}:{port}")).unwrap_or_default();
        let (stale, now_online) = {
            let state = app.hub.read();
            let now_online = state.portal.browsers.values().filter(|b| b.seen.elapsed() < Duration::from_secs(8)).count();
            (state.portal.url != url || state.portal.pin_until <= Instant::now(), now_online)
        };
        if stale || now_online != online {
            online = now_online;
            app.hub.update(|state| {
                state.portal.url = url;
                if state.portal.pin_until <= Instant::now() {
                    state.renew_pin();
                }
            });
        }
        let paired: Vec<String> = app.hub.read().portal.browsers.keys().cloned().collect();
        app.drop_uploads(|upload| !paired.contains(&upload.owner), "The phone was disconnected.").await;
        app.drop_uploads(
            |upload| upload.cancel.is_cancelled() || upload.touched.lock().unwrap().elapsed() > PATIENCE,
            "The phone stopped sending.",
        )
        .await;
    }
}

#[cfg(test)]
mod tests;
