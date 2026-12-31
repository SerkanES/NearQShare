#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod files;
mod handoff;
mod portal;
mod quickshare;
mod settings;
mod state;
mod tray;
mod win;

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use tao::dpi::{LogicalSize, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, Theme, UserAttentionType, Window, WindowBuilder};
use wry::http::Response;
use wry::{DragDropEvent, WebContext, WebViewBuilder};

use quickshare::Command;
use settings::{Settings, APP_NAME};
use state::{Hub, SharedHub};

pub const INTER_LATIN: &[u8] = include_bytes!("../ui/inter-latin.woff2");
pub const INTER_LATIN_EXT: &[u8] = include_bytes!("../ui/inter-latin-ext.woff2");

/// Also the size at the start.
const SMALLEST: LogicalSize<f64> = LogicalSize::new(1060.0, 700.0);

enum Ui {
    /// A new snapshot, whether someone is waiting for an answer, and how often files have begun to come in.
    Redraw(String, bool, u32),
    Dropping(bool),
    PickFiles,
    PickFolder,
    /// To the system tray, and back.
    Hide,
    Show,
    Close,
    Quit,
}

/// What the page asks for.
#[derive(Deserialize)]
#[serde(default)]
struct Request {
    cmd: String,
    id: String,
    on: bool,
    text: String,
    port: u16,
}

impl Default for Request {
    fn default() -> Self {
        Self { cmd: String::new(), id: String::new(), on: false, text: String::new(), port: 0 }
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("NEARQSHARE_LOG")
                .unwrap_or_else(|_| "warn,mdns_sd=off".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let dropped = handoff::arguments();
    let by_windows = std::env::args_os().any(|argument| argument == autostart::FLAG);
    if !win::first_instance() {
        if by_windows {
            return;
        }
        // Also without files, for a window hidden in the system tray to come back.
        if let Err(error) = handoff::give(&dropped) {
            if !dropped.is_empty() {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title(APP_NAME)
                    .set_description(format!("The files could not be passed to the open window.\n{error}"))
                    .show();
            }
        }
        win::show_window(APP_NAME);
        return;
    }
    if let Err(error) = run(dropped, by_windows) {
        log::error!("{error:#}");
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(APP_NAME)
            .set_description(format!(
                "{APP_NAME} could not open its window. It needs the Microsoft Edge WebView2 Runtime.\n\n{error:#}"
            ))
            .show();
    }
}

fn run(dropped: Vec<PathBuf>, by_windows: bool) -> anyhow::Result<()> {
    let data = Settings::dir();
    let file = data.join("settings.json");
    let (hub, commands) = Hub::new(Settings::load(&file), file);
    autostart::follow();
    let to_tray = hub.update(|state| {
        state.autostart = autostart::on();
        by_windows && state.settings.start_in_tray
    });
    let events: EventLoop<Ui> = EventLoopBuilder::with_user_event().build();
    let proxy = events.create_proxy();

    let window = WindowBuilder::new()
        .with_title(APP_NAME)
        .with_theme(Some(Theme::Dark))
        .with_background_color((7, 8, 11, 255))
        .with_window_icon(icon())
        .with_inner_size(first_size(&events))
        .with_min_inner_size(SMALLEST)
        .with_visible(!to_tray)
        .build(&events)?;

    // The browser engine keeps its files here instead of beside the program.
    let mut context = WebContext::new(Some(win::browser_dir(&data).join("webview")));
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_background_color((7, 8, 11, 255))
        .with_custom_protocol("nearqshare".into(), |_, request| {
            let (kind, bytes): (_, &'static [u8]) = match request.uri().path() {
                "/" => ("text/html; charset=utf-8", include_bytes!("../ui/index.html")),
                "/inter-latin.woff2" => ("font/woff2", INTER_LATIN),
                "/inter-latin-ext.woff2" => ("font/woff2", INTER_LATIN_EXT),
                _ => return Response::builder().status(404).body(Cow::Borrowed(&[][..])).unwrap(),
            };
            Response::builder().header("Content-Type", kind).body(Cow::Borrowed(bytes)).unwrap()
        })
        .with_navigation_handler(|url| url.starts_with("http://nearqshare.localhost") || url.starts_with("nearqshare:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler({
            let (hub, proxy) = (hub.clone(), proxy.clone());
            move |message| match serde_json::from_str::<Request>(message.body()) {
                Ok(request) => handle(&hub, &proxy, request),
                Err(error) => log::error!("bad request from the page: {error}"),
            }
        })
        .with_drag_drop_handler({
            let (hub, proxy) = (hub.clone(), proxy.clone());
            move |event| {
                match event {
                    DragDropEvent::Enter { .. } => drop(proxy.send_event(Ui::Dropping(true))),
                    DragDropEvent::Leave => drop(proxy.send_event(Ui::Dropping(false))),
                    DragDropEvent::Drop { paths, .. } => {
                        let _ = proxy.send_event(Ui::Dropping(false));
                        let hub = hub.clone();
                        std::thread::spawn(move || hub.add_files(paths));
                    }
                    _ => {}
                }
                true
            }
        })
        .with_url("nearqshare://localhost/")
        .build(&window)?;

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.spawn(quickshare::run(hub.clone(), commands));
    runtime.spawn(portal::run(hub.clone()));
    tray::listen(&proxy);
    runtime.spawn(handoff::listen(hub.clone(), {
        let proxy = proxy.clone();
        move || drop(proxy.send_event(Ui::Show))
    }));
    runtime.spawn(redraw(hub.clone(), proxy.clone()));
    if !dropped.is_empty() {
        hub.add_files(dropped);
    }

    let mut runtime = Some(runtime);
    let mut asked = false;
    let mut seen = 0;
    // Some while the window is hidden.
    let mut hidden = to_tray.then(tray::icon).and_then(|icon| icon.ok());
    if to_tray && hidden.is_none() {
        win::show(&window, true);
    }
    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        // Owned by the loop, which never returns.
        let _ = &context;
        match event {
            Event::UserEvent(Ui::Redraw(snapshot, wanted, arrivals)) => {
                let _ = view.evaluate_script(&format!("window.nw?.state({snapshot})"));
                if wanted && !asked {
                    window.request_user_attention(Some(UserAttentionType::Critical));
                }
                asked = wanted;
                // Comes up over the other windows but leaves the keyboard with them, or a key
                // meant for another program could accept the files.
                if arrivals != seen && hidden.take().is_some() {
                    win::show(&window, false);
                }
                seen = arrivals;
            }
            Event::UserEvent(Ui::Hide) if hidden.is_none() => match tray::icon() {
                Ok(icon) => {
                    hidden = Some(icon);
                    win::hide(&window);
                }
                Err(error) => hub.toast(format!("The system tray can't be used: {error}")),
            },
            Event::UserEvent(Ui::Show) => {
                if hidden.take().is_some() {
                    win::show(&window, true);
                }
            }
            // Exit in the icon's menu still ends the program.
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } if hub.read().settings.close_to_tray => {
                let _ = proxy.send_event(Ui::Hide);
            }
            Event::UserEvent(Ui::Dropping(on)) => {
                let _ = view.evaluate_script(&format!("window.nw?.dropping({on})"));
            }
            Event::UserEvent(Ui::PickFiles) => pick(&window, &hub, false),
            Event::UserEvent(Ui::PickFolder) => pick(&window, &hub, true),
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } | Event::UserEvent(Ui::Close) => {
                if hub.read().busy() {
                    if hidden.take().is_some() {
                        win::show(&window, true);
                    }
                    confirm_close(&window, proxy.clone());
                } else {
                    let _ = proxy.send_event(Ui::Quit);
                }
            }
            Event::UserEvent(Ui::Quit) => {
                hidden = None;
                win::hide(&window);
                // Tells phones that this PC is gone, rather than leaving it in their lists.
                let (done, stopped) = std::sync::mpsc::channel();
                hub.command(Command::Stop(done));
                let _ = stopped.recv_timeout(Duration::from_secs(3));
                if let Some(runtime) = runtime.take() {
                    runtime.shutdown_timeout(Duration::from_millis(500));
                }
                *flow = ControlFlow::Exit;
            }
            _ => {}
        }
    })
}

/// The smallest size, or as much of it as the screen has room for.
fn first_size(events: &EventLoop<Ui>) -> PhysicalSize<u32> {
    let (scale, screen) = events
        .primary_monitor()
        .map_or((1.0, PhysicalSize::new(1920, 1080)), |monitor| (monitor.scale_factor(), monitor.size()));
    let wanted: PhysicalSize<f64> = SMALLEST.to_physical(scale);
    PhysicalSize::new(
        wanted.width.min(screen.width as f64 * 0.94) as u32,
        wanted.height.min(screen.height as f64 * 0.86) as u32,
    )
}

fn icon() -> Option<Icon> {
    // 64 by 64 pixels, four bytes each, made together with the .ico file.
    Icon::from_rgba(include_bytes!("../assets/icon-64.rgba").to_vec(), 64, 64).ok()
}

/// Sends the window a snapshot after changes, at most twelve times a second.
async fn redraw(hub: SharedHub, proxy: EventLoopProxy<Ui>) {
    loop {
        hub.changed.notified().await;
        let (snapshot, waiting, arrivals) = {
            let state = hub.read();
            (state.view().to_string(), !state.offers.is_empty(), state.arrivals)
        };
        if proxy.send_event(Ui::Redraw(snapshot, waiting, arrivals)).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

/// Dialogs run on their own thread, so transfers and the window go on underneath.
fn pick(window: &Window, hub: &SharedHub, folder: bool) {
    let dialog = rfd::FileDialog::new().set_parent(window);
    let hub = hub.clone();
    std::thread::spawn(move || {
        if !folder {
            if let Some(paths) = dialog.set_title("Add files to send").pick_files() {
                hub.add_files(paths);
            }
            return;
        }
        let now = hub.read().settings.folder();
        let dialog = if now.is_dir() { dialog.set_directory(&now) } else { dialog };
        if let Some(path) = dialog.set_title("Choose where received files go").pick_folder() {
            hub.update(|state| state.settings.chosen_folder = Some(path));
        }
    });
}

fn confirm_close(window: &Window, proxy: EventLoopProxy<Ui>) {
    let dialog = rfd::MessageDialog::new()
        .set_parent(window)
        .set_level(rfd::MessageLevel::Warning)
        .set_title(APP_NAME)
        .set_description("A transfer is still running. Close and stop it?")
        .set_buttons(rfd::MessageButtons::YesNo);
    std::thread::spawn(move || {
        if dialog.show() == rfd::MessageDialogResult::Yes {
            let _ = proxy.send_event(Ui::Quit);
        }
    });
}

fn handle(hub: &SharedHub, proxy: &EventLoopProxy<Ui>, request: Request) {
    let Request { cmd, id, on, text, port } = request;
    match cmd.as_str() {
        "ready" => hub.changed.notify_one(),
        "hide" => drop(proxy.send_event(Ui::Hide)),
        "add" => drop(proxy.send_event(Ui::PickFiles)),
        "changeFolder" => drop(proxy.send_event(Ui::PickFolder)),
        "openFolder" => {
            let folder = hub.read().settings.folder();
            match std::fs::create_dir_all(&folder) {
                Ok(()) => win::open_folder(&folder),
                Err(error) => hub.toast(format!("The save folder can't be opened: {error}")),
            }
        }
        "remove" => {
            hub.update(|state| state.queue.retain(|item| item.id != id));
            hub.refresh_search();
        }
        "clear" => {
            hub.update(|state| state.queue.clear());
            hub.refresh_search();
        }
        "send" => hub.command(Command::Send { peer: id }),
        "call" => hub.update(|state| {
            if state.queue.is_empty() {
                return state.toast("Add files first, then pick a phone.");
            }
            if let Some(browser) = state.portal.browsers.values_mut().find(|browser| browser.id == id) {
                browser.calls += 1;
                let name = browser.name.clone();
                state.toast(format!("The files are ready to download on the {name}."));
            }
        }),
        "disconnect" => hub.update(|state| state.portal.browsers.retain(|_, browser| browser.id != id)),
        "receive" => {
            hub.update(|state| state.settings.receive_on = on);
            hub.command(Command::Receive);
        }
        "always" => {
            hub.update(|state| state.settings.receive_always = on);
            hub.command(Command::Receive);
        }
        "autostart" => {
            let result = autostart::set(on);
            hub.update(|state| {
                state.autostart = autostart::on();
                if let Err(error) = result {
                    state.toast(format!("Start with Windows can't be changed: {error}"));
                }
            });
        }
        "startInTray" => hub.update(|state| state.settings.start_in_tray = on),
        "closeToTray" => hub.update(|state| state.settings.close_to_tray = on),
        "shortcut" => {
            let made = std::env::current_exe()
                .map_err(anyhow::Error::from)
                .and_then(|exe| win::create_shortcut(&exe, &win::desktop_dir(), APP_NAME, settings::OLD_NAME));
            match made {
                Ok(()) => hub.toast(format!("The {APP_NAME} shortcut is on the desktop.")),
                Err(error) => hub.toast(format!("The shortcut can't be created: {error}")),
            }
        }
        "answer" => hub.command(Command::Answer { offer: id, accept: on }),
        "newPin" => hub.update(|state| state.renew_pin()),
        "copyUrl" => {
            let url = hub.read().portal.url.clone();
            copy(hub, url, "Address copied.");
        }
        "copyText" => {
            let text = hub.update(|state| state.transfer(&id).and_then(|transfer| transfer.text.clone()));
            copy(hub, text.unwrap_or_default(), "Text copied.");
        }
        "dismiss" => {
            let running = hub.update(|state| {
                let transfer = state.transfer(&id)?;
                if transfer.phase.over() {
                    state.transfers.retain(|transfer| transfer.id != id);
                    return None;
                }
                transfer.cancel.cancel();
                Some(())
            });
            if running.is_some() {
                hub.command(Command::Cancel { transfer: id });
            }
        }
        "clearFinished" => hub.update(|state| state.transfers.retain(|transfer| !transfer.phase.over())),
        "name" => {
            let name = text.trim();
            hub.update(|state| {
                state.settings.device_name = (!name.is_empty()).then(|| rqs_lib::truncate_device_name(name));
            });
            hub.command(Command::Rename);
        }
        "portal" | "port" => {
            let config = hub.update(|state| {
                if cmd == "portal" {
                    state.settings.portal_on = on;
                } else if port >= 1024 {
                    state.settings.portal_port = port;
                }
                (state.settings.portal_on, state.settings.portal_port)
            });
            hub.portal_config.send_if_modified(|now| std::mem::replace(now, config) != config);
        }
        other => log::error!("unknown request {other:?}"),
    }
}

fn copy(hub: &SharedHub, text: String, done: &str) {
    match win::set_clipboard(&text) {
        Ok(()) => hub.toast(done),
        Err(error) => hub.toast(format!("Could not copy: {error}")),
    }
}
