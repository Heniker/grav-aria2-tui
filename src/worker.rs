use base64::Engine;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender};

use crate::app::{
    Action, DaemonStatus, FileSelectionItem, TorrentItem, TorrentStatus, WorkerMessage,
};
use crate::process::ProcessManager;
use crate::rpc::{DownloadStatus, FileInfo, GlobalStat};
use crate::state::{
    AppStateStorage, GlobalLimitsConfig, TorrentMetadata, archive_torrent_file,
    detect_and_move_saved_metadata, is_placeholder_name, parse_torrent_details, parse_torrent_info,
    read_archived_torrent_details,
};
use crate::utils::{
    clean_path, clean_path_str, extract_hash_from_magnet, is_magnet_uri, safe_payload_path,
    sanitize_windows_filename, strip_quotes, validate_non_negative_number, validate_rate_limit,
};

// ---------------------------------------------------------------------------
// AppWorker – runs in a background tokio task
// ---------------------------------------------------------------------------

pub struct AppWorker {
    pub base_dir: PathBuf,
    pub process_mgr: ProcessManager,
    pub state: AppStateStorage,
    /// Pending tags keyed by GID or info-hash, waiting for metadata resolution.
    pub pending_magnet_tags: HashMap<String, Vec<String>>,
    pub action_rx: Receiver<Action>,
    pub worker_tx: Sender<WorkerMessage>,
    pub state_dirty: bool,
    archived_hashes: HashSet<String>,
    last_items: Vec<TorrentItem>,
}

impl AppWorker {
    pub fn new(
        base_dir: PathBuf,
        process_mgr: ProcessManager,
        state: AppStateStorage,
        action_rx: Receiver<Action>,
        worker_tx: Sender<WorkerMessage>,
    ) -> Self {
        Self {
            base_dir,
            process_mgr,
            state,
            pending_magnet_tags: HashMap::new(),
            action_rx,
            worker_tx,
            state_dirty: false,
            archived_hashes: HashSet::new(),
            last_items: Vec::new(),
        }
    }

    pub async fn run(mut self) {
        // Initial cleanup of any stale metadata left from prior runs
        self.cleanup_stale_torrent_files_in_base_dir();

        // Restore persisted global bandwidth & seeding defaults into the newly spawned aria2c
        self.apply_saved_global_limits().await;

        let mut interval = tokio::time::interval(Duration::from_millis(1000));

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    self.sync_aria2_and_state(false).await;
                }
                action = self.action_rx.recv() => {
                    match action {
                        Some(Action::Quit) | None => {
                            // Shut down aria2c before releasing the directory lock
                            self.process_mgr.shutdown().await;
                            self.state.instance_lock = None;
                            if self.state_dirty {
                                let _ = self.state.save(&self.base_dir);
                            }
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

    async fn apply_saved_global_limits(&self) {
        let mut opts = serde_json::Map::new();
        opts.insert(
            "max-overall-download-limit".to_string(),
            serde_json::json!(self.state.global_limits.max_overall_download_limit),
        );
        opts.insert(
            "max-overall-upload-limit".to_string(),
            serde_json::json!(self.state.global_limits.max_overall_upload_limit),
        );
        if !self.state.global_limits.default_seed_ratio.is_empty() {
            opts.insert(
                "seed-ratio".to_string(),
                serde_json::json!(self.state.global_limits.default_seed_ratio),
            );
        }
        if !self.state.global_limits.default_seed_time.is_empty()
            && self.state.global_limits.default_seed_time != "0"
        {
            opts.insert(
                "seed-time".to_string(),
                serde_json::json!(self.state.global_limits.default_seed_time),
            );
        }
        if let Err(e) = self
            .process_mgr
            .client
            .change_global_option(serde_json::Value::Object(opts))
            .await
        {
            log::warn!("Failed to apply saved global limits to aria2c: {}", e);
        }
    }

    // -----------------------------------------------------------------------
    // Action dispatch
    // -----------------------------------------------------------------------

    async fn handle_action(&mut self, action: Action) {
        let _ = self.worker_tx.send(WorkerMessage::Syncing(true)).await;
        match action {
            Action::Refresh => {
                self.sync_aria2_and_state(true).await;
            }
            Action::ToggleStartPause(info_hash) => {
                self.toggle_start_pause(&info_hash).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::BatchStart(hashes) => {
                for h in hashes {
                    self.start_or_resume_if_stopped(&h).await;
                }
                self.sync_aria2_and_state(true).await;
            }
            Action::BatchPause(hashes) => {
                for h in hashes {
                    self.pause_torrent(&h).await;
                }
                self.sync_aria2_and_state(true).await;
            }
            Action::VerifyRecheck(info_hash) => {
                self.verify_recheck(&info_hash).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::AddTorrentPath { path, tags } => {
                self.add_torrent_path(&path, tags).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::AddTorrentMagnet { magnet, tags } => {
                self.add_torrent_magnet(&magnet, tags).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::FetchFilesForSelection(info_hash) => {
                self.fetch_files_for_selection(&info_hash).await;
            }
            Action::ApplyFileSelection {
                info_hash,
                selected_indices,
            } => {
                self.apply_file_selection(&info_hash, &selected_indices).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::UpdateTags { info_hash, tags } => {
                if let Some(entry) = self.state.torrents.get_mut(&info_hash.to_lowercase()) {
                    entry.tags = tags;
                    self.state_dirty = true;
                }
                self.sync_aria2_and_state(true).await;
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
                self.sync_aria2_and_state(true).await;
            }
            Action::UpdateGlobalOptions {
                max_dl,
                max_ul,
                ratio,
                time,
            } => {
                self.update_global_options(max_dl, max_ul, ratio, time).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::DeleteTorrent {
                info_hash,
                delete_files,
            } => {
                self.delete_torrent(&info_hash, delete_files).await;
                self.sync_aria2_and_state(true).await;
            }
            Action::ImportUntrackedTorrents {
                torrents,
                start_download,
            } => {
                let global = self.state.global_limits.clone();
                for candidate in torrents {
                    let key = candidate.info_hash.to_lowercase();
                    match archive_torrent_file(&candidate.file_path, &self.base_dir, &key) {
                        Ok(archived) => {
                            self.archived_hashes.insert(key.clone());
                            let total_size = std::fs::read(&archived)
                                .ok()
                                .and_then(|b| parse_torrent_details(&b))
                                .map(|d| d.total_size)
                                .unwrap_or(0);
                            let entry = self.state.torrents.entry(key.clone()).or_insert_with(|| {
                                let mut meta = TorrentMetadata::new(
                                    key.clone(),
                                    candidate.name.clone(),
                                    Vec::new(),
                                    &global,
                                );
                                meta.size_bytes = total_size;
                                meta
                            });
                            if entry.size_bytes == 0 && total_size > 0 {
                                entry.size_bytes = total_size;
                            }
                            self.state_dirty = true;
                        }
                        Err(e) => {
                            log::error!(
                                "Failed to archive torrent file {:?}: {}",
                                candidate.file_path,
                                e
                            );
                            continue;
                        }
                    }

                    if start_download {
                        self.start_or_resume(&key, false).await;
                    }
                }
                self.sync_aria2_and_state(true).await;
            }
            Action::Quit => {}
        }
    }

    // -----------------------------------------------------------------------
    // Core sync: pull all downloads from aria2, merge with state, push update
    // -----------------------------------------------------------------------

    async fn sync_aria2_and_state(&mut self, _force: bool) {
        if let Some(exit_code) = self.process_mgr.check_child_exited() {
            let reason = match exit_code {
                Some(code) => format!("aria2c exited unexpectedly (code {})", code),
                None => "aria2c terminated unexpectedly".to_string(),
            };
            self.send_disconnected_sync(reason).await;
            return;
        }

        let (active_res, waiting_res, stopped_res, stat_res) = tokio::join!(
            self.process_mgr.client.tell_active(),
            self.process_mgr.client.tell_waiting(0, 1000),
            self.process_mgr.client.tell_stopped(0, 1000),
            self.process_mgr.client.get_global_stat()
        );

        let (active, waiting, stopped, global_stat) = match (active_res, waiting_res, stopped_res, stat_res) {
            (Ok(a), Ok(w), Ok(s), Ok(gs)) => (a, w, s, gs),
            (a_res, w_res, s_res, gs_res) => {
                let err = a_res
                    .err()
                    .or_else(|| w_res.err())
                    .or_else(|| s_res.err())
                    .or_else(|| gs_res.err())
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "Unknown RPC error".to_string());
                self.send_disconnected_sync(err).await;
                return;
            }
        };

        let mut live_by_hash: HashMap<String, DownloadStatus> = HashMap::new();
        let mut magnet_fetching: Vec<DownloadStatus> = Vec::new();

        // Priority order: stopped (lowest) → waiting → active (highest).
        // Evaluating active last ensures live speeds overwrite any stale stopped entries.
        let all_downloads = stopped.into_iter().chain(waiting).chain(active);

        for d in all_downloads {
            let is_metadata = d.info_hash.is_none()
                || d.files
                    .as_ref()
                    .is_some_and(|fl| fl.iter().any(|f| f.path.starts_with("[METADATA]")))
                || d.followed_by.as_ref().is_some_and(|f| !f.is_empty());

            if is_metadata {
                magnet_fetching.push(d);
            } else if let Some(ref hash) = d.info_hash {
                let h = hash.to_lowercase();
                let needs_name_or_archive = !self.archived_hashes.contains(&h)
                    || self
                        .state
                        .torrents
                        .get(&h)
                        .is_some_and(|e| is_placeholder_name(&e.name, &h));
                if needs_name_or_archive {
                    if let Some(dest) = detect_and_move_saved_metadata(&self.base_dir, &h) {
                        self.archived_hashes.insert(h.clone());
                        if let Ok(bytes) = std::fs::read(&dest) {
                            if let Some(details) = parse_torrent_details(&bytes) {
                                if let Some(entry) = self.state.torrents.get_mut(&h) {
                                    if is_placeholder_name(&entry.name, &h)
                                        && !details.name.is_empty()
                                    {
                                        entry.name = details.name;
                                        self.state_dirty = true;
                                    }
                                    if entry.size_bytes == 0 && details.total_size > 0 {
                                        entry.size_bytes = details.total_size;
                                        self.state_dirty = true;
                                    }
                                }
                            }
                        }
                    }
                }
                live_by_hash.insert(h, d);
            }
        }

        // Handle followedBy metadata downloads (magnet → real torrent transition)
        let global = self.state.global_limits.clone();
        for m in &magnet_fetching {
            if let Some(ref followed) = m.followed_by {
                for next_gid in followed {
                    if let Ok(next_stat) = self.process_mgr.client.tell_status(next_gid).await {
                        if let Some(ref hash) = next_stat.info_hash {
                            let h = hash.to_lowercase();
                            if detect_and_move_saved_metadata(&self.base_dir, &h).is_some() {
                                self.archived_hashes.insert(h.clone());
                            }
                            self.cleanup_stale_torrent_files_in_base_dir();

                            // Transfer pending tags from the metadata GID or hash
                            let tags = self
                                .pending_magnet_tags
                                .remove(&m.gid)
                                .or_else(|| self.pending_magnet_tags.remove(&h))
                                .unwrap_or_default();

                            let real_name = next_stat
                                .bittorrent
                                .as_ref()
                                .and_then(|bt| bt.info.as_ref())
                                .and_then(|i| i.name.clone());
                            let total_bytes = next_stat.total_bytes();

                            let entry =
                                self.state.torrents.entry(h.clone()).or_insert_with(|| {
                                    let mut meta = TorrentMetadata::new(
                                        h.clone(),
                                        real_name.clone().unwrap_or_else(|| h.clone()),
                                        tags,
                                        &global,
                                    );
                                    meta.awaiting_file_selection = true;
                                    meta.size_bytes = total_bytes;
                                    meta
                                });

                            if let Some(rn) = real_name {
                                if is_placeholder_name(&entry.name, &h) {
                                    entry.name = rn;
                                }
                            }
                            if entry.size_bytes == 0 && total_bytes > 0 {
                                entry.size_bytes = total_bytes;
                            }
                            entry.awaiting_file_selection = true;
                            self.state_dirty = true;

                            // Apply default seeding policies to the newly created torrent GID
                            let mut seed_opts = serde_json::Map::new();
                            if !entry.seed_ratio.is_empty() {
                                seed_opts.insert(
                                    "seed-ratio".to_string(),
                                    serde_json::json!(entry.seed_ratio),
                                );
                            }
                            if !entry.seed_time.is_empty() && entry.seed_time != "0" {
                                seed_opts.insert(
                                    "seed-time".to_string(),
                                    serde_json::json!(entry.seed_time),
                                );
                            }
                            if !seed_opts.is_empty() {
                                let _ = self
                                    .process_mgr
                                    .client
                                    .change_option(next_gid, serde_json::Value::Object(seed_opts))
                                    .await;
                            }

                            // Prompt user to select files
                            if let Ok(files) = self.process_mgr.client.get_files(next_gid).await {
                                let selection_items = build_file_selection_items(files, None);
                                let _ = self
                                    .worker_tx
                                    .send(WorkerMessage::AutoOpenFileSelection {
                                        info_hash: h.clone(),
                                        files: selection_items,
                                    })
                                    .await;
                            }

                            // Clean up the now-resolved metadata download result
                            let _ = self
                                .process_mgr
                                .client
                                .remove_download_result(&m.gid)
                                .await;

                            if detect_and_move_saved_metadata(&self.base_dir, &h).is_some() {
                                self.archived_hashes.insert(h.clone());
                            }
                        }
                    }
                }
            }
        }

        // Build the unified torrent list
        let mut items = Vec::new();

        // 1. Torrents already tracked in state.json
        for (h, meta) in &mut self.state.torrents {
            if let Some(live) = live_by_hash.remove(h) {
                let total = live.total_bytes();
                let completed = live.completed_bytes();
                let is_seeder = live.is_seeder();

                let is_complete = meta.is_complete
                    || (total > 0 && completed >= total)
                    || is_seeder
                    || live.status == "complete";
                if !meta.is_complete && is_complete {
                    meta.is_complete = true;
                    self.state_dirty = true;
                }
                if total > 0 && meta.size_bytes != total {
                    meta.size_bytes = total;
                    self.state_dirty = true;
                }

                // Update cached name from live bittorrent info if available
                if let Some(n) = live
                    .bittorrent
                    .as_ref()
                    .and_then(|bt| bt.info.as_ref())
                    .and_then(|i| i.name.as_deref())
                    .filter(|n| !n.is_empty())
                {
                    if meta.name != n {
                        meta.name = n.to_string();
                        self.state_dirty = true;
                    }
                }

                items.push(build_live_torrent_item(h, meta, live, is_complete));
            } else {
                // Saved torrent not currently loaded in aria2
                if meta.size_bytes == 0 {
                    if let Some(details) = read_archived_torrent_details(&self.base_dir, h) {
                        if details.total_size > 0 {
                            meta.size_bytes = details.total_size;
                            self.state_dirty = true;
                        }
                    }
                }
                items.push(build_stopped_torrent_item(h, meta));
            }
        }

        // 2. Active aria2 downloads not yet tracked in state.json
        for (h, live) in live_by_hash {
            let total = live.total_bytes();
            let completed = live.completed_bytes();
            let is_seeder = live.is_seeder();
            let is_complete =
                (total > 0 && completed >= total) || is_seeder || live.status == "complete";

            let name = live
                .bittorrent
                .as_ref()
                .and_then(|bt| bt.info.as_ref())
                .and_then(|i| i.name.clone())
                .unwrap_or_else(|| h.clone());

            let tags = self
                .pending_magnet_tags
                .remove(&live.gid)
                .or_else(|| self.pending_magnet_tags.remove(&h))
                .unwrap_or_default();

            let mut new_meta = TorrentMetadata::new(h.clone(), name, tags, &global);
            new_meta.is_complete = is_complete;
            new_meta.size_bytes = total;

            let item = build_live_torrent_item(&h, &new_meta, live, is_complete);
            self.state.torrents.insert(h, new_meta);
            self.state_dirty = true;
            items.push(item);
        }

        // 3. Magnets still fetching metadata (including paused/error so failures are visible)
        for m in magnet_fetching {
            if m.followed_by.is_some() {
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
            let status = if m.status == "error" {
                TorrentStatus::Error
            } else if m.status == "paused" {
                TorrentStatus::Paused
            } else {
                TorrentStatus::FetchingMetadata
            };
            items.push(build_magnet_fetching_item(key, name, tags, &global, m, status));
        }

        // Sort alphabetically
        items.sort_by_key(|a| a.name.to_lowercase());
        self.last_items = items.clone();

        if self.state_dirty {
            if let Err(e) = self.state.save(&self.base_dir) {
                log::error!("Failed to save state.json: {:?}", e);
            } else {
                self.state_dirty = false;
            }
        }

        let _ = self
            .worker_tx
            .send(WorkerMessage::SyncUpdate {
                items,
                global_stat,
                global_limits: self.state.global_limits.clone(),
                daemon_status: DaemonStatus::Active,
            })
            .await;
    }

    async fn send_disconnected_sync(&mut self, reason: String) {
        if self.state_dirty {
            if let Err(e) = self.state.save(&self.base_dir) {
                log::error!("Failed to save state.json: {:?}", e);
            } else {
                self.state_dirty = false;
            }
        }
        let mut items = self.last_items.clone();
        for item in &mut items {
            item.download_speed = 0;
            item.upload_speed = 0;
        }
        let _ = self
            .worker_tx
            .send(WorkerMessage::SyncUpdate {
                items,
                global_stat: GlobalStat::default(),
                global_limits: self.state.global_limits.clone(),
                daemon_status: DaemonStatus::Disconnected(reason),
            })
            .await;
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Scans the base download directory for stale `<hash>.torrent` files that
    /// aria2 drops there (via `bt-save-metadata`) and either moves them into the
    /// canonical `.torrent/` metadata folder or removes them when the canonical
    /// copy already exists. This prevents the duplicate file accumulation bug.
    fn cleanup_stale_torrent_files_in_base_dir(&self) {
        let meta_dir = AppStateStorage::torrent_meta_dir(&self.base_dir);
        let entries = match std::fs::read_dir(&self.base_dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase());
            if ext.as_deref() != Some("torrent") {
                continue;
            }
            // Check if the filename stem is a 40-hex-char info-hash
            let stem = match path.file_stem() {
                Some(s) => s.to_string_lossy().to_lowercase(),
                None => continue,
            };
            if stem.len() != 40 || !stem.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            // This is a <hash>.torrent sitting in the base download directory.
            let canonical = meta_dir.join(format!("{}.torrent", stem));
            if canonical.is_file() {
                // Canonical copy already exists in .torrent/ — remove the stale duplicate
                let _ = std::fs::remove_file(&path);
                log::debug!("Removed stale duplicate torrent file: {:?}", path);
            } else {
                // Move it into .torrent/ as the canonical copy
                let _ = std::fs::create_dir_all(&meta_dir);
                if std::fs::rename(&path, &canonical).is_err()
                    && std::fs::copy(&path, &canonical).is_ok()
                {
                    let _ = std::fs::remove_file(&path);
                }
                log::debug!("Moved stale torrent file {:?} -> {:?}", path, canonical);
            }
        }
    }

    /// Returns the first `DownloadStatus` found in active or waiting downloads for the given info-hash.
    async fn find_live_download(&self, info_hash: &str) -> Option<DownloadStatus> {
        let h = info_hash.to_lowercase();
        let matches_hash = |d: &DownloadStatus| {
            d.info_hash.as_deref().map(|s| s.to_lowercase()) == Some(h.clone())
        };
        if let Ok(active) = self.process_mgr.client.tell_active().await {
            if let Some(item) = active.into_iter().find(matches_hash) {
                return Some(item);
            }
        }
        if let Ok(waiting) = self.process_mgr.client.tell_waiting(0, 1000).await {
            if let Some(item) = waiting.into_iter().find(matches_hash) {
                return Some(item);
            }
        }
        None
    }

    /// Returns the first GID found in active or waiting downloads for the given info-hash.
    async fn find_live_gid(&self, info_hash: &str) -> Option<String> {
        self.find_live_download(info_hash).await.map(|d| d.gid)
    }

    // -----------------------------------------------------------------------
    // Torrent control methods
    // -----------------------------------------------------------------------

    async fn toggle_start_pause(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();
        if let Some(item) = self.find_live_download(&h).await {
            if item.status == "active" {
                let _ = self.process_mgr.client.pause(&item.gid).await;
                return;
            } else if item.status == "paused" {
                let _ = self.process_mgr.client.unpause(&item.gid).await;
                if let Some(entry) = self.state.torrents.get_mut(&h) {
                    entry.awaiting_file_selection = false;
                    let _ = self.state.save(&self.base_dir);
                }
                return;
            }
        }
        // Otherwise load from .torrent/ and start
        self.start_or_resume(&h, false).await;
    }

    async fn start_or_resume(&mut self, info_hash: &str, verify: bool) {
        let h = info_hash.to_lowercase();

        // Remove any stopped/completed result for this hash first
        if let Ok(stopped) = self.process_mgr.client.tell_stopped(0, 1000).await {
            for item in stopped {
                if item.info_hash.as_deref().map(|s| s.to_lowercase()) == Some(h.clone()) {
                    let _ = self
                        .process_mgr
                        .client
                        .remove_download_result(&item.gid)
                        .await;
                }
            }
        }

        // Read the archived .torrent file
        let torrent_file = match self.state.find_or_restore_torrent_file(&self.base_dir, &h) {
            Some(f) => f,
            None => {
                let _ = self
                    .worker_tx
                    .send(WorkerMessage::ShowMessage {
                        title: "File Not Found".to_string(),
                        message: format!("Metadata file for torrent {} does not exist in .torrent/.", h),
                        is_error: true,
                    })
                    .await;
                return;
            }
        };

        let bytes = match std::fs::read(&torrent_file) {
            Ok(b) => b,
            Err(e) => {
                let _ = self
                    .worker_tx
                    .send(WorkerMessage::ShowMessage {
                        title: "Read Error".to_string(),
                        message: format!("Failed to read {:?}: {}", torrent_file, e),
                        is_error: true,
                    })
                    .await;
                return;
            }
        };

        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let global = self.state.global_limits.clone();
        let meta = self.state.torrents.get(&h).cloned().unwrap_or_else(|| {
            TorrentMetadata::new(h.clone(), h.clone(), Vec::new(), &global)
        });

        let mut opts = serde_json::Map::new();
        let dir_clean = clean_path(&self.base_dir).to_string_lossy().to_string();
        opts.insert("dir".to_string(), serde_json::json!(dir_clean));
        opts.insert("file-allocation".to_string(), serde_json::json!("none"));
        if !meta.selected_files.is_empty() {
            opts.insert("select-file".to_string(), serde_json::json!(meta.selected_files));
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
            let _ = self
                .worker_tx
                .send(WorkerMessage::ShowMessage {
                    title: "Add Torrent Failed".to_string(),
                    message: format!("RPC addTorrent error: {}", e),
                    is_error: true,
                })
                .await;
        }
    }

    async fn pause_torrent(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();
        if let Some(gid) = self.find_live_gid(&h).await {
            let _ = self.process_mgr.client.pause(&gid).await;
        }
    }

    async fn verify_recheck(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();
        // Remove from active or waiting before re-adding with integrity check
        if let Some(gid) = self.find_live_gid(&h).await {
            let _ = self.process_mgr.client.remove(&gid).await;
        }
        self.start_or_resume(&h, true).await;
    }

    async fn add_torrent_path(&mut self, file_path_str: &str, tags: Vec<String>) {
        let clean_input = clean_path_str(&strip_quotes(file_path_str));
        let p = std::path::PathBuf::from(&clean_input);

        let path = if p.is_file() {
            p
        } else if self.base_dir.join(&clean_input).is_file() {
            self.base_dir.join(&clean_input)
        } else if AppStateStorage::torrent_meta_dir(&self.base_dir).join(&clean_input).is_file() {
            AppStateStorage::torrent_meta_dir(&self.base_dir).join(&clean_input)
        } else {
            let _ = self
                .worker_tx
                .send(WorkerMessage::ShowMessage {
                    title: "File Not Found".to_string(),
                    message: format!("Torrent file does not exist: {}", clean_input),
                    is_error: true,
                })
                .await;
            return;
        };

        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                let _ = self
                    .worker_tx
                    .send(WorkerMessage::ShowMessage {
                        title: "Read Error".to_string(),
                        message: format!("Failed to read torrent file: {}", e),
                        is_error: true,
                    })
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
                let _ = self
                    .worker_tx
                    .send(WorkerMessage::ShowMessage {
                        title: "Add Torrent Failed".to_string(),
                        message: format!("Failed to add torrent via RPC: {}", e),
                        is_error: true,
                    })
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
            .unwrap_or_else(|| {
                path.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| info_hash.clone())
            });

        // Archive the .torrent file and persist metadata
        let _ = archive_torrent_file(&path, &self.base_dir, &info_hash);

        let global = self.state.global_limits.clone();
        let mut new_meta =
            TorrentMetadata::new(info_hash.clone(), name.clone(), tags, &global);
        new_meta.awaiting_file_selection = true;
        self.state.torrents.insert(info_hash.clone(), new_meta);
        let _ = self.state.save(&self.base_dir);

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
                    gid: Some(gid),
                    files: selection_items,
                })
                .await;
        }
    }

    async fn add_torrent_magnet(&mut self, magnet_str: &str, tags: Vec<String>) {
        let clean_magnet = strip_quotes(magnet_str);
        if !clean_magnet.starts_with("magnet:") {
            let _ = self
                .worker_tx
                .send(WorkerMessage::ShowMessage {
                    title: "Invalid Magnet URI".to_string(),
                    message: "URI must begin with 'magnet:'".to_string(),
                    is_error: true,
                })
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
                let _ = self
                    .worker_tx
                    .send(WorkerMessage::ShowMessage {
                        title: "Add Magnet Failed".to_string(),
                        message: format!("Failed to add magnet via RPC: {}", e),
                        is_error: true,
                    })
                    .await;
                return;
            }
        };

        // Track pending tags keyed by GID
        self.pending_magnet_tags.insert(gid.clone(), tags.clone());

        // Also key by info-hash if extractable from the URI
        if let Some(hash) = extract_hash_from_magnet(&clean_magnet) {
            let h = hash.to_lowercase();
            self.pending_magnet_tags.insert(h, tags);
        }
    }

    async fn fetch_files_for_selection(&mut self, info_hash: &str) {
        let h = info_hash.to_lowercase();

        if let Some(gid) = self.find_live_gid(&h).await {
            if let Ok(files) = self.process_mgr.client.get_files(&gid).await {
                let saved_selected: Option<std::collections::HashSet<String>> = self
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
                        gid: Some(gid),
                        files: selection_items,
                    })
                    .await;
                return;
            }
        }

        let _ = self
            .worker_tx
            .send(WorkerMessage::ShowMessage {
                title: "File Selection Unavailable".to_string(),
                message:
                    "Torrent must be loaded in aria2c to inspect or modify file list. Press 's' to start/load it first."
                        .to_string(),
                is_error: false,
            })
            .await;
    }

    async fn apply_file_selection(&mut self, info_hash: &str, selected_indices: &str) {
        let h = info_hash.to_lowercase();
        if let Some(entry) = self.state.torrents.get_mut(&h) {
            entry.selected_files = selected_indices.to_string();
            entry.awaiting_file_selection = false;
            let _ = self.state.save(&self.base_dir);
        }

        if let Some(gid) = self.find_live_gid(&h).await {
            let mut opts = serde_json::Map::new();
            if !selected_indices.is_empty() {
                opts.insert(
                    "select-file".to_string(),
                    serde_json::json!(selected_indices),
                );
            }
            opts.insert("file-allocation".to_string(), serde_json::json!("none"));
            let _ = self
                .process_mgr
                .client
                .change_option(&gid, serde_json::Value::Object(opts))
                .await;
            let _ = self.process_mgr.client.unpause(&gid).await;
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
        let h = info_hash.to_lowercase();
        if let Some(entry) = self.state.torrents.get_mut(&h) {
            entry.max_download_limit = max_dl.clone();
            entry.max_upload_limit = max_ul.clone();
            entry.seed_ratio = ratio.clone();
            entry.seed_time = time.clone();
            let _ = self.state.save(&self.base_dir);
        }

        if let Some(gid) = self.find_live_gid(&h).await {
            let mut opts = serde_json::Map::new();
            opts.insert("max-download-limit".to_string(), serde_json::json!(max_dl));
            opts.insert("max-upload-limit".to_string(), serde_json::json!(max_ul));
            opts.insert("seed-ratio".to_string(), serde_json::json!(ratio));
            if time != "0" {
                opts.insert("seed-time".to_string(), serde_json::json!(time));
            }
            let _ = self
                .process_mgr
                .client
                .change_option(&gid, serde_json::Value::Object(opts))
                .await;
        }
    }

    async fn update_global_options(
        &mut self,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    ) {
        self.state.global_limits.max_overall_download_limit = max_dl.clone();
        self.state.global_limits.max_overall_upload_limit = max_ul.clone();
        self.state.global_limits.default_seed_ratio = ratio.clone();
        self.state.global_limits.default_seed_time = time.clone();
        let _ = self.state.save(&self.base_dir);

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
        if time != "0" {
            opts.insert("seed-time".to_string(), serde_json::json!(time));
        }
        let _ = self
            .process_mgr
            .client
            .change_global_option(serde_json::Value::Object(opts))
            .await;
    }

    async fn delete_torrent(&mut self, info_hash: &str, delete_files: bool) {
        let h = info_hash.to_lowercase();

        // Collect all GIDs for this torrent across active / waiting / stopped
        let mut gids_to_remove: Vec<(String, bool)> = Vec::new();
        if let Ok(active) = self.process_mgr.client.tell_active().await {
            for item in active {
                if item.info_hash.as_deref().map(|s| s.to_lowercase()) == Some(h.clone())
                    || item.gid == h
                {
                    gids_to_remove.push((item.gid, true));
                }
            }
        }
        if let Ok(waiting) = self.process_mgr.client.tell_waiting(0, 1000).await {
            for item in waiting {
                if item.info_hash.as_deref().map(|s| s.to_lowercase()) == Some(h.clone())
                    || item.gid == h
                {
                    gids_to_remove.push((item.gid, true));
                }
            }
        }
        if let Ok(stopped) = self.process_mgr.client.tell_stopped(0, 1000).await {
            for item in stopped {
                if item.info_hash.as_deref().map(|s| s.to_lowercase()) == Some(h.clone())
                    || item.gid == h
                {
                    gids_to_remove.push((item.gid, false));
                }
            }
        }

        for (gid, is_active_or_waiting) in gids_to_remove {
            if is_active_or_waiting {
                let _ = self.process_mgr.client.force_remove(&gid).await;
            }
            let _ = self.process_mgr.client.remove_download_result(&gid).await;
        }

        // Brief delay to let aria2 release file handles (especially on Windows)
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Delete payload files if requested
        if delete_files {
            let mut candidate_names: Vec<String> = Vec::new();
            if let Some(entry) = self.state.torrents.get(&h) {
                if !entry.name.is_empty() && !entry.name.starts_with("[Magnet]") {
                    candidate_names.push(entry.name.clone());
                }
            }
            let meta_dir = AppStateStorage::torrent_meta_dir(&self.base_dir);
            let torrent_file = meta_dir.join(format!("{}.torrent", h));
            if torrent_file.is_file() {
                if let Ok(bytes) = std::fs::read(&torrent_file) {
                    if let Some((_, bencode_name)) = parse_torrent_info(&bytes) {
                        if !bencode_name.is_empty() && !candidate_names.contains(&bencode_name) {
                            candidate_names.push(bencode_name);
                        }
                    }
                }
            }
            for name in candidate_names {
                if let Some(target) = safe_payload_path(&self.base_dir, &name) {
                    remove_path_with_retry(&target).await;
                }
                if let Some(aria2_control) = safe_payload_path(&self.base_dir, &format!("{}.aria2", name)) {
                    if aria2_control.is_file() {
                        let _ = std::fs::remove_file(&aria2_control);
                    }
                }
            }
        }

        // Remove the archived .torrent file and state entry
        let meta_dir = AppStateStorage::torrent_meta_dir(&self.base_dir);
        let torrent_file = meta_dir.join(format!("{}.torrent", h));
        if torrent_file.is_file() {
            let _ = std::fs::remove_file(&torrent_file);
        }
        let duplicate_in_base = self.base_dir.join(format!("{}.torrent", h));
        if duplicate_in_base.is_file() {
            let _ = std::fs::remove_file(&duplicate_in_base);
        }
        let aria2_control_hash = self.base_dir.join(format!("{}.aria2", h));
        if aria2_control_hash.is_file() {
            let _ = std::fs::remove_file(&aria2_control_hash);
        }
        self.state.torrents.remove(&h);
        let _ = self.state.save(&self.base_dir);
        self.state_dirty = false;
    }
}

/// Attempts to remove a file or directory, retrying up to 4 times on failure.
/// Uses async sleep so the executor is not blocked.
async fn remove_path_with_retry(path: &Path) {
    if !path.exists() {
        return;
    }
    for _ in 0..4 {
        let res = if path.is_dir() {
            tokio::fs::remove_dir_all(path).await
        } else {
            tokio::fs::remove_file(path).await
        };
        if res.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
