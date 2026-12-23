use anyhow::{Context, Result};
use clap::Parser;
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use std::time::Duration;
use tokio::sync::mpsc;

mod app;
mod cli;
mod input;
mod process;
mod rpc;
mod state;
mod ui;
mod utils;
mod worker;

use app::{Action, App, Modal, WorkerMessage};
use cli::Cli;
use process::ProcessManager;
use state::AppStateStorage;
use utils::clean_path;
use worker::AppWorker;

#[tokio::main]
async fn main() -> Result<()> {
    // Respect RUST_LOG; default to silent so logs never corrupt the TUI screen.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off")).init();

    let cli = Cli::parse();

    // 1. Ensure the download directory exists
    if !cli.dir.exists() {
        std::fs::create_dir_all(&cli.dir)
            .with_context(|| format!("Failed to create download directory {:?}", cli.dir))?;
    }

    let canonical = std::fs::canonicalize(&cli.dir).unwrap_or_else(|_| cli.dir.clone());
    let base_dir = clean_path(&canonical);

    // 2. Load or initialize state.json
    let state = AppStateStorage::load(&base_dir)
        .with_context(|| format!("Failed to initialize app state in {:?}", base_dir))?;

    let new_untracked = state
        .scan_untracked(&base_dir)
        .context("Failed to scan .torrent directory on startup")?;

    // 3. Connect to existing aria2c daemon or spawn a managed one
    println!("Connecting to aria2c at {}...", cli.rpc_url);
    let process_mgr = ProcessManager::init(
        &cli.aria2_bin,
        &cli.rpc_url,
        cli.rpc_secret.clone(),
        &base_dir,
    )
    .await
    .context("Failed to initialize or connect to aria2c process")?;

    // 4. Set up channels between the UI and background worker
    let (action_tx, action_rx) = mpsc::channel::<Action>(100);
    let (worker_tx, worker_rx) = mpsc::channel(100);

    let worker = AppWorker::new(base_dir.clone(), process_mgr, state, action_rx, worker_tx);
    let worker_handle = tokio::spawn(worker.run());

    // 5. Enter alternate screen / raw mode with automatic panic hook via Ratatui 0.30
    let mut terminal = ratatui::init();

    let mut app = App::new(base_dir, action_tx, worker_rx);

    // Show the new-torrents prompt if untracked files were found on startup
    if !new_untracked.is_empty() {
        app.modal = Modal::NewTorrentsFound {
            torrents: new_untracked,
            selected_index: 0,
        };
    }

    // 6. Main event + render loop
    let res = run_app(&mut terminal, &mut app).await;

    // 7. Restore terminal before waiting for graceful aria2c shutdown
    ratatui::restore();

    // Closing both channels lets the worker drain pending actions and save
    // without blocking on a UI that is no longer reading messages.
    drop(app);
    tokio::time::timeout(Duration::from_secs(12), worker_handle)
        .await
        .context("Worker shutdown timed out. Changes may be unsaved")?
        .context("Worker task failed")??;

    res
}

async fn run_app(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    // Wait briefly (up to ~300ms) for the initial SyncUpdate so frame 0 does not flash an empty table
    if app.items.is_empty() {
        let _ = tokio::time::timeout(Duration::from_millis(300), async {
            while let Some(msg) = app.worker_rx.recv().await {
                let is_sync = matches!(msg, WorkerMessage::SyncUpdate { .. });
                app.apply_worker_message(msg);
                if is_sync {
                    break;
                }
            }
        })
        .await;
    }

    let mut event_stream = EventStream::new();

    while !app.should_quit {
        app.process_worker_messages();
        terminal.draw(|f| ui::render(f, app))?;

        tokio::select! {
            maybe_event = event_stream.next() => {
                match maybe_event {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        input::handle_key_event(app, key.code, key.modifiers).await;
                    }
                    Some(Ok(Event::Resize(_, _))) => {
                        // Next loop iteration redraws for the new size
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e.into()),
                    None => break,
                }
            }
            maybe_msg = app.worker_rx.recv() => {
                match maybe_msg {
                    Some(msg) => {
                        app.apply_worker_message(msg);
                        app.process_worker_messages();
                    }
                    None => break,
                }
            }
        }
    }

    Ok(())
}
