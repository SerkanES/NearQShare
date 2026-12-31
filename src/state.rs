//! Everything the window shows, in one place. The Quick Share engine and the web portal change it,
//! and the window redraws from a snapshot of it.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use qrcode::{Color, QrCode};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Notify};
use tokio_util::sync::CancellationToken;

use crate::quickshare::Command;
use crate::settings::{Settings, APP_NAME};

pub const PIN_LIFE: Duration = Duration::from_secs(30 * 60);
const MAX_ACTIVITY: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Phone,
    Tablet,
    Computer,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueueItem {
    pub id: String,
    #[serde(skip)]
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    pub id: String,
    pub from: String,
    pub kind: Kind,
    pub files: Vec<String>,
    pub text: Option<String>,
    pub pin: Option<String>,
    pub total: u64,
}

/// A phone or PC that paired with the web page.
pub struct Browser {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub seen: Instant,
    /// Raised when this phone is picked in the window, so its page opens the file list.
    pub calls: u32,
}

impl Browser {
    /// An open page asks for news every two seconds.
    fn online(&self) -> bool {
        self.seen.elapsed() < Duration::from_secs(8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Waiting,
    Active,
    Done,
    Failed,
    Declined,
    Cancelled,
}

impl Phase {
    pub fn over(self) -> bool {
        !matches!(self, Phase::Waiting | Phase::Active)
    }
}

pub struct Transfer {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub outgoing: bool,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub pin: Option<String>,
    pub note: Option<String>,
    pub text: Option<String>,
    pub cancel: CancellationToken,
    speed: f64,
    mark: (Instant, u64),
}

impl Transfer {
    pub fn new(title: String, kind: Kind, outgoing: bool, total: u64) -> Self {
        Self {
            id: new_id(),
            title,
            kind,
            outgoing,
            phase: Phase::Active,
            done: 0,
            total,
            pin: None,
            note: None,
            text: None,
            cancel: CancellationToken::new(),
            speed: 0.0,
            mark: (Instant::now(), 0),
        }
    }

    pub fn progress(&mut self, done: u64) {
        self.done = done;
        let elapsed = self.mark.0.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let now = done.saturating_sub(self.mark.1) as f64 / elapsed;
            self.speed = if self.speed == 0.0 { now } else { self.speed * 0.6 + now * 0.4 };
            self.mark = (Instant::now(), done);
        }
    }

    fn view(&self) -> Value {
        json!({
            "id": self.id, "title": self.title, "kind": self.kind, "outgoing": self.outgoing, "phase": self.phase,
            "done": self.done, "total": self.total, "speed": self.speed as u64, "pin": self.pin,
            "note": self.note, "hasText": self.text.is_some(),
        })
    }
}

pub struct Portal {
    pub on: bool,
    /// `http://192.168.1.5:53317`, or empty while there is no network.
    pub url: String,
    pub error: Option<String>,
    pub pin: String,
    pub pin_until: Instant,
    pub wrong_pins: u32,
    pub locked_until: Option<Instant>,
    /// By session cookie.
    pub browsers: HashMap<String, Browser>,
}

pub struct State {
    pub settings: Settings,
    pub queue: Vec<QueueItem>,
    pub peers: Vec<Peer>,
    pub offers: Vec<Offer>,
    /// Newest first.
    pub transfers: Vec<Transfer>,
    pub portal: Portal,
    pub receive_until: Option<Instant>,
    pub quickshare_error: Option<String>,
    /// Since the program was opened.
    pub files_received: u64,
    pub bytes_moved: u64,
    pub integrity_ok: bool,
    /// Counts requests and uploads as they begin, for a hidden window to come up.
    pub arrivals: u32,
    /// Whether Windows starts this copy, as far as known.
    pub autostart: bool,
    toast: (u32, String),
}

pub struct Hub {
    state: Mutex<State>,
    settings_file: PathBuf,
    pub changed: Notify,
    pub engine: mpsc::UnboundedSender<Command>,
    /// Whether the web portal runs, and on which port.
    pub portal_config: watch::Sender<(bool, u16)>,
}

pub type SharedHub = Arc<Hub>;

pub fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

pub fn new_pin() -> String {
    format!("{:06}", rand::random_range(0..1_000_000))
}

impl Hub {
    pub fn new(
        settings: Settings,
        settings_file: PathBuf,
    ) -> (SharedHub, mpsc::UnboundedReceiver<Command>) {
        let (engine, commands) = mpsc::unbounded_channel();
        let (portal_config, _) = watch::channel((settings.portal_on, settings.portal_port));
        let hub = Hub {
            state: Mutex::new(State {
                portal: Portal {
                    on: settings.portal_on,
                    url: String::new(),
                    error: None,
                    pin: new_pin(),
                    pin_until: Instant::now() + PIN_LIFE,
                    wrong_pins: 0,
                    locked_until: None,
                    browsers: HashMap::new(),
                },
                settings,
                queue: Vec::new(),
                peers: Vec::new(),
                offers: Vec::new(),
                transfers: Vec::new(),
                receive_until: None,
                quickshare_error: None,
                files_received: 0,
                bytes_moved: 0,
                integrity_ok: true,
                arrivals: 0,
                autostart: false,
                toast: (0, String::new()),
            }),
            settings_file,
            changed: Notify::new(),
            engine,
            portal_config,
        };
        (Arc::new(hub), commands)
    }

    /// For reading. Nothing is redrawn.
    pub fn read(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Changes the state and has the window redrawn.
    pub fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let (result, save) = {
            let mut state = self.read();
            let before = state.settings.clone();
            let result = change(&mut state);
            (result, (state.settings != before).then(|| state.settings.clone()))
        };
        if let Some(settings) = save {
            if let Err(error) = settings.save(&self.settings_file) {
                log::error!("could not save the settings: {error}");
            }
        }
        self.changed.notify_one();
        result
    }

    pub fn command(&self, command: Command) {
        if self.engine.send(command).is_err() {
            log::error!("the Quick Share engine has stopped");
        }
    }

    pub fn toast(&self, text: impl Into<String>) {
        self.update(|state| state.toast(text));
    }

    /// Looks for phones only while there is something to send them: searching makes nearby phones
    /// show a notification, and keeps the Bluetooth radio busy.
    pub fn refresh_search(&self) {
        let wanted = !self.read().queue.is_empty();
        self.command(Command::Search(wanted));
    }

    pub fn add_files(&self, paths: Vec<PathBuf>) {
        let found = crate::files::expand(paths);
        self.update(|state| {
            if found.is_empty() {
                state.toast("There are no files in that selection.");
            }
            for (path, size) in found {
                if !state.queue.iter().any(|item| item.path == path) {
                    state.queue.push(QueueItem { id: new_id(), name: file_name(&path), path, size });
                }
            }
        });
        self.refresh_search();
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

impl State {
    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = (self.toast.0 + 1, text.into());
    }

    pub fn start(&mut self, transfer: Transfer) -> String {
        let id = transfer.id.clone();
        self.transfers.insert(0, transfer);
        while self.transfers.len() > MAX_ACTIVITY {
            match self.transfers.iter().rposition(|transfer| transfer.phase.over()) {
                Some(oldest) => drop(self.transfers.remove(oldest)),
                None => break,
            }
        }
        id
    }

    pub fn transfer(&mut self, id: &str) -> Option<&mut Transfer> {
        self.transfers.iter_mut().find(|transfer| transfer.id == id)
    }

    /// Ends a transfer once. `files` counts towards the totals when it came in complete.
    pub fn finish(&mut self, id: &str, phase: Phase, note: Option<String>, files: u64) {
        let Some(transfer) = self.transfer(id).filter(|transfer| !transfer.phase.over()) else {
            return;
        };
        transfer.phase = phase;
        transfer.note = note;
        if phase != Phase::Done {
            return;
        }
        transfer.done = transfer.total;
        let (bytes, outgoing) = (transfer.total, transfer.outgoing);
        self.bytes_moved += bytes;
        if !outgoing {
            self.files_received += files;
            self.integrity_ok = true;
        }
    }

    pub fn renew_pin(&mut self) {
        self.portal.pin = new_pin();
        self.portal.pin_until = Instant::now() + PIN_LIFE;
        self.portal.wrong_pins = 0;
    }

    pub fn busy(&self) -> bool {
        self.transfers.iter().any(|transfer| !transfer.phase.over())
    }

    pub fn view(&self) -> Value {
        let left = |until: Instant| until.saturating_duration_since(Instant::now()).as_secs();
        let portal = &self.portal;
        let mut browsers: Vec<_> = portal.browsers.values().filter(|browser| browser.online()).collect();
        browsers.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        // The PIN goes after `#`, which a browser never sends over the network or logs.
        let link = (!portal.url.is_empty()).then(|| format!("{}/#{}", portal.url, portal.pin));
        json!({
            "app": APP_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "device": self.settings.name(),
            "customName": self.settings.device_name,
            "receiving": self.settings.receive_on,
            "receiveAlways": self.settings.receive_always,
            "autostart": self.autostart,
            "startInTray": self.settings.start_in_tray,
            "closeToTray": self.settings.close_to_tray,
            "receiveLeft": self.receive_until.map(left),
            "quickshareError": self.quickshare_error,
            "folder": self.settings.folder(),
            "filesReceived": self.files_received,
            "bytesMoved": self.bytes_moved,
            "integrityOk": self.integrity_ok,
            "queue": self.queue,
            "peers": self.peers,
            "browsers": browsers.iter().map(|browser| json!({
                "id": browser.id, "name": browser.name, "kind": browser.kind,
            })).collect::<Vec<_>>(),
            "offers": self.offers,
            "transfers": self.transfers.iter().map(Transfer::view).collect::<Vec<_>>(),
            "portal": {
                "on": portal.on,
                "port": self.settings.portal_port,
                "url": portal.url,
                "error": portal.error,
                "pin": portal.pin,
                "pinLeft": left(portal.pin_until),
                "code": link.as_deref().and_then(qr_path),
            },
            "toast": { "id": self.toast.0, "text": self.toast.1 },
        })
    }
}

/// A QR code as an SVG path, one unit per module, and its width.
fn qr_path(text: &str) -> Option<Value> {
    let code = QrCode::new(text.as_bytes()).ok()?;
    let width = code.width();
    let mut path = String::new();
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            path += &format!("M{} {}h1v1h-1z", index % width, index / width);
        }
    }
    Some(json!({ "width": width, "path": path }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transfer_ends_once_and_only_complete_ones_count() {
        let (hub, _commands) = test_hub();
        let mut state = hub.read();
        let good = state.start(Transfer::new("a from Phone".into(), Kind::Phone, false, 10));
        let bad = state.start(Transfer::new("b from Phone".into(), Kind::Phone, false, 99));
        state.finish(&good, Phase::Done, None, 2);
        state.finish(&good, Phase::Failed, None, 0);
        state.finish(&bad, Phase::Cancelled, None, 5);
        assert_eq!(state.transfer(&good).unwrap().phase, Phase::Done);
        assert_eq!((state.files_received, state.bytes_moved), (2, 10));
    }

    #[test]
    fn the_window_never_learns_file_paths_or_session_cookies() {
        let (hub, _commands) = test_hub();
        let mut state = hub.read();
        state.queue.push(QueueItem {
            id: "1".into(), path: "C:\\private\\x.txt".into(), name: "x.txt".into(), size: 1,
        });
        state.portal.browsers.insert("secret-cookie".into(), Browser {
            id: "b".into(), name: "iPhone".into(), kind: Kind::Phone, seen: Instant::now(), calls: 0,
        });
        let view = state.view().to_string();
        assert!(view.contains("x.txt") && view.contains("iPhone"));
        assert!(!view.contains("private") && !view.contains("secret-cookie"));
    }

    pub fn test_hub() -> (SharedHub, mpsc::UnboundedReceiver<Command>) {
        let dir = std::env::temp_dir().join(format!("nearqshare-state-{}", new_id()));
        Hub::new(Settings::default(), dir.join("settings.json"))
    }
}
