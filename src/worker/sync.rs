use super::AppWorker;
use crate::app::{TorrentItem, TorrentStatus, WorkerMessage};
use crate::rpc::DownloadStatus;
use crate::state::{archive_magnet, is_info_hash, TorrentMetadata};
use anyhow::Result;
use std::collections::HashMap;

impl DownloadStatus {
    /// A shared aria2 daemon may also contain HTTP, FTP or Metalink jobs.
    /// A missing info hash alone is not evidence of a magnet.
    pub(super) fn torrent_key(&self) -> Option<String> {
        self.info_hash
            .as_deref()
            .filter(|h| is_info_hash(h))
            .map(str::to_ascii_lowercase)
            .or_else(|| {
                self.bittorrent
                    .as_ref()
                    .map(|_| self.gid.to_ascii_lowercase())
            })
    }

    fn torrent_name(&self) -> Option<&str> {
        self.bittorrent
            .as_ref()?
            .info
            .as_ref()?
            .name
            .as_deref()
            .filter(|s| !s.is_empty())
    }

    fn is_metadata(&self) -> bool {
        self.followed_by.as_ref().is_some_and(|f| !f.is_empty())
            || self.info_hash.is_none()
            || self.bittorrent.as_ref().is_none_or(|bt| bt.info.is_none())
    }
}

impl AppWorker {
    pub(super) async fn sync_aria2_and_state(&mut self) -> Result<()> {
        let client = &self.process_mgr.client;
        let (active, waiting, stopped, stats, opts) = tokio::join!(
            client.tell_active(),
            client.tell_waiting(),
            client.tell_stopped(),
            client.get_global_stat(),
            client.get_global_option(),
        );
        let connected = active.is_ok() && waiting.is_ok() && stopped.is_ok() && stats.is_ok();
        let opts = opts.unwrap_or_default();
        let limits = self.state.global_limits.clone();
        let limit = |key: &str, fallback: String| {
            opts.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .unwrap_or(fallback)
        };

        // Never merge a partial poll. A stale stopped result could otherwise
        // replace a live download whose request failed.
        let mut live = HashMap::new();
        let mut magnets = Vec::new();
        if let (Ok(active), Ok(waiting), Ok(stopped)) = (active, waiting, stopped) {
            // Later results take priority over stopped history.
            for item in stopped.into_iter().chain(waiting).chain(active) {
                if let Some(key) = item.torrent_key() {
                    if item.is_metadata() {
                        magnets.push((key, item));
                    } else {
                        live.insert(key, item);
                    }
                } else if self.pending_magnet_tags.contains_key(&item.gid) {
                    magnets.push((item.gid.clone(), item));
                }
            }
        }

        // Match magnet parents to children already in this poll. A child may
        // first appear on the next tick, or have already left the daemon.
        let mut result = Ok(());
        for (_, magnet) in &magnets {
            let Some(children) = &magnet.followed_by else {
                continue;
            };
            for gid in children {
                let Some((hash, status)) = live.iter().find(|(_, d)| &d.gid == gid) else {
                    continue;
                };
                if let Err(e) = self.resolve_magnet(magnet, hash, status).await {
                    result = Err(e);
                }
            }
        }

        for (hash, item) in &live {
            if !self.state.torrents.contains_key(hash) {
                if let Err(e) = archive_magnet(&self.base_dir, hash) {
                    result = Err(e);
                    continue;
                }
                let tags = self.pending_magnet_tags.remove(hash).unwrap_or_default();
                let entry =
                    TorrentMetadata::new(hash, item.torrent_name().unwrap_or(hash), tags, &limits);
                self.state.torrents.insert(hash.clone(), entry);
            }
        }

        let mut items: Vec<_> = self
            .state
            .torrents
            .iter_mut()
            .map(|(hash, meta)| torrent_item(hash, meta, live.remove(hash)))
            .collect();

        for (key, magnet) in magnets {
            if magnet.followed_by.as_ref().is_some_and(|v| !v.is_empty())
                || !matches!(magnet.status.as_str(), "active" | "waiting" | "paused")
            {
                continue;
            }
            let tags = self
                .pending_magnet_tags
                .get(&magnet.gid)
                .or_else(|| self.pending_magnet_tags.get(&key))
                .cloned()
                .unwrap_or_default();
            let name = format!(
                "Magnet ({})",
                magnet.gid.chars().take(8).collect::<String>()
            );
            let mut meta = TorrentMetadata::new(&key, name, tags, &limits);
            let mut item = torrent_item(&key, &mut meta, Some(magnet));
            if item.status != TorrentStatus::Paused {
                item.status = TorrentStatus::FetchingMetadata;
            }
            items.push(item);
        }
        items.sort_by_cached_key(|a| a.name.to_lowercase());

        let _ = self
            .worker_tx
            .send(WorkerMessage::SyncUpdate {
                items,
                global_stat: stats.unwrap_or_default(),
                global_dl_limit: limit(
                    "max-overall-download-limit",
                    limits.max_overall_download_limit,
                ),
                global_ul_limit: limit("max-overall-upload-limit", limits.max_overall_upload_limit),
                default_seed_ratio: limits.default_seed_ratio,
                default_seed_time: limits.default_seed_time,
                rpc_connected: connected,
            })
            .await;
        result
    }

    async fn resolve_magnet(
        &mut self,
        magnet: &DownloadStatus,
        hash: &str,
        status: &DownloadStatus,
    ) -> Result<()> {
        archive_magnet(&self.base_dir, hash)?;
        let tags = self
            .pending_magnet_tags
            .remove(&magnet.gid)
            .or(self.pending_magnet_tags.remove(hash))
            .unwrap_or_default();
        let entry = self.state.torrents.entry(hash.into()).or_insert_with(|| {
            let mut entry = TorrentMetadata::new(
                hash,
                status.torrent_name().unwrap_or(hash),
                tags,
                &self.state.global_limits,
            );
            entry.awaiting_file_selection = true;
            entry
        });
        if entry.awaiting_file_selection {
            self.show_files(hash, &status.gid).await?;
        }
        self.process_mgr
            .client
            .remove_download_result(&magnet.gid)
            .await
    }
}

/// Use the same conversion for saved, newly discovered and live torrents.
fn torrent_item(
    hash: &str,
    meta: &mut TorrentMetadata,
    live: Option<DownloadStatus>,
) -> TorrentItem {
    let status = if let Some(d) = &live {
        if let Some(name) = d.torrent_name() {
            meta.name = name.to_owned();
        }
        if d.seeder || d.status == "complete" {
            meta.is_complete = true;
        } else if d.total_length > 0 {
            meta.is_complete = d.completed_length >= d.total_length;
        }
        TorrentStatus::from_aria2(
            &d.status,
            meta.is_complete,
            d.seeder,
            meta.awaiting_file_selection,
        )
    } else {
        TorrentStatus::StoppedSaved
    };
    let d = live.unwrap_or_default();
    TorrentItem {
        info_hash: hash.to_owned(),
        name: if meta.name.is_empty() {
            hash.to_owned()
        } else {
            meta.name.clone()
        },
        tags: meta.tags.clone(),
        size_bytes: d.total_length,
        completed_bytes: d.completed_length,
        uploaded_bytes: d.upload_length,
        download_speed: d.download_speed,
        upload_speed: d.upload_speed,
        status,
        selected_files: meta.selected_files.clone(),
        max_download_limit: meta.max_download_limit.clone(),
        max_upload_limit: meta.max_upload_limit.clone(),
        seed_ratio: meta.seed_ratio.clone(),
        seed_time: meta.seed_time.clone(),
        is_complete: meta.is_complete,
        error_message: d.error_message,
        num_seeders: d.num_seeders,
        connections: d.connections,
    }
}
