use super::AppWorker;
use crate::app::{FileSelectionItem, WorkerMessage};
use crate::rpc::DownloadStatus;
use crate::state::{
    archive_magnet, archive_path, archive_torrent, manifest::Manifest, parse_torrent_info,
    NewTorrentCandidate, TorrentMetadata,
};
use crate::utils::extract_hash_from_magnet;
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;

impl AppWorker {
    /// A failed lookup must never be mistaken for a stopped torrent.
    async fn live_downloads(&self) -> Result<HashMap<String, DownloadStatus>> {
        let client = &self.process_mgr.client;
        let (active, waiting) = tokio::try_join!(client.tell_active(), client.tell_waiting())?;
        Ok(waiting
            .into_iter()
            .chain(active)
            .filter_map(|d| d.torrent_key().map(|key| (key, d)))
            .collect())
    }

    pub(super) async fn find_live_download(&self, hash: &str) -> Result<Option<DownloadStatus>> {
        Ok(self.live_downloads().await?.remove(hash))
    }

    pub(super) async fn toggle_start_pause(&mut self, hash: &str) -> Result<()> {
        match self.find_live_download(hash).await? {
            Some(item) if item.status == "paused" => self.resume(hash, &item.gid).await,
            Some(item) => self.process_mgr.client.pause(&item.gid).await,
            None => self.start_archives(vec![hash.into()]).await,
        }
    }

    async fn resume(&mut self, hash: &str, gid: &str) -> Result<()> {
        self.process_mgr.client.unpause(gid).await?;
        if let Some(entry) = self.state.torrents.get_mut(hash) {
            entry.awaiting_file_selection = false;
        }
        Ok(())
    }

    pub(super) async fn batch_start(&mut self, hashes: Vec<String>) -> Result<()> {
        let live = self.live_downloads().await?;
        let mut stopped = Vec::new();
        let mut errors = Vec::new();
        for hash in hashes {
            match live.get(&hash) {
                Some(item) if item.status == "paused" => {
                    if let Err(e) = self.resume(&hash, &item.gid).await {
                        errors.push(e);
                    }
                }
                None => stopped.push(hash),
                _ => {}
            }
        }
        if let Err(e) = self.start_archives(stopped).await {
            errors.push(e);
        }
        report_failures(errors)
    }

    pub(super) async fn batch_pause(&self, hashes: Vec<String>) -> Result<()> {
        let live = self.live_downloads().await?;
        let mut errors = Vec::new();
        for hash in hashes {
            if let Some(item) = live.get(&hash).filter(|d| d.status != "paused") {
                if let Err(e) = self.process_mgr.client.pause(&item.gid).await {
                    errors.push(e);
                }
            }
        }
        report_failures(errors)
    }

    pub(super) async fn import_torrents(
        &mut self,
        torrents: Vec<NewTorrentCandidate>,
        start: bool,
    ) -> Result<()> {
        let mut imported = Vec::new();
        let mut errors = Vec::new();
        for candidate in torrents {
            let hash = candidate.info_hash;
            let result = fs::read(&candidate.file_path)
                .with_context(|| format!("Cannot read {:?}", candidate.file_path))
                .and_then(|bytes| archive_torrent(&bytes, &self.base_dir, &hash));
            if let Err(e) = result {
                errors.push(e);
                continue;
            }
            if !self.state.torrents.contains_key(&hash) {
                let meta =
                    TorrentMetadata::new(&hash, candidate.name, vec![], &self.state.global_limits);
                self.state.torrents.insert(hash.clone(), meta);
                imported.push(hash);
            }
        }
        if start {
            if let Err(e) = self.start_archives(imported).await {
                errors.push(e);
            }
        }
        report_failures(errors)
    }

    /// Index stopped results once for the entire batch, even when importing many torrents.
    async fn start_archives(&mut self, hashes: Vec<String>) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let mut history: HashMap<String, Vec<String>> = HashMap::new();
        for item in self.process_mgr.client.tell_stopped().await? {
            if let Some(key) = item.torrent_key() {
                history.entry(key).or_default().push(item.gid);
            }
        }
        let mut errors = Vec::new();
        for hash in hashes {
            let gids = history.remove(&hash).unwrap_or_default();
            if let Err(e) = self.start_archive(&hash, &gids, false).await {
                errors.push(e.context(format!("Could not start {hash}")));
            }
        }
        report_failures(errors)
    }

    pub(super) async fn verify_recheck(&mut self, hash: &str) -> Result<()> {
        self.start_archive(hash, &[], true).await
    }

    async fn start_archive(&mut self, hash: &str, history: &[String], verify: bool) -> Result<()> {
        let path = archive_path(&self.base_dir, hash)?;
        let bytes = fs::read(&path).with_context(|| format!("Cannot read {path:?}"))?;
        ensure!(
            parse_torrent_info(&bytes).is_some_and(|(h, _)| h == hash),
            "Archive info hash mismatch"
        );
        let meta = self.state.torrents.get(hash).context("Unknown torrent")?;
        let mut opts = json!({"dir": self.base_dir, "file-allocation": "none"});
        for (key, value) in [
            ("select-file", &meta.selected_files),
            ("max-download-limit", &meta.max_download_limit),
            ("max-upload-limit", &meta.max_upload_limit),
            ("seed-ratio", &meta.seed_ratio),
            ("seed-time", &meta.seed_time),
        ] {
            if !value.is_empty() && (value != "0" || key == "seed-ratio") {
                opts[key] = json!(value);
            }
        }

        // A previously complete payload might be gone or truncated since shutdown.
        let fast_resume = !verify
            && meta.is_complete
            && Manifest::parse(&self.base_dir, hash, &bytes).is_ok_and(|m| {
                m.files.iter().all(|(path, len)| {
                    path.symlink_metadata()
                        .is_ok_and(|info| info.is_file() && info.len() == *len)
                })
            });
        if fast_resume {
            opts["bt-seed-unverified"] = json!("true");
        } else if verify || meta.is_complete {
            opts["check-integrity"] = json!("true");
        }

        if verify {
            self.detach_torrent(hash, None).await?;
        } else {
            for gid in history {
                self.process_mgr.client.remove_download_result(gid).await?;
            }
        }
        self.process_mgr.client.add_torrent(&bytes, opts).await?;
        if let Some(entry) = self.state.torrents.get_mut(hash) {
            entry.is_complete = fast_resume;
            entry.awaiting_file_selection = false;
        }
        Ok(())
    }

    pub(super) async fn add_torrent_path(&mut self, path: &str, tags: Vec<String>) -> Result<()> {
        let bytes = fs::read(path).with_context(|| format!("Cannot read {path}"))?;
        let (hash, name) = parse_torrent_info(&bytes).context("Invalid torrent metadata")?;
        archive_torrent(&bytes, &self.base_dir, &hash)?;
        self.add_paused(&bytes, hash, name, tags).await
    }

    async fn add_paused(
        &mut self,
        bytes: &[u8],
        hash: String,
        name: String,
        tags: Vec<String>,
    ) -> Result<()> {
        let opts = json!({"dir": self.base_dir, "pause": "true", "file-allocation": "none"});
        let gid = self.process_mgr.client.add_torrent(bytes, opts).await?;
        let entry = self.state.torrents.entry(hash.clone()).or_insert_with(|| {
            TorrentMetadata::new(&hash, name, vec![], &self.state.global_limits)
        });
        if !tags.is_empty() {
            entry.tags = tags;
        }
        entry.awaiting_file_selection = true;
        self.show_files(&hash, &gid).await
    }

    pub(super) async fn add_torrent_magnet(
        &mut self,
        magnet: &str,
        tags: Vec<String>,
    ) -> Result<()> {
        let hash = extract_hash_from_magnet(magnet);
        // With a cache hit aria2 skips metadata resolution (and pause-metadata).
        // Use the same paused upload and picker as a local .torrent instead.
        if let Some(key) = &hash {
            archive_magnet(&self.base_dir, key)?;
            let path = archive_path(&self.base_dir, key)?;
            if path.try_exists()? {
                let bytes = fs::read(&path)?;
                let (found, name) = parse_torrent_info(&bytes).context("Invalid magnet cache")?;
                ensure!(&found == key, "Cached metadata does not match the magnet");
                return self.add_paused(&bytes, found, name, tags).await;
            }
        }
        let opts = json!({
            "dir": self.base_dir, "bt-save-metadata": "true", "bt-load-saved-metadata": "false",
            "pause-metadata": "true", "file-allocation": "none",
        });
        let gid = self
            .process_mgr
            .client
            .add_uri(vec![magnet.to_owned()], opts)
            .await?;
        self.pending_magnet_tags.insert(gid, tags.clone());
        if let Some(hash) = hash {
            self.pending_magnet_tags.insert(hash, tags);
        }
        Ok(())
    }

    pub(super) async fn show_files(&self, hash: &str, gid: &str) -> Result<()> {
        let files = self.process_mgr.client.get_files(gid).await?;
        let saved = self
            .state
            .torrents
            .get(hash)
            .map(|m| &m.selected_files)
            .filter(|s| !s.is_empty())
            .map(|s| s.split(',').map(str::trim).collect::<HashSet<_>>());
        let files = files
            .into_iter()
            .map(|f| FileSelectionItem {
                selected: saved
                    .as_ref()
                    .map_or(f.selected, |set| set.contains(f.index.as_str())),
                index: f.index,
                path: f.path,
                length: f.length,
            })
            .collect();
        self.worker_tx
            .send(WorkerMessage::FilesLoaded {
                info_hash: hash.into(),
                files,
            })
            .await?;
        Ok(())
    }

    pub(super) async fn fetch_files_for_selection(&self, hash: &str) -> Result<()> {
        let live = self
            .find_live_download(hash)
            .await?
            .context("Press 's' to load this torrent before choosing files.")?;
        self.show_files(hash, &live.gid).await
    }

    pub(super) async fn apply_file_selection(&mut self, hash: &str, selected: &str) -> Result<()> {
        ensure!(
            !selected.is_empty(),
            "Select at least one file to start downloading."
        );
        let item = self
            .find_live_download(hash)
            .await?
            .context("Torrent is no longer loaded")?;
        let opts = json!({"select-file": selected, "file-allocation": "none"});
        self.process_mgr
            .client
            .change_option(&item.gid, opts)
            .await?;
        if let Some(entry) = self.state.torrents.get_mut(hash) {
            entry.selected_files = selected.into();
            entry.is_complete = false;
        }
        if item.status == "paused" {
            self.resume(hash, &item.gid).await?;
        }
        Ok(())
    }
}

// Keep processing independent batch items, but don't bury the user in dialogs.
fn report_failures(errors: Vec<anyhow::Error>) -> Result<()> {
    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.into_iter().next().unwrap()),
        n => bail!("{n} operations failed. First error: {:#}", errors[0]),
    }
}
