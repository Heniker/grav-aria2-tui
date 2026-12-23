mod deletion;
mod downloads;
mod options;
mod sync;

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender};

use crate::app::{Action, WorkerMessage};
use crate::process::ProcessManager;
use crate::state::AppStateStorage;

pub struct AppWorker {
    base_dir: PathBuf,
    process_mgr: ProcessManager,
    state: AppStateStorage,
    last_saved_state: AppStateStorage,
    /// Pending tags keyed by GID or info-hash, waiting for metadata resolution.
    pending_magnet_tags: HashMap<String, Vec<String>>,
    action_rx: Receiver<Action>,
    worker_tx: Sender<WorkerMessage>,
}

impl AppWorker {
    pub fn new(
        base_dir: PathBuf,
        process_mgr: ProcessManager,
        state: AppStateStorage,
        action_rx: Receiver<Action>,
        worker_tx: Sender<WorkerMessage>,
    ) -> Self {
        let last_saved_state = state.clone();
        Self {
            base_dir,
            process_mgr,
            state,
            last_saved_state,
            pending_magnet_tags: HashMap::new(),
            action_rx,
            worker_tx,
        }
    }

    pub async fn run(mut self) -> Result<()> {
        if self.process_mgr.is_managed() {
            if let Err(e) = self.apply_global_limits_to_aria2().await {
                self.show_error("Could not apply saved limits", &e).await;
            }
        }

        // The first tick fires immediately.
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut save_failed = false;
        let mut sync_failed = false;
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                action = self.action_rx.recv() => {
                    let Some(action) = action else { break };
                    if let Err(e) = self.handle_action(action).await {
                        self.show_error("Action failed", &e).await;
                    }
                }
            }
            // Retry transient failures without opening a fresh dialog every tick.
            match self.sync_aria2_and_state().await {
                Ok(()) => sync_failed = false,
                Err(e) if !sync_failed => {
                    self.show_error("Sync failed", &e).await;
                    sync_failed = true;
                }
                Err(_) => {}
            }
            match self.save_state_if_dirty() {
                Ok(()) => save_failed = false,
                Err(e) if !save_failed => {
                    self.show_error("Unsaved changes · retrying", &e).await;
                    save_failed = true;
                }
                Err(_) => {}
            }
        }

        let saved = self.save_state_if_dirty();
        self.process_mgr.shutdown().await;
        saved
    }

    fn save_state_if_dirty(&mut self) -> Result<()> {
        if self.state != self.last_saved_state {
            self.state.save(&self.base_dir)?;
            self.last_saved_state.clone_from(&self.state);
        }
        Ok(())
    }

    async fn show_error(&self, title: &str, err: &anyhow::Error) {
        let _ = self
            .worker_tx
            .send(WorkerMessage::ShowMessage {
                title: title.into(),
                message: format!("{err:#}"),
                is_error: true,
            })
            .await;
    }

    async fn handle_action(&mut self, action: Action) -> Result<()> {
        match action {
            Action::ToggleStartPause(hash) => self.toggle_start_pause(&hash).await?,
            Action::BatchStart(hashes) => self.batch_start(hashes).await?,
            Action::BatchPause(hashes) => self.batch_pause(hashes).await?,
            Action::VerifyRecheck(hash) => self.verify_recheck(&hash).await?,
            Action::AddTorrentPath { path, tags } => self.add_torrent_path(&path, tags).await?,
            Action::AddTorrentMagnet { magnet, tags } => {
                self.add_torrent_magnet(&magnet, tags).await?
            }
            Action::FetchFilesForSelection(hash) => self.fetch_files_for_selection(&hash).await?,
            Action::ApplyFileSelection {
                info_hash,
                selected_indices,
            } => {
                self.apply_file_selection(&info_hash, &selected_indices)
                    .await?;
            }
            Action::UpdateTags { info_hash, tags } => {
                self.state
                    .torrents
                    .get_mut(&info_hash)
                    .context("Waiting for torrent metadata")?
                    .tags = tags;
            }
            Action::UpdateTorrentOptions {
                info_hash,
                max_dl,
                max_ul,
                ratio,
                time,
            } => {
                self.update_torrent_options(&info_hash, max_dl, max_ul, ratio, time)
                    .await?;
            }
            Action::UpdateGlobalOptions {
                max_dl,
                max_ul,
                ratio,
                time,
            } => {
                self.update_global_options(max_dl, max_ul, ratio, time)
                    .await?;
            }
            Action::DeleteTorrent {
                info_hash,
                delete_files,
            } => {
                self.delete_torrent(&info_hash, delete_files)
                    .await
                    .context("Could not remove torrent")?;
            }
            Action::ImportUntrackedTorrents {
                torrents,
                start_download,
            } => {
                self.import_torrents(torrents, start_download).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
