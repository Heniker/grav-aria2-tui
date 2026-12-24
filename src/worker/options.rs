use super::AppWorker;
use crate::state::GlobalLimitsConfig;
use anyhow::{Context, Result};
use serde_json::json;

impl AppWorker {
    pub(super) async fn update_torrent_options(
        &mut self,
        hash: &str,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    ) -> Result<()> {
        let (max_dl, max_ul, ratio, time) = normalize_options(max_dl, max_ul, ratio, time);
        if let Some(item) = self.find_live_download(hash).await? {
            self.process_mgr
                .client
                .change_option(
                    &item.gid,
                    json!({
                        "max-download-limit": max_dl,
                        "max-upload-limit": max_ul,
                        "seed-ratio": ratio,
                        "seed-time": rpc_seed_time(&time),
                    }),
                )
                .await
                .context("aria2 rejected torrent options")?;
        }
        let entry = self
            .state
            .torrents
            .get_mut(hash)
            .context("Waiting for torrent metadata")?;
        entry.max_download_limit = max_dl;
        entry.max_upload_limit = max_ul;
        entry.seed_ratio = ratio;
        entry.seed_time = time;
        Ok(())
    }

    pub(super) async fn update_global_options(
        &mut self,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    ) -> Result<()> {
        let (dl, ul, ratio, time) = normalize_options(max_dl, max_ul, ratio, time);
        let limits = GlobalLimitsConfig {
            max_overall_download_limit: dl,
            max_overall_upload_limit: ul,
            default_seed_ratio: ratio,
            default_seed_time: time,
        };
        self.send_limits(&limits)
            .await
            .context("aria2 rejected global options")?;
        self.state.global_limits = limits;
        Ok(())
    }

    pub(super) async fn apply_global_limits_to_aria2(&self) -> Result<()> {
        self.send_limits(&self.state.global_limits).await
    }

    async fn send_limits(&self, limits: &GlobalLimitsConfig) -> Result<()> {
        self.process_mgr
            .client
            .change_global_option(json!({
                "max-overall-download-limit": limits.max_overall_download_limit,
                "max-overall-upload-limit": limits.max_overall_upload_limit,
                "seed-ratio": limits.default_seed_ratio,
                "seed-time": rpc_seed_time(&limits.default_seed_time),
            }))
            .await
    }
}

// An empty seed-time means unlimited in aria2. A literal "0" stops immediately.
fn rpc_seed_time(time: &str) -> &str {
    if time == "0" {
        ""
    } else {
        time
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
