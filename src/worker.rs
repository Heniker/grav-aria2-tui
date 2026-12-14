use base64::Engine;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender};

use crate::app::{Action, FileSelectionItem, TorrentItem, TorrentStatus, WorkerMessage};
use crate::process::ProcessManager;
use crate::rpc::DownloadStatus;
use crate::state::{
    archive_torrent_file, detect_and_move_saved_metadata, parse_torrent_info, safe_payload_path,
    AppStateStorage, TorrentMetadata,
};
use crate::utils::{clean_path, clean_path_str, extract_hash_from_magnet, strip_quotes};

// ---------------------------------------------------------------------------
// AppWorker – runs in a background tokio task
// ---------------------------------------------------------------------------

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

    pub async fn run(mut self) {
        // Apply persisted global limits/seed defaults when managing our own aria2c daemon
        if self.process_mgr.is_managed() {
            self.apply_global_limits_to_aria2().await;
        }

        let mut interval = tokio::time::interval(Duration::from_millis(1000));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    self.sync_aria2_and_state().await;
                }
                action = self.action_rx.recv() => {
                    match action {
                        Some(Action::Quit) | None => {
                            self.save_state_if_dirty();
                            self.process_mgr.shutdown().await;
                            break;
                        }
                        Some(act) => {
                            self.handle_action(act).await;
                        }
                    }
                }
            }
        }
    }

    fn save_state_if_dirty(&mut self) {
        if self.state != self.last_saved_state {
            match self.state.save(&self.base_dir) {
                Ok(()) => self.last_saved_state = self.state.clone(),
                Err(e) => log::warn!("Failed to save state.json: {}", e),
            }
        }
    }

    async fn show_message(
        &self,
        title: impl Into<String>,
        message: impl Into<String>,
        is_error: bool,
    ) {
        let _ = self
            .worker_tx
            .send(WorkerMessage::ShowMessage {
                title: title.into(),
                message: message.into(),
                is_error,
            })
            .await;
    }

    async fn apply_global_limits_to_aria2(&self) {
        let g = &self.state.global_limits;
        let opts = build_global_options_json(
            &g.max_overall_download_limit,
            &g.max_overall_upload_limit,
            &g.default_seed_ratio,
            &g.default_seed_time,
        );
        if let Err(e) = self.process_mgr.client.change_global_option(opts).await {
            log::warn!("Failed to apply saved global options to aria2c: {}", e);
        }
    }

    // -----------------------------------------------------------------------
    // Action dispatch
    // -----------------------------------------------------------------------

    async fn handle_action(&mut self, action: Action) {
        match action {
            Action::Refresh => {
                self.sync_aria2_and_state().await;
            }
            Action::ToggleStartPause(info_hash) => {
                self.toggle_start_pause(&info_hash).await;
                self.sync_aria2_and_state().await;
            }
            Action::BatchStart(hashes) => {
                self.batch_start(hashes).await;
                self.sync_aria2_and_state().await;
            }
            Action::BatchPause(hashes) => {
                self.batch_pause(hashes).await;
                self.sync_aria2_and_state().await;
            }
            Action::VerifyRecheck(info_hash) => {
                self.verify_recheck(&info_hash).await;
                self.sync_aria2_and_state().await;
            }
            Action::AddTorrentPath { path, tags } => {
                self.add_torrent_path(&path, tags).await;
                self.sync_aria2_and_state().await;
            }
            Action::AddTorrentMagnet { magnet, tags } => {
                self.add_torrent_magnet(&magnet, tags).await;
                self.sync_aria2_and_state().await;
            }
            Action::FetchFilesForSelection(info_hash) => {
                self.fetch_files_for_selection(&info_hash).await;
            }
            Action::ApplyFileSelection {
                info_hash,
                selected_indices,
            } => {
                self.apply_file_selection(&info_hash, &selected_indices)
                    .await;
                self.sync_aria2_and_state().await;
            }
            Action::UpdateTags { info_hash, tags } => {
                if let Some(entry) = self.state.torrents.get_mut(&info_hash.to_lowercase()) {
                    entry.tags = tags;
                    self.save_state_if_dirty();
                }
                self.sync_aria2_and_state().await;
            }
            Action::UpdateTorrentOptions {
                info_hash,
                max_dl,
                max_ul,
                ratio,
                time,
            } => {
                self.update_torrent_options(&info_hash, max_dl, max_ul, ratio, time)
                    .await;
                self.sync_aria2_and_state().await;
            }
            Action::UpdateGlobalOptions {
                max_dl,
                max_ul,
                ratio,
                time,
            } => {
                self.update_global_options(max_dl, max_ul, ratio, time)
                    .await;
                self.sync_aria2_and_state().await;
            }
            Action::DeleteTorrent {
                info_hash,
                delete_files,
            } => {
                self.delete_torrent(&info_hash, delete_files).await;
                self.sync_aria2_and_state().await;
            }
            Action::ImportUntrackedTorrents {
                torrents,
                start_download,
            } => {
                let global = self.state.global_limits.clone();
                for candidate in torrents {
                    let key = candidate.info_hash.to_lowercase();
                    if let Err(e) = archive_torrent_file(&candidate.file_path, &self.base_dir, &key)
                    {
                        self.show_message(
                            "Import Failed",
                            format!("Could not archive '{}': {}", candidate.name, e),
                            true,
                        )
                        .await;
                        continue;
                    }
                    self.state.torrents.entry(key.clone()).or_insert_with(|| {
                        TorrentMetadata::new(
                            key.clone(),
                            candidate.name.clone(),
                            Vec::new(),
                            &global,
                        )
                    });
                    if start_download {
                        self.start_or_resume(&key, false).await;
                    }
                }
                self.save_state_if_dirty();
                self.sync_aria2_and_state().await;
            }
            Action::Quit => {}
        }
    }

    // -----------------------------------------------------------------------
    // Core sync: pull all downloads from aria2, merge with state, push update
    // -----------------------------------------------------------------------

    async fn sync_aria2_and_state(&mut self) {
        let (active_res, waiting_res, stopped_res, stat_res, opts_res) = tokio::join!(
            self.process_mgr.client.tell_active(),
            self.process_mgr.client.tell_waiting(0, 1000),
            self.process_mgr.client.tell_stopped(0, 1000),
            self.process_mgr.client.get_global_stat(),
            self.process_mgr.client.get_global_option(),
        );

        let rpc_connected = active_res.is_ok() && stat_res.is_ok();

        let active = active_res.unwrap_or_default();
        let waiting = waiting_res.unwrap_or_default();
        let stopped = stopped_res.unwrap_or_default();
        let global_stat = stat_res.unwrap_or_default();
        let global_opts = opts_res.unwrap_or_default();

        let global_dl_limit = global_opts
            .get("max-overall-download-limit")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.state.global_limits.max_overall_download_limit.clone());
        let global_ul_limit = global_opts
            .get("max-overall-upload-limit")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.state.global_limits.max_overall_upload_limit.clone());

        let mut live_by_hash: HashMap<String, DownloadStatus> = HashMap::new();
        let mut magnet_fetching: Vec<DownloadStatus> = Vec::new();

        // Priority order: stopped (lowest) -> waiting -> active (highest).
        // Evaluating active last ensures live speeds overwrite any stale stopped entries.
        let all_downloads = stopped.into_iter().chain(waiting).chain(active);

        for d in all_downloads {
            let is_metadata = d.info_hash.is_none()
                || d.bittorrent.as_ref().is_none_or(|bt| bt.info.is_none())
                || d.followed_by.as_ref().is_some_and(|f| !f.is_empty());

            if is_metadata {
                magnet_fetching.push(d);
            } else if let Some(ref hash) = d.info_hash {
                let h = hash.to_lowercase();
                // Move any aria2-saved <hash>.torrent into our .torrent/ folder
                if let Some(name) = detect_and_move_saved_metadata(&self.base_dir, &h)
                    .and_then(|dest| std::fs::read(&dest).ok())
                    .and_then(|bytes| parse_torrent_info(&bytes))
                    .map(|(_, name)| name)
                {
                    if let Some(entry) = self.state.torrents.get_mut(&h) {
                        if entry.name.is_empty()
                            || entry.name == h
                            || entry.name.starts_with("[Magnet]")
                        {
                            entry.name = name;
                        }
                    }
                }
                live_by_hash.insert(h, d);
            }
        }

        // Handle followedBy metadata downloads (magnet -> real torrent transition)
        let global = self.state.global_limits.clone();
        for m in &magnet_fetching {
            let Some(ref followed) = m.followed_by else {
                continue;
            };
            for next_gid in followed {
                let Ok(next_stat) = self.process_mgr.client.tell_status(next_gid).await else {
                    continue;
                };
                let Some(ref hash) = next_stat.info_hash else {
                    continue;
                };
                let h = hash.to_lowercase();
                let _ = detect_and_move_saved_metadata(&self.base_dir, &h);

                // Remove both GID and hash keys so pending_magnet_tags never leaks
                let tags_by_gid = self.pending_magnet_tags.remove(&m.gid);
                let tags_by_hash = self.pending_magnet_tags.remove(&h);
                let tags = tags_by_gid.or(tags_by_hash).unwrap_or_default();

                let real_name = next_stat
                    .bittorrent
                    .as_ref()
                    .and_then(|bt| bt.info.as_ref())
                    .and_then(|i| i.name.clone());

                let is_new = !self.state.torrents.contains_key(&h);
                let entry = self.state.torrents.entry(h.clone()).or_insert_with(|| {
                    let mut meta = TorrentMetadata::new(
                        h.clone(),
                        real_name.clone().unwrap_or_else(|| h.clone()),
                        tags,
                        &global,
                    );
                    meta.awaiting_file_selection = true;
                    meta
                });

                if let Some(rn) = real_name {
                    if entry.name.is_empty()
                        || entry.name == h
                        || entry.name.starts_with("[Magnet]")
                    {
                        entry.name = rn;
                    }
                }

                let should_prompt_files = is_new || entry.awaiting_file_selection;
                if should_prompt_files {
                    entry.awaiting_file_selection = true;
                    if let Ok(files) = self.process_mgr.client.get_files(next_gid).await {
                        let selection_items: Vec<FileSelectionItem> = files
                            .into_iter()
                            .map(|f| FileSelectionItem {
                                index: f.index,
                                path: f.path,
                                length: f.length.parse().unwrap_or(0),
                                selected: f.selected == "true",
                            })
                            .collect();
                        let _ = self
                            .worker_tx
                            .send(WorkerMessage::AutoOpenFileSelection {
                                info_hash: h.clone(),
                                files: selection_items,
                            })
                            .await;
                    }
                }

                // Clean up the now-resolved metadata download result
                let _ = self.process_mgr.client.remove_download_result(&m.gid).await;
            }
        }

        // Build the unified torrent list
        let mut items = Vec::new();

        // 1. Torrents already tracked in state.json
        for (h, meta) in &mut self.state.torrents {
            if let Some(live) = live_by_hash.remove(h) {
                let total: u64 = live.total_length.parse().unwrap_or(0);
                let completed: u64 = live.completed_length.parse().unwrap_or(0);
                let uploaded: u64 = live.upload_length.parse().unwrap_or(0);
                let dl_speed: u64 = live.download_speed.parse().unwrap_or(0);
                let ul_speed: u64 = live.upload_speed.parse().unwrap_or(0);

                let is_seeder = live.seeder.as_deref() == Some("true");
                let is_complete =
                    if live.status == "active" && !is_seeder && total > 0 && completed < total {
                        false
                    } else {
                        meta.is_complete
                            || (total > 0 && completed >= total)
                            || is_seeder
                            || live.status == "complete"
                    };
                meta.is_complete = is_complete;

                let status = TorrentStatus::from_aria2(
                    &live.status,
                    is_complete,
                    is_seeder,
                    meta.awaiting_file_selection,
                );

                // Update cached name from live bittorrent info if available
                let name = live
                    .bittorrent
                    .as_ref()
                    .and_then(|bt| bt.info.as_ref())
                    .and_then(|i| i.name.as_deref())
                    .filter(|n| !n.is_empty())
                    .map(|n| {
                        meta.name = n.to_string();
                        n.to_string()
                    })
                    .unwrap_or_else(|| meta.name.clone());

                items.push(TorrentItem {
                    info_hash: h.clone(),
                    name,
                    tags: meta.tags.clone(),
                    size_bytes: total,
                    completed_bytes: completed,
                    uploaded_bytes: uploaded,
                    download_speed: dl_speed,
                    upload_speed: ul_speed,
                    status,
                    selected_files: meta.selected_files.clone(),
                    max_download_limit: meta.max_download_limit.clone(),
                    max_upload_limit: meta.max_upload_limit.clone(),
                    seed_ratio: meta.seed_ratio.clone(),
                    seed_time: meta.seed_time.clone(),
                    is_complete,
                    error_message: live.error_message,
                    num_seeders: live.num_seeders,
                    connections: live.connections,
                });
            } else {
                // Saved torrent not currently loaded in aria2
                items.push(TorrentItem {
                    info_hash: h.clone(),
                    name: if meta.name.is_empty() {
                        h.clone()
                    } else {
                        meta.name.clone()
                    },
                    tags: meta.tags.clone(),
                    size_bytes: 0,
                    completed_bytes: 0,
                    uploaded_bytes: 0,
                    download_speed: 0,
                    upload_speed: 0,
                    status: TorrentStatus::StoppedSaved,
                    selected_files: meta.selected_files.clone(),
                    max_download_limit: meta.max_download_limit.clone(),
                    max_upload_limit: meta.max_upload_limit.clone(),
                    seed_ratio: meta.seed_ratio.clone(),
                    seed_time: meta.seed_time.clone(),
                    is_complete: meta.is_complete,
                    error_message: None,
                    num_seeders: None,
                    connections: None,
                });
            }
        }

        // 2. Active aria2 downloads not yet tracked in state.json
        for (h, live) in live_by_hash {
            let total: u64 = live.total_length.parse().unwrap_or(0);
            let completed: u64 = live.completed_length.parse().unwrap_or(0);
            let uploaded: u64 = live.upload_length.parse().unwrap_or(0);
            let dl_speed: u64 = live.download_speed.parse().unwrap_or(0);
            let ul_speed: u64 = live.upload_speed.parse().unwrap_or(0);
            let is_seeder = live.seeder.as_deref() == Some("true");
            let is_complete =
                (total > 0 && completed >= total) || is_seeder || live.status == "complete";

            let name = live
                .bittorrent
                .as_ref()
                .and_then(|bt| bt.info.as_ref())
                .and_then(|i| i.name.clone())
                .unwrap_or_else(|| h.clone());

            let tags_by_gid = self.pending_magnet_tags.remove(&live.gid);
            let tags_by_hash = self.pending_magnet_tags.remove(&h);
            let tags = tags_by_gid.or(tags_by_hash).unwrap_or_default();

            let mut new_meta = TorrentMetadata::new(h.clone(), name.clone(), tags.clone(), &global);
            new_meta.is_complete = is_complete;
            self.state.torrents.insert(h.clone(), new_meta);

            let status = TorrentStatus::from_aria2(&live.status, is_complete, is_seeder, false);

            items.push(TorrentItem {
                info_hash: h,
                name,
                tags,
                size_bytes: total,
                completed_bytes: completed,
                uploaded_bytes: uploaded,
                download_speed: dl_speed,
                upload_speed: ul_speed,
                status,
                selected_files: String::new(),
                max_download_limit: "0".to_string(),
                max_upload_limit: "0".to_string(),
                seed_ratio: global.default_seed_ratio.clone(),
                seed_time: global.default_seed_time.clone(),
                is_complete,
                error_message: live.error_message,
                num_seeders: live.num_seeders,
                connections: live.connections,
            });
        }

        // 3. Magnets still fetching metadata (no resolved bittorrent.info yet)
        for m in magnet_fetching {
            if m.followed_by.as_ref().is_some_and(|f| !f.is_empty())
                || (m.status != "active" && m.status != "waiting" && m.status != "paused")
            {
                continue;
            }
            let key = m.info_hash.as_deref().unwrap_or(&m.gid).to_lowercase();
            let tags = self
                .pending_magnet_tags
                .get(&m.gid)
                .cloned()
                .or_else(|| self.pending_magnet_tags.get(&key).cloned())
                .unwrap_or_default();
            let name = m
                .bittorrent
                .as_ref()
                .and_then(|bt| bt.info.as_ref())
                .and_then(|i| i.name.clone())
                .unwrap_or_else(|| format!("Magnet ({})", &m.gid[..m.gid.len().min(8)]));
            let status = if m.status == "paused" {
                TorrentStatus::Paused
            } else {
                TorrentStatus::FetchingMetadata
            };
            items.push(TorrentItem {
                info_hash: key,
                name,
                tags,
                size_bytes: 0,
                completed_bytes: 0,
                uploaded_bytes: 0,
                download_speed: m.download_speed.parse().unwrap_or(0),
                upload_speed: m.upload_speed.parse().unwrap_or(0),
                status,
                selected_files: String::new(),
                max_download_limit: "0".to_string(),
                max_upload_limit: "0".to_string(),
                seed_ratio: global.default_seed_ratio.clone(),
                seed_time: global.default_seed_time.clone(),
                is_complete: false,
                error_message: m.error_message,
                num_seeders: m.num_seeders,
                connections: m.connections,
            });
        }

        items.sort_by_key(|a| a.name.to_lowercase());

        self.save_state_if_dirty();

        let _ = self
            .worker_tx
            .send(WorkerMessage::SyncUpdate {
                items,
                global_stat,
                global_dl_limit,
                global_ul_limit,
                default_seed_ratio: self.state.global_limits.default_seed_ratio.clone(),
                default_seed_time: self.state.global_limits.default_seed_time.clone(),
                rpc_connected,
            })
            .await;
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Fetches all active and waiting downloads once and indexes them by lowercase info_hash and GID.
    async fn fetch_live_downloads(&self) -> HashMap<String, DownloadStatus> {
        let (active_res, waiting_res) = tokio::join!(
            self.process_mgr.client.tell_active(),
            self.process_mgr.client.tell_waiting(0, 1000),
        );

        let mut map = HashMap::new();
        for item in waiting_res
            .unwrap_or_default()
            .into_iter()
            .chain(active_res.unwrap_or_default())
        {
            if let Some(ref hash) = item.info_hash {
                map.insert(hash.to_lowercase(), item.clone());
            }
            map.insert(item.gid.to_lowercase(), item);
        }
        map
    }

    /// Returns the live `DownloadStatus` for an info-hash or GID (active or waiting).
    async fn find_live_download(&self, id: &str) -> Option<DownloadStatus> {
        let key = id.to_lowercase();
        self.fetch_live_downloads().await.remove(&key)
    }

    /// Returns the first GID found in active or waiting downloads for the given info-hash or GID.
    async fn find_live_gid(&self, id: &str) -> Option<String> {
        self.find_live_download(id).await.map(|d| d.gid)
    }

    // -----------------------------------------------------------------------
    // Torrent control methods
    // -----------------------------------------------------------------------

    async fn toggle_start_pause(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();
        if let Some(item) = self.find_live_download(&h).await {
            if item.status == "active" || item.status == "waiting" {
                if let Err(e) = self.process_mgr.client.pause(&item.gid).await {
                    self.show_message("Pause Failed", format!("RPC pause error: {}", e), true)
                        .await;
                }
                return;
            } else if item.status == "paused" {
                if let Err(e) = self.process_mgr.client.unpause(&item.gid).await {
                    self.show_message("Resume Failed", format!("RPC unpause error: {}", e), true)
                        .await;
                } else if let Some(entry) = self.state.torrents.get_mut(&h) {
                    entry.awaiting_file_selection = false;
                    self.save_state_if_dirty();
                }
                return;
            }
        }
        // Otherwise load from .torrent/ and start
        self.start_or_resume(&h, false).await;
    }

    async fn batch_start(&mut self, hashes: Vec<String>) {
        let live = self.fetch_live_downloads().await;
        for hash in hashes {
            let h = hash.to_lowercase();
            if let Some(item) = live.get(&h) {
                if item.status == "active" || item.status == "waiting" {
                    continue;
                }
                if item.status == "paused" {
                    if let Err(e) = self.process_mgr.client.unpause(&item.gid).await {
                        log::warn!("Batch unpause failed for {}: {}", h, e);
                    } else if let Some(entry) = self.state.torrents.get_mut(&h) {
                        entry.awaiting_file_selection = false;
                    }
                    continue;
                }
            }
            self.start_or_resume(&h, false).await;
        }
        self.save_state_if_dirty();
    }

    async fn batch_pause(&mut self, hashes: Vec<String>) {
        let live = self.fetch_live_downloads().await;
        for hash in hashes {
            let h = hash.to_lowercase();
            if let Some(item) = live.get(&h) {
                if item.status == "active" || item.status == "waiting" {
                    if let Err(e) = self.process_mgr.client.pause(&item.gid).await {
                        log::warn!("Batch pause failed for {}: {}", h, e);
                    }
                }
            }
        }
    }

    async fn start_or_resume(&mut self, info_hash: &str, verify: bool) {
        let h = info_hash.to_lowercase();

        // Remove any stopped/completed result for this hash first
        if let Ok(stopped) = self.process_mgr.client.tell_stopped(0, 1000).await {
            for item in stopped {
                if item
                    .info_hash
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&h))
                {
                    let _ = self
                        .process_mgr
                        .client
                        .remove_download_result(&item.gid)
                        .await;
                }
            }
        }

        // Read the archived .torrent file
        let meta_dir = AppStateStorage::torrent_meta_dir(&self.base_dir);
        let torrent_file = meta_dir.join(format!("{}.torrent", h));
        if !torrent_file.is_file() {
            self.show_message(
                "File Not Found",
                format!("Metadata file {:?} does not exist.", torrent_file),
                true,
            )
            .await;
            return;
        }

        let bytes = match std::fs::read(&torrent_file) {
            Ok(b) => b,
            Err(e) => {
                self.show_message(
                    "Read Error",
                    format!("Failed to read {:?}: {}", torrent_file, e),
                    true,
                )
                .await;
                return;
            }
        };

        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let global = self.state.global_limits.clone();
        let meta = self
            .state
            .torrents
            .get(&h)
            .cloned()
            .unwrap_or_else(|| TorrentMetadata::new(h.clone(), h.clone(), Vec::new(), &global));

        let mut opts = serde_json::Map::new();
        let dir_clean = clean_path(&self.base_dir).to_string_lossy().to_string();
        opts.insert("dir".to_string(), serde_json::json!(dir_clean));
        opts.insert("file-allocation".to_string(), serde_json::json!("none"));
        if !meta.selected_files.is_empty() {
            opts.insert(
                "select-file".to_string(),
                serde_json::json!(meta.selected_files),
            );
        }
        if meta.max_download_limit != "0" {
            opts.insert(
                "max-download-limit".to_string(),
                serde_json::json!(meta.max_download_limit),
            );
        }
        if meta.max_upload_limit != "0" {
            opts.insert(
                "max-upload-limit".to_string(),
                serde_json::json!(meta.max_upload_limit),
            );
        }
        if !meta.seed_ratio.is_empty() {
            opts.insert("seed-ratio".to_string(), serde_json::json!(meta.seed_ratio));
        }
        if !meta.seed_time.is_empty() && meta.seed_time != "0" {
            opts.insert("seed-time".to_string(), serde_json::json!(meta.seed_time));
        }
        if verify {
            opts.insert("check-integrity".to_string(), serde_json::json!("true"));
        } else if meta.is_complete {
            opts.insert("bt-seed-unverified".to_string(), serde_json::json!("true"));
        }

        if let Err(e) = self
            .process_mgr
            .client
            .add_torrent(&b64, vec![], serde_json::Value::Object(opts))
            .await
        {
            self.show_message(
                "Add Torrent Failed",
                format!("RPC addTorrent error: {}", e),
                true,
            )
            .await;
        }
    }

    async fn verify_recheck(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();
        if let Some(entry) = self.state.torrents.get_mut(&h) {
            entry.is_complete = false;
            self.save_state_if_dirty();
        }
        // Remove from active or waiting before re-adding with integrity check
        if let Some(gid) = self.find_live_gid(&h).await {
            let _ = self.process_mgr.client.remove(&gid).await;
        }
        self.start_or_resume(&h, true).await;
    }

    async fn add_torrent_path(&mut self, file_path_str: &str, tags: Vec<String>) {
        let clean_input = clean_path_str(&strip_quotes(file_path_str));
        let path = PathBuf::from(&clean_input);

        if !path.is_file() {
            self.show_message(
                "File Not Found",
                format!("Torrent file does not exist: {}", clean_input),
                true,
            )
            .await;
            return;
        }

        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.show_message(
                    "Read Error",
                    format!("Failed to read torrent file: {}", e),
                    true,
                )
                .await;
                return;
            }
        };

        let parsed_info = parse_torrent_info(&bytes);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);

        let mut opts = serde_json::Map::new();
        let dir_clean = clean_path(&self.base_dir).to_string_lossy().to_string();
        opts.insert("dir".to_string(), serde_json::json!(dir_clean));
        opts.insert("pause".to_string(), serde_json::json!("true"));
        opts.insert("file-allocation".to_string(), serde_json::json!("none"));

        let gid = match self
            .process_mgr
            .client
            .add_torrent(&b64, vec![], serde_json::Value::Object(opts))
            .await
        {
            Ok(id) => id,
            Err(e) => {
                self.show_message(
                    "Add Torrent Failed",
                    format!("Failed to add torrent via RPC: {}", e),
                    true,
                )
                .await;
                return;
            }
        };

        // Resolve the info-hash
        let status = self.process_mgr.client.tell_status(&gid).await.ok();
        let info_hash = status
            .as_ref()
            .and_then(|s| s.info_hash.clone())
            .or_else(|| parsed_info.as_ref().map(|p| p.0.clone()))
            .unwrap_or_else(|| gid.clone())
            .to_lowercase();

        let name = parsed_info
            .as_ref()
            .map(|p| p.1.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                path.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| info_hash.clone())
            });

        // Archive the .torrent file and persist metadata
        if let Err(e) = archive_torrent_file(&path, &self.base_dir, &info_hash) {
            log::warn!("Failed to archive torrent file: {}", e);
        }

        let global = self.state.global_limits.clone();
        let mut new_meta = TorrentMetadata::new(info_hash.clone(), name, tags, &global);
        new_meta.awaiting_file_selection = true;
        self.state.torrents.insert(info_hash.clone(), new_meta);
        self.save_state_if_dirty();

        // Fetch file list for the selection modal
        if let Ok(files) = self.process_mgr.client.get_files(&gid).await {
            let selection_items: Vec<FileSelectionItem> = files
                .into_iter()
                .map(|f| FileSelectionItem {
                    index: f.index,
                    path: f.path,
                    length: f.length.parse().unwrap_or(0),
                    selected: f.selected == "true",
                })
                .collect();
            let _ = self
                .worker_tx
                .send(WorkerMessage::FilesLoaded {
                    info_hash,
                    files: selection_items,
                })
                .await;
        }
    }

    async fn add_torrent_magnet(&mut self, magnet_str: &str, tags: Vec<String>) {
        let clean_magnet = strip_quotes(magnet_str);
        if !clean_magnet.to_ascii_lowercase().starts_with("magnet:") {
            self.show_message("Invalid Magnet URI", "URI must begin with 'magnet:'", true)
                .await;
            return;
        }

        let mut opts = serde_json::Map::new();
        let dir_clean = clean_path(&self.base_dir).to_string_lossy().to_string();
        opts.insert("dir".to_string(), serde_json::json!(dir_clean));
        opts.insert("bt-save-metadata".to_string(), serde_json::json!("true"));
        opts.insert("pause-metadata".to_string(), serde_json::json!("true"));
        opts.insert("file-allocation".to_string(), serde_json::json!("none"));

        let gid = match self
            .process_mgr
            .client
            .add_uri(vec![clean_magnet.clone()], serde_json::Value::Object(opts))
            .await
        {
            Ok(g) => g,
            Err(e) => {
                self.show_message(
                    "Add Magnet Failed",
                    format!("Failed to add magnet via RPC: {}", e),
                    true,
                )
                .await;
                return;
            }
        };

        // Track pending tags keyed by GID and (if extractable) info-hash
        self.pending_magnet_tags.insert(gid, tags.clone());
        if let Some(hash) = extract_hash_from_magnet(&clean_magnet) {
            self.pending_magnet_tags.insert(hash.to_lowercase(), tags);
        }
    }

    async fn fetch_files_for_selection(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();

        if let Some(gid) = self.find_live_gid(&h).await {
            if let Ok(files) = self.process_mgr.client.get_files(&gid).await {
                let saved_selected: Option<HashSet<String>> = self
                    .state
                    .torrents
                    .get(&h)
                    .map(|m| &m.selected_files)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.split(',').map(|x| x.trim().to_string()).collect());

                let selection_items: Vec<FileSelectionItem> = files
                    .into_iter()
                    .map(|f| {
                        let is_sel = if let Some(ref set) = saved_selected {
                            set.contains(&f.index)
                        } else {
                            f.selected == "true"
                        };
                        FileSelectionItem {
                            index: f.index,
                            path: f.path,
                            length: f.length.parse().unwrap_or(0),
                            selected: is_sel,
                        }
                    })
                    .collect();

                let _ = self
                    .worker_tx
                    .send(WorkerMessage::FilesLoaded {
                        info_hash: h,
                        files: selection_items,
                    })
                    .await;
                return;
            }
        }

        self.show_message(
            "File Selection Unavailable",
            "Torrent must be loaded in aria2c to inspect or modify file list. Press 's' to start/load it first.",
            false,
        )
        .await;
    }

    async fn apply_file_selection(&mut self, info_hash: &str, selected_indices: &str) {
        let indices = selected_indices.trim();
        if indices.is_empty() {
            self.show_message(
                "No Files Selected",
                "Select at least one file to start downloading.",
                true,
            )
            .await;
            return;
        }

        let h = info_hash.to_lowercase();
        if let Some(gid) = self.find_live_gid(&h).await {
            let mut opts = serde_json::Map::new();
            opts.insert("select-file".to_string(), serde_json::json!(indices));
            opts.insert("file-allocation".to_string(), serde_json::json!("none"));

            if let Err(e) = self
                .process_mgr
                .client
                .change_option(&gid, serde_json::Value::Object(opts))
                .await
            {
                self.show_message(
                    "File Selection Failed",
                    format!("RPC changeOption error: {}", e),
                    true,
                )
                .await;
                return;
            }

            if let Err(e) = self.process_mgr.client.unpause(&gid).await {
                self.show_message("Resume Failed", format!("RPC unpause error: {}", e), true)
                    .await;
            }
        }

        if let Some(entry) = self.state.torrents.get_mut(&h) {
            entry.selected_files = indices.to_string();
            entry.awaiting_file_selection = false;
            entry.is_complete = false;
            self.save_state_if_dirty();
        }
    }

    async fn update_torrent_options(
        &mut self,
        info_hash: &str,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    ) {
        let (max_dl, max_ul, ratio, time) = normalize_options(max_dl, max_ul, ratio, time);
        let h = info_hash.to_lowercase();

        if let Some(gid) = self.find_live_gid(&h).await {
            let mut opts = serde_json::Map::new();
            opts.insert("max-download-limit".to_string(), serde_json::json!(max_dl));
            opts.insert("max-upload-limit".to_string(), serde_json::json!(max_ul));
            opts.insert("seed-ratio".to_string(), serde_json::json!(ratio));
            // Empty string clears seed-time back to unlimited in aria2c ("0" stops seeding immediately).
            let rpc_seed_time = if time == "0" { "" } else { &time };
            opts.insert("seed-time".to_string(), serde_json::json!(rpc_seed_time));

            if let Err(e) = self
                .process_mgr
                .client
                .change_option(&gid, serde_json::Value::Object(opts))
                .await
            {
                self.show_message(
                    "Invalid Torrent Options",
                    format!("aria2c rejected options: {}", e),
                    true,
                )
                .await;
                return;
            }
        }

        if let Some(entry) = self.state.torrents.get_mut(&h) {
            entry.max_download_limit = max_dl;
            entry.max_upload_limit = max_ul;
            entry.seed_ratio = ratio;
            entry.seed_time = time;
            self.save_state_if_dirty();
        }
    }

    async fn update_global_options(
        &mut self,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    ) {
        let (max_dl, max_ul, ratio, time) = normalize_options(max_dl, max_ul, ratio, time);
        let opts = build_global_options_json(&max_dl, &max_ul, &ratio, &time);

        if let Err(e) = self.process_mgr.client.change_global_option(opts).await {
            self.show_message(
                "Invalid Global Options",
                format!("aria2c rejected options: {}", e),
                true,
            )
            .await;
            return;
        }

        self.state.global_limits.max_overall_download_limit = max_dl;
        self.state.global_limits.max_overall_upload_limit = max_ul;
        self.state.global_limits.default_seed_ratio = ratio;
        self.state.global_limits.default_seed_time = time;
        self.save_state_if_dirty();
    }

    async fn delete_torrent(&mut self, info_hash: &str, delete_files: bool) {
        let h = info_hash.to_lowercase();

        // Collect all GIDs for this torrent across active / waiting / stopped concurrently
        let (active_res, waiting_res, stopped_res) = tokio::join!(
            self.process_mgr.client.tell_active(),
            self.process_mgr.client.tell_waiting(0, 1000),
            self.process_mgr.client.tell_stopped(0, 1000),
        );

        let mut gids_to_remove: Vec<(String, bool)> = Vec::new();
        let matches_target = |item: &DownloadStatus| {
            item.info_hash
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&h))
                || item.gid.eq_ignore_ascii_case(&h)
        };

        for item in active_res.unwrap_or_default() {
            if matches_target(&item) {
                gids_to_remove.push((item.gid, true));
            }
        }
        for item in waiting_res.unwrap_or_default() {
            if matches_target(&item) {
                gids_to_remove.push((item.gid, true));
            }
        }
        for item in stopped_res.unwrap_or_default() {
            if matches_target(&item) {
                gids_to_remove.push((item.gid, false));
            }
        }

        let had_live_gids = !gids_to_remove.is_empty();
        for (gid, is_active_or_waiting) in gids_to_remove {
            self.pending_magnet_tags.remove(&gid);
            if is_active_or_waiting {
                let _ = self.process_mgr.client.force_remove(&gid).await;
            }
            let _ = self.process_mgr.client.remove_download_result(&gid).await;
        }
        self.pending_magnet_tags.remove(&h);

        // Brief delay only if we removed live handles and are about to delete files on disk
        if delete_files && had_live_gids {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // Delete payload files if requested, strictly validating every path stays inside base_dir
        let meta_dir = AppStateStorage::torrent_meta_dir(&self.base_dir);
        let torrent_file = meta_dir.join(format!("{}.torrent", h));

        if delete_files {
            let mut candidate_names: Vec<String> = Vec::new();
            if let Some(entry) = self.state.torrents.get(&h) {
                if !entry.name.is_empty() && !entry.name.starts_with("[Magnet]") {
                    candidate_names.push(entry.name.clone());
                }
            }
            if torrent_file.is_file() {
                if let Some((_, bencode_name)) = std::fs::read(&torrent_file)
                    .ok()
                    .and_then(|bytes| parse_torrent_info(&bytes))
                {
                    if !bencode_name.is_empty() && !candidate_names.contains(&bencode_name) {
                        candidate_names.push(bencode_name);
                    }
                }
            }
            for name in candidate_names {
                if let Some(payload_path) = safe_payload_path(&self.base_dir, &name) {
                    remove_path_with_retry(&payload_path).await;
                } else {
                    log::warn!("Skipping unsafe payload path during deletion: {:?}", name);
                }
                if let Some(aria2_control) =
                    safe_payload_path(&self.base_dir, &format!("{}.aria2", name))
                {
                    if aria2_control.is_file() {
                        let _ = std::fs::remove_file(&aria2_control);
                    }
                }
            }
        }

        // Remove the archived .torrent file and state entry
        if torrent_file.is_file() {
            let _ = std::fs::remove_file(&torrent_file);
        }
        self.state.torrents.remove(&h);
        self.save_state_if_dirty();
    }
}

fn normalize_options(
    max_dl: String,
    max_ul: String,
    ratio: String,
    time: String,
) -> (String, String, String, String) {
    let norm = |s: String, default: &str| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            default.to_string()
        } else {
            trimmed.to_string()
        }
    };
    (
        norm(max_dl, "0"),
        norm(max_ul, "0"),
        norm(ratio, "0.0"),
        norm(time, "0"),
    )
}

fn build_global_options_json(
    max_dl: &str,
    max_ul: &str,
    ratio: &str,
    time: &str,
) -> serde_json::Value {
    let mut opts = serde_json::Map::new();
    opts.insert(
        "max-overall-download-limit".to_string(),
        serde_json::json!(max_dl),
    );
    opts.insert(
        "max-overall-upload-limit".to_string(),
        serde_json::json!(max_ul),
    );
    opts.insert("seed-ratio".to_string(), serde_json::json!(ratio));
    let rpc_seed_time = if time == "0" || time.is_empty() {
        ""
    } else {
        time
    };
    opts.insert("seed-time".to_string(), serde_json::json!(rpc_seed_time));
    serde_json::Value::Object(opts)
}

/// Attempts to remove a file, symlink, or directory, retrying up to 4 times on failure.
/// Uses `symlink_metadata` so symlinks are unlinked rather than followed into `remove_dir_all`.
async fn remove_path_with_retry(path: &Path) {
    for _ in 0..4 {
        let Ok(meta) = tokio::fs::symlink_metadata(path).await else {
            return;
        };
        let res = if meta.file_type().is_dir() {
            tokio::fs::remove_dir_all(path).await
        } else {
            tokio::fs::remove_file(path).await
        };
        if res.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
