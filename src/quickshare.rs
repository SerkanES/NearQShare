//! Drives the Quick Share library: visibility, searching, offers, and transfers both ways.
//! The staging and session handling follow the headless helper of rfquickshare (GPL-3.0).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use rqs_lib::channel::{self, ChannelAction, ChannelDirection, ChannelMessage, ProgressGate};
use rqs_lib::{DeviceType, EndpointInfo, OutboundPayload, SendInfo, State as Step, Visibility, RQS};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::files;
use crate::state::{file_name, Kind, Offer, Peer, Phase, SharedHub, Transfer};

const RECEIVE_TIME: Duration = Duration::from_secs(600);

pub enum Command {
    /// Look for phones, or stop looking.
    Search(bool),
    /// Apply the visibility in the settings.
    Receive,
    /// Apply the device name in the settings.
    Rename,
    Send { peer: String },
    Answer { offer: String, accept: bool },
    Cancel { transfer: String },
    Stop(std::sync::mpsc::Sender<()>),
}

/// Files arrive in a hidden-away folder and move out when the whole transfer is complete.
struct Stage {
    folder: PathBuf,
    destination: PathBuf,
}

impl Stage {
    fn new(destination: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&destination).context("The save folder can't be opened")?;
        let folder = destination.join(format!(".quick-share-{}.partial", crate::state::new_id()));
        std::fs::create_dir(&folder).context("The save folder can't be written to")?;
        Ok(Self { folder, destination })
    }

    fn publish(&self, names: &[String]) -> Result<usize> {
        for name in names {
            // These are the names the library created, not the sender's own.
            ensure!(!name.is_empty() && !name.contains(['/', '\\', ':']), "A received file has a bad name");
            files::publish(&self.folder.join(name), &self.destination, name)
                .context("A received file could not be moved to the save folder")?;
        }
        Ok(names.len())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.folder) {
            log::warn!("could not clear {}: {error}", self.folder.display());
        }
    }
}

struct Outbound {
    peer: String,
    cancel: CancellationToken,
}

#[derive(Default)]
struct Inbound {
    /// Set once accepted.
    transfer: Option<String>,
    stage: Option<Stage>,
}

struct Engine {
    hub: SharedHub,
    core: RQS,
    send: mpsc::Sender<SendInfo>,
    discovered: broadcast::Sender<EndpointInfo>,
    found: broadcast::Receiver<EndpointInfo>,
    /// By the library's ids. A peer has at most one outgoing transfer.
    peers: HashMap<String, EndpointInfo>,
    outbound: HashMap<String, Outbound>,
    inbound: HashMap<String, Inbound>,
    searching: bool,
}

fn kind_of(device: Option<&DeviceType>) -> Kind {
    match device {
        Some(DeviceType::Tablet) => Kind::Tablet,
        Some(DeviceType::Laptop) => Kind::Computer,
        _ => Kind::Phone,
    }
}

/// `Photo.jpg`, or `3 files`.
fn label(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        many => format!("{} files", many.len()),
    }
}

impl Engine {
    fn action(&self, id: &str, action: ChannelAction) {
        let _ = self.core.message_sender.send(ChannelMessage {
            id: id.to_owned(),
            direction: ChannelDirection::FrontToLib,
            action: Some(action),
            ..Default::default()
        });
    }

    fn search(&mut self, wanted: bool) -> Result<()> {
        if wanted == self.searching {
            return Ok(());
        }
        self.core.stop_discovery();
        self.searching = false;
        self.peers.clear();
        // A new channel, so that nothing late from the last search is taken for this one.
        (self.discovered, self.found) = broadcast::channel(128);
        if wanted {
            self.core.discovery(self.discovered.clone())?;
        }
        self.searching = wanted;
        self.hub.update(|state| state.peers.clear());
        Ok(())
    }

    /// Shows or hides this PC, as the settings say.
    fn receive(&mut self) {
        let on = self.hub.update(|state| {
            let on = state.settings.receive_on;
            state.receive_until =
                (on && !state.settings.receive_always).then(|| Instant::now() + RECEIVE_TIME);
            on
        });
        if on {
            self.core.change_visibility(Visibility::Visible);
            return;
        }
        self.core.change_visibility(Visibility::Invisible);
        let waiting: Vec<String> = self.hub.update(|state| {
            state.offers.drain(..).map(|offer| offer.id).collect()
        });
        for id in waiting {
            self.inbound.remove(&id);
            self.action(&id, ChannelAction::RejectTransfer);
        }
    }

    fn device(&mut self, peer: EndpointInfo) {
        if !self.searching {
            return;
        }
        if peer.present == Some(true) {
            // Some Bluetooth gadgets look like a receiver and come out as a name such as ",".
            if peer.name.as_ref().is_some_and(|name| !name.contains(char::is_alphanumeric)) {
                return;
            }
            let shown = Peer {
                id: peer.id.clone(),
                name: peer.name.clone().unwrap_or_else(|| "Unknown device".into()),
                kind: kind_of(peer.rtype.as_ref()),
            };
            self.hub.update(|state| match state.peers.iter_mut().find(|known| known.id == shown.id) {
                Some(known) => *known = shown,
                None => state.peers.push(shown),
            });
            self.peers.insert(peer.id.clone(), peer);
            return;
        }
        // A device that left may be named by its id or only by its service name.
        self.peers.retain(|id, known| {
            *id != peer.id && (peer.fullname.is_empty() || known.fullname != peer.fullname)
        });
        let peers = &self.peers;
        self.hub.update(|state| state.peers.retain(|shown| peers.contains_key(&shown.id)));
    }

    fn send(&mut self, id: &str) -> Result<()> {
        let peer = self.peers.get(id).context("That device is no longer nearby.")?;
        ensure!(!self.outbound.values().any(|sent| sent.peer == id), "Files are already on their way to that device.");
        let queue = self.hub.read().queue.clone();
        ensure!(!queue.is_empty(), "Add files first, then pick a phone.");
        if let Some(gone) = queue.iter().find(|item| !item.path.is_file()) {
            anyhow::bail!("{} was moved or deleted. Remove it from the list and try again.", gone.name);
        }
        let ip = peer.ip.as_deref().context("That device has no address yet. Try again.")?;
        let port = peer.port.as_deref().context("That device has no address yet. Try again.")?;
        let addr = match ip {
            "ble" => format!("ble:{port}"),
            ip if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]:{port}"),
            ip => format!("{ip}:{port}"),
        };
        let name = peer.name.clone().unwrap_or_default();
        let names: Vec<String> = queue.iter().map(|item| item.name.clone()).collect();
        let mut transfer = Transfer::new(
            format!("{} to {name}", label(&names)),
            kind_of(peer.rtype.as_ref()),
            true,
            queue.iter().map(|item| item.size).sum(),
        );
        transfer.phase = Phase::Waiting;
        let cancel = transfer.cancel.clone();
        // Known to the library by the transfer, not the device: a declined attempt still reports
        // its hang-up a little later, which must not end the next attempt to the same device.
        let sent = transfer.id.clone();
        self.core.set_outbound_cancellation(&sent, Some(cancel.clone()));
        let paths = queue.iter().map(|item| item.path.to_string_lossy().into_owned()).collect();
        let request = SendInfo { id: sent.clone(), name, addr, ob: OutboundPayload::Files(paths) };
        if let Err(error) = self.send.try_send(request) {
            self.core.set_outbound_cancellation(&sent, None);
            return Err(error.into());
        }
        self.hub.update(|state| state.start(transfer));
        self.outbound.insert(sent, Outbound { peer: id.to_owned(), cancel });
        Ok(())
    }

    fn answer(&mut self, id: &str, accept: bool) -> Result<()> {
        let (offer, folder) = self.hub.update(|state| {
            let at = state.offers.iter().position(|offer| offer.id == id);
            (at.map(|at| state.offers.remove(at)), state.settings.folder())
        });
        let offer = offer.context("That request is no longer open.")?;
        if !accept {
            self.inbound.remove(id);
            self.action(id, ChannelAction::RejectTransfer);
            return Ok(());
        }
        let stage = Stage::new(folder)
            .and_then(|stage| {
                let free = crate::win::free_space(&stage.destination).unwrap_or(u64::MAX);
                ensure!(free > offer.total, "There is not enough free space in the save folder.");
                Ok(stage)
            })
            .inspect_err(|_| {
                self.inbound.remove(id);
                self.action(id, ChannelAction::RejectTransfer);
            })?;
        self.core.set_transfer_download_path(id, Some(stage.folder.clone()));
        let what = if offer.files.is_empty() { "Text".into() } else { label(&offer.files) };
        let mut transfer =
            Transfer::new(format!("{what} from {}", offer.from), offer.kind, false, offer.total);
        transfer.pin = offer.pin;
        let transfer = self.hub.update(|state| state.start(transfer));
        self.inbound.insert(id.to_owned(), Inbound { transfer: Some(transfer), stage: Some(stage) });
        self.action(id, ChannelAction::AcceptTransfer);
        Ok(())
    }

    fn cancel(&mut self, transfer: &str) {
        if let Some(outbound) = self.outbound.get(transfer) {
            outbound.cancel.cancel();
            self.action(transfer, ChannelAction::CancelTransfer);
        } else if let Some((id, _)) =
            self.inbound.iter().find(|(_, i)| i.transfer.as_deref() == Some(transfer))
        {
            self.action(id, ChannelAction::CancelTransfer);
        }
    }

    fn offer(&mut self, message: ChannelMessage) {
        let (id, meta) = (message.id, message.meta.unwrap_or_default());
        if self.inbound.contains_key(&id) || self.outbound.contains_key(&id) {
            return;
        }
        if !self.hub.read().settings.receive_on {
            return self.action(&id, ChannelAction::RejectTransfer);
        }
        self.inbound.insert(id.clone(), Inbound::default());
        let source = meta.source.as_ref();
        let offer = Offer {
            id,
            from: source.map(|source| source.name.clone()).unwrap_or_else(|| "Unknown device".into()),
            kind: kind_of(source.map(|source| &source.device_type)),
            files: meta.files.unwrap_or_default().iter().map(|name| file_name(Path::new(name))).collect(),
            text: meta.text_description,
            pin: meta.pin_code,
            total: meta.total_bytes,
        };
        self.hub.update(|state| {
            state.arrivals += 1;
            state.offers.push(offer);
        });
    }

    fn message(&mut self, message: ChannelMessage) {
        if message.direction != ChannelDirection::LibToFront {
            return;
        }
        let Some(step) = message.state.clone() else { return };
        if step == Step::WaitingForUserConsent {
            return self.offer(message);
        }
        let id = message.id;
        let meta = message.meta.unwrap_or_default();
        let outbound = self.outbound.contains_key(&id).then(|| id.clone());
        let phase = match step {
            Step::Finished => Phase::Done,
            Step::Rejected => Phase::Declined,
            Step::Cancelled => Phase::Cancelled,
            Step::Disconnected => Phase::Failed,
            _ => {
                let transfer = outbound
                    .or_else(|| self.inbound.get(&id).and_then(|inbound| inbound.transfer.clone()));
                let Some(transfer) = transfer else { return };
                return self.hub.update(|state| {
                    let Some(shown) = state.transfer(&transfer).filter(|t| !t.phase.over()) else { return };
                    if meta.pin_code.is_some() {
                        shown.pin = meta.pin_code;
                    }
                    if matches!(step, Step::SendingFiles | Step::ReceivingFiles) {
                        shown.phase = Phase::Active;
                        shown.progress(meta.ack_bytes);
                    }
                });
            }
        };
        if let Some(transfer) = outbound {
            self.outbound.remove(&id);
            self.core.set_outbound_cancellation(&id, None);
            return self.hub.update(|state| state.finish(&transfer, phase, None, 0));
        }
        let Some(inbound) = self.inbound.remove(&id) else { return };
        self.core.set_transfer_download_path(&id, None);
        let Some(transfer) = inbound.transfer else {
            // The phone gave up before anyone answered.
            return self.hub.update(|state| {
                state.offers.retain(|offer| offer.id != id);
                state.toast("The sender cancelled the transfer.");
            });
        };
        let mut result = (phase, None, 0);
        if phase == Phase::Done && meta.text_payload.is_none() {
            let names = meta.files.unwrap_or_default();
            result = match inbound.stage.as_ref().map(|stage| stage.publish(&names)) {
                Some(Ok(count)) => (Phase::Done, None, count as u64),
                Some(Err(error)) => (Phase::Failed, Some(format!("{error:#}")), 0),
                None => (Phase::Failed, None, 0),
            };
        }
        self.hub.update(|state| {
            if let Some(shown) = state.transfer(&transfer) {
                shown.text = meta.text_payload;
            }
            state.finish(&transfer, result.0, result.1, result.2);
        });
    }

    fn command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Search(wanted) => self.search(wanted)?,
            Command::Receive => self.receive(),
            Command::Rename => {
                let name = self.hub.read().settings.device_name.clone();
                self.core.set_device_name(name);
            }
            Command::Send { peer } => self.send(&peer)?,
            Command::Answer { offer, accept } => self.answer(&offer, accept)?,
            Command::Cancel { transfer } => self.cancel(&transfer),
            Command::Stop(_) => unreachable!("handled in the loop"),
        }
        Ok(())
    }
}

pub async fn run(hub: SharedHub, mut commands: mpsc::UnboundedReceiver<Command>) {
    if let Err(error) = serve(&hub, &mut commands).await {
        log::error!("Quick Share stopped: {error:#}");
        hub.update(|state| state.quickshare_error = Some(format!("{error:#}")));
        // Closing the window still waits for an answer.
        while let Some(command) = commands.recv().await {
            if let Command::Stop(done) = command {
                let _ = done.send(());
            }
        }
    }
}

async fn serve(hub: &SharedHub, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<()> {
    let mut core = RQS::new(Visibility::Invisible, None, None);
    core.set_nearby_alerts(false);
    core.set_device_name(hub.read().settings.device_name.clone());
    let mut messages = core.message_sender.subscribe();
    let mut progress = channel::subscribe_progress();
    let mut gate = ProgressGate::default();
    let (send, _) = core.run().await?;
    let (discovered, found) = broadcast::channel(128);
    let mut engine = Engine {
        hub: hub.clone(),
        core,
        send,
        discovered,
        found,
        peers: HashMap::new(),
        outbound: HashMap::new(),
        inbound: HashMap::new(),
        searching: false,
    };
    engine.receive();
    loop {
        let deadline = hub.read().receive_until;
        tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(Command::Stop(done)) => {
                    engine.core.stop().await;
                    let _ = done.send(());
                    return Ok(());
                }
                Some(command) => if let Err(error) = engine.command(command) {
                    hub.toast(format!("{error:#}"));
                },
            },
            message = messages.recv() => match message {
                Ok(message) => {
                    gate.saw_state(&message);
                    engine.message(message);
                }
                Err(broadcast::error::RecvError::Lagged(count)) => log::error!("missed {count} transfer updates"),
                Err(error) => return Err(error.into()),
            },
            Ok(()) = progress.changed() => {
                let fresh = gate.fresh(&progress.borrow_and_update());
                for message in fresh {
                    engine.message(message);
                }
            },
            peer = engine.found.recv() => match peer {
                Ok(peer) => engine.device(peer),
                Err(error) => log::warn!("missed discovery updates: {error}"),
            },
            () = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                hub.update(|state| state.settings.receive_on = false);
                engine.receive();
            }
        }
    }
    engine.core.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use crate::state::Hub;

    #[test]
    fn received_files_appear_only_when_complete_and_replace_nothing() {
        let dir = files::test_dir();
        std::fs::write(dir.join("Foto.jpg"), b"mine").unwrap();
        let stage = Stage::new(dir.clone()).unwrap();
        std::fs::write(stage.folder.join("Foto.jpg"), b"new").unwrap();
        std::fs::write(stage.folder.join("half.mov"), b"ha").unwrap();
        assert!(stage.publish(&["..\\x".into()]).is_err());
        assert_eq!(stage.publish(&["Foto.jpg".into()]).unwrap(), 1);
        drop(stage);
        assert_eq!(std::fs::read(dir.join("Foto.jpg")).unwrap(), b"mine");
        assert_eq!(std::fs::read(dir.join("Foto (2).jpg")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The real protocol over a real socket: this PC sends to itself. Needs the network, so it is
    /// run by hand: `cargo test -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "opens a network listener"]
    async fn sends_accepts_declines_and_cancels() {
        let dir = files::test_dir();
        let source = dir.join("kaynak dosya.bin");
        let bytes: Vec<u8> = (0..3_000_000u32).map(|n| (n * 7 / 5) as u8).collect();
        std::fs::write(&source, &bytes).unwrap();
        let settings = Settings { chosen_folder: Some(dir.join("saved")), ..Default::default() };
        let (hub, mut commands) = Hub::new(settings, dir.join("settings.json"));
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut core = RQS::new(Visibility::Invisible, Some(port.into()), None);
        core.set_nearby_alerts(false);
        let mut messages = core.message_sender.subscribe();
        let (send, _) = core.run().await.unwrap();
        let (discovered, found) = broadcast::channel(8);
        let mut engine = Engine {
            hub: hub.clone(), core, send, discovered, found,
            peers: HashMap::new(), outbound: HashMap::new(), inbound: HashMap::new(), searching: true,
        };
        engine.device(EndpointInfo {
            id: "me".into(), name: Some("Loopback".into()), present: Some(true),
            ip: Some("127.0.0.1".into()), port: Some(port.to_string()), ..Default::default()
        });
        hub.add_files(vec![source]);
        while commands.try_recv().is_ok() {}

        for (step, expected) in [("accept", Phase::Done), ("decline", Phase::Declined), ("cancel", Phase::Cancelled), ("other folder", Phase::Done)] {
            if step == "other folder" {
                // Receiving stays on; the next transfer goes to the new folder.
                hub.update(|state| state.settings.chosen_folder = Some(dir.join("other")));
            }
            engine.send("me").unwrap();
            assert!(engine.send("me").is_err(), "one transfer per device");
            tokio::time::timeout(Duration::from_secs(30), async {
                while !engine.outbound.is_empty() || !engine.inbound.is_empty() {
                    engine.message(messages.recv().await.unwrap());
                    let offer = hub.read().offers.first().cloned();
                    if let Some(offer) = offer {
                        assert_eq!(offer.files, ["kaynak dosya.bin"]);
                        assert_eq!(offer.pin.as_deref().map(str::len), Some(4));
                        match step {
                            "cancel" => {
                                let sent = hub.read().transfers[0].id.clone();
                                engine.cancel(&sent);
                                hub.update(|state| state.offers.clear());
                            }
                            _ => engine.answer(&offer.id, step != "decline").unwrap(),
                        }
                    }
                }
            }).await.unwrap_or_else(|_| panic!("{step} timed out"));
            let state = hub.read();
            let sent = state.transfers.iter().find(|transfer| transfer.outgoing).unwrap();
            assert_eq!(sent.phase, expected, "after {step}");
        }
        assert_eq!(std::fs::read(dir.join("saved/kaynak dosya.bin")).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.join("saved")).unwrap().count(), 1);
        assert_eq!(hub.read().files_received, 2);
        assert_eq!(std::fs::read(dir.join("other/kaynak dosya.bin")).unwrap(), bytes);
        engine.device(EndpointInfo { id: "junk".into(), name: Some(",".into()), present: Some(true), ..Default::default() });
        assert_eq!(hub.read().peers.len(), 1);
        engine.core.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
