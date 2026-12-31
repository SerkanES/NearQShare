//! Files dropped on the program's icon while it is already running go to the open window.
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{ensure, Result};
use tokio::io::AsyncReadExt;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

use crate::state::SharedHub;

const LIMIT: u64 = 8 << 20;

fn pipe_name() -> String {
    format!(r"\\.\pipe\{}", crate::win::instance_name())
}

/// The files this program was started with. Windows passes dropped files as arguments.
pub fn arguments() -> Vec<PathBuf> {
    std::env::args_os()
        .skip(1)
        .filter(|argument| argument != crate::autostart::FLAG)
        .filter_map(|path| std::path::absolute(path).ok())
        .collect()
}

pub fn give(paths: &[PathBuf]) -> Result<()> {
    let message = serde_json::to_vec(paths)?;
    ensure!(message.len() as u64 <= LIMIT, "too many files at once");
    // The first copy may still be starting up.
    for attempt in 0.. {
        match std::fs::OpenOptions::new().write(true).open(pipe_name()) {
            Ok(mut pipe) => {
                pipe.write_all(&message)?;
                pipe.flush()?;
                break;
            }
            Err(error) if attempt == 50 => return Err(error.into()),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    Ok(())
}

/// Windows lets only this user write to the pipe, and only from this PC.
/// `show` is called for every start of another copy.
pub async fn listen(hub: SharedHub, show: impl Fn() + Clone + Send + 'static) {
    let mut next = match open(true) {
        Ok(pipe) => pipe,
        Err(error) => return log::error!("files dropped on the icon can't be passed on: {error}"),
    };
    loop {
        if let Err(error) = next.connect().await {
            log::warn!("icon drop: {error}");
        }
        let pipe = match open(false) {
            Ok(pipe) => std::mem::replace(&mut next, pipe),
            Err(error) => return log::error!("icon drop: {error}"),
        };
        let (hub, show) = (hub.clone(), show.clone());
        tokio::spawn(async move {
            let mut message = Vec::new();
            // The sender closing its end arrives as a broken pipe, after everything was read.
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                pipe.take(LIMIT).read_to_end(&mut message),
            )
            .await;
            match serde_json::from_slice::<Vec<PathBuf>>(&message) {
                Ok(paths) => {
                    show();
                    if !paths.is_empty() {
                        hub.add_files(paths);
                    }
                }
                Err(error) => log::warn!("icon drop: {error}"),
            }
        });
    }
}

fn open(first: bool) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new()
        .access_outbound(false)
        .first_pipe_instance(first)
        .create(pipe_name())
}
