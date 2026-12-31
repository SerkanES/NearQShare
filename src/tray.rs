//! The icon by the clock, there only while the window is hidden.
use std::sync::{Arc, Mutex};

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::settings::APP_NAME;
use crate::Ui;

const OPEN: &str = "open";
const EXIT: &str = "exit";

/// Passes clicks on the icon and its menu to the window's event loop.
pub fn listen(proxy: &EventLoopProxy<Ui>) {
    let clicks = Mutex::new(proxy.clone());
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let _ = clicks.lock().unwrap().send_event(Ui::Show);
        }
    }));
    let choices = Mutex::new(proxy.clone());
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let chosen = if event.id.as_ref() == EXIT { Ui::Close } else { Ui::Show };
        let _ = choices.lock().unwrap().send_event(chosen);
    })));
}

pub fn icon() -> anyhow::Result<TrayIcon> {
    let menu = Menu::with_items(&[
        &MenuItem::with_id(OPEN, format!("Open {APP_NAME}"), true, None),
        &MenuItem::with_id(EXIT, "Exit", true, None),
    ])?;
    Ok(TrayIconBuilder::new()
        .with_tooltip(APP_NAME)
        .with_icon(Icon::from_rgba(include_bytes!("../assets/icon-64.rgba").to_vec(), 64, 64)?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()?)
}
