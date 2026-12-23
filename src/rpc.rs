use anyhow::{bail, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Keys requested from aria2 for status polling.
/// Omitting `files` avoids serializing thousands of file entries every second for large torrents.
const STATUS_KEYS: &[&str] = &[
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "uploadLength",
    "downloadSpeed",
    "uploadSpeed",
    "infoHash",
    "numSeeders",
    "seeder",
    "connections",
    "errorMessage",
    "followedBy",
    "bittorrent",
];

#[derive(Debug, Clone, Deserialize)]
pub struct VersionInfo {
    #[allow(dead_code)]
    pub version: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GlobalStat {
    #[serde(rename = "downloadSpeed", default, deserialize_with = "from_string")]
    pub download_speed: u64,
    #[serde(rename = "uploadSpeed", default, deserialize_with = "from_string")]
    pub upload_speed: u64,
}

// aria2 serializes counters and booleans as JSON strings.
fn from_string<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: std::fmt::Display,
{
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BittorrentInfo {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BittorrentStatus {
    pub info: Option<BittorrentInfo>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FileInfo {
    pub index: String,
    pub path: String,
    #[serde(deserialize_with = "from_string")]
    pub length: u64,
    #[serde(default, deserialize_with = "from_string")]
    pub selected: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct DownloadStatus {
    pub gid: String,
    pub status: String,
    #[serde(rename = "totalLength", default, deserialize_with = "from_string")]
    pub total_length: u64,
    #[serde(rename = "completedLength", default, deserialize_with = "from_string")]
    pub completed_length: u64,
    #[serde(rename = "uploadLength", default, deserialize_with = "from_string")]
    pub upload_length: u64,
    #[serde(rename = "downloadSpeed", default, deserialize_with = "from_string")]
    pub download_speed: u64,
    #[serde(rename = "uploadSpeed", default, deserialize_with = "from_string")]
    pub upload_speed: u64,
    #[serde(rename = "infoHash")]
    pub info_hash: Option<String>,
    #[serde(rename = "numSeeders")]
    pub num_seeders: Option<String>,
    #[serde(default, deserialize_with = "from_string")]
    pub seeder: bool,
    pub connections: Option<String>,
    #[serde(rename = "errorMessage")]
    pub error_message: Option<String>,
    #[serde(rename = "followedBy")]
    pub followed_by: Option<Vec<String>>,
    pub bittorrent: Option<BittorrentStatus>,
}

#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    id: String,
    method: String,
    params: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse<T> {
    pub result: Option<T>,
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

pub struct Aria2RpcClient {
    client: Client,
    rpc_url: String,
    rpc_secret: Option<String>,
    req_counter: AtomicU64,
}

impl Aria2RpcClient {
    pub fn new(rpc_url: String, rpc_secret: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .context("Failed to initialize HTTP client for aria2 RPC")?;
        Ok(Self {
            client,
            rpc_url,
            rpc_secret,
            req_counter: AtomicU64::new(1),
        })
    }

    async fn call_rpc<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        mut params: Vec<Value>,
    ) -> Result<T> {
        if let Some(secret) = &self.rpc_secret {
            params.insert(0, json!(format!("token:{}", secret)));
        }

        let id = self.req_counter.fetch_add(1, Ordering::Relaxed).to_string();
        let payload = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params,
        };

        let response = self
            .client
            .post(&self.rpc_url)
            .json(&payload)
            .send()
            .await
            .with_context(|| {
                format!(
                    "Failed to send RPC request '{}' to {}",
                    method, self.rpc_url
                )
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            bail!("HTTP error {} from aria2 RPC: {}", status, text);
        }

        let rpc_res: JsonRpcResponse<T> = response
            .json()
            .await
            .with_context(|| format!("Failed to parse RPC response for '{}'", method))?;

        if let Some(err) = rpc_res.error {
            bail!(
                "aria2 RPC error ({}) for '{}': {}",
                err.code,
                method,
                err.message
            );
        }

        match rpc_res.result {
            Some(res) => Ok(res),
            None => bail!(
                "aria2 RPC response for '{}' had neither result nor error",
                method
            ),
        }
    }

    pub async fn get_version(&self) -> Result<VersionInfo> {
        self.call_rpc("aria2.getVersion", vec![]).await
    }

    pub async fn change_global_option(&self, options: Value) -> Result<()> {
        let _: String = self
            .call_rpc("aria2.changeGlobalOption", vec![options])
            .await?;
        Ok(())
    }

    pub async fn get_global_option(&self) -> Result<Value> {
        self.call_rpc("aria2.getGlobalOption", vec![]).await
    }

    pub async fn get_global_stat(&self) -> Result<GlobalStat> {
        self.call_rpc("aria2.getGlobalStat", vec![]).await
    }

    pub async fn add_torrent(&self, bytes: &[u8], mut options: Value) -> Result<String> {
        use base64::Engine;

        // We archive by info hash. aria2 defaults to writing a second .torrent
        // named after the hash of the entire upload into the payload directory.
        // Scope this to our own uploads, including on a shared daemon.
        options["rpc-save-upload-metadata"] = json!("false");
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        self.call_rpc(
            "aria2.addTorrent",
            vec![Value::String(encoded), json!([]), options],
        )
        .await
    }

    pub async fn add_uri(&self, uris: Vec<String>, options: Value) -> Result<String> {
        self.call_rpc("aria2.addUri", vec![json!(uris), options])
            .await
    }

    pub async fn tell_active(&self) -> Result<Vec<DownloadStatus>> {
        self.call_rpc("aria2.tellActive", vec![json!(STATUS_KEYS)])
            .await
    }

    async fn list_downloads(&self, method: &str) -> Result<Vec<DownloadStatus>> {
        const PAGE_SIZE: usize = 1000;
        let mut downloads = Vec::new();
        loop {
            let page: Vec<DownloadStatus> = self
                .call_rpc(
                    method,
                    vec![json!(downloads.len()), json!(PAGE_SIZE), json!(STATUS_KEYS)],
                )
                .await?;
            let last = page.len() < PAGE_SIZE;
            downloads.extend(page);
            if last {
                return Ok(downloads);
            }
        }
    }

    pub async fn tell_waiting(&self) -> Result<Vec<DownloadStatus>> {
        self.list_downloads("aria2.tellWaiting").await
    }

    pub async fn tell_stopped(&self) -> Result<Vec<DownloadStatus>> {
        self.list_downloads("aria2.tellStopped").await
    }

    #[cfg(test)]
    pub async fn tell_status(&self, gid: &str) -> Result<DownloadStatus> {
        self.call_rpc("aria2.tellStatus", vec![json!(gid), json!(STATUS_KEYS)])
            .await
    }

    pub async fn get_files(&self, gid: &str) -> Result<Vec<FileInfo>> {
        self.call_rpc("aria2.getFiles", vec![json!(gid)]).await
    }

    pub async fn change_option(&self, gid: &str, options: Value) -> Result<()> {
        let _: String = self
            .call_rpc("aria2.changeOption", vec![json!(gid), options])
            .await?;
        Ok(())
    }

    pub async fn pause(&self, gid: &str) -> Result<()> {
        let _: String = self.call_rpc("aria2.pause", vec![json!(gid)]).await?;
        Ok(())
    }

    pub async fn unpause(&self, gid: &str) -> Result<()> {
        let _: String = self.call_rpc("aria2.unpause", vec![json!(gid)]).await?;
        Ok(())
    }

    pub async fn force_remove(&self, gid: &str) -> Result<()> {
        let _: String = self.call_rpc("aria2.forceRemove", vec![json!(gid)]).await?;
        Ok(())
    }

    pub async fn remove_download_result(&self, gid: &str) -> Result<()> {
        let _: String = self
            .call_rpc("aria2.removeDownloadResult", vec![json!(gid)])
            .await?;
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        let _: String = self.call_rpc("aria2.shutdown", vec![]).await?;
        Ok(())
    }

    pub async fn force_shutdown(&self) -> Result<()> {
        let _: String = self.call_rpc("aria2.forceShutdown", vec![]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_daemon;

    #[tokio::test]
    async fn waiting_list_includes_results_after_first_page() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut mgr, _) = test_daemon(tmp.path()).await;
        let calls: Vec<_> = (0..1001)
            .map(|n| {
                json!({
                    "methodName": "aria2.addUri",
                    "params": [[format!("http://127.0.0.1:1/{n}")], {"pause":"true"}]
                })
            })
            .collect();
        let gids: Vec<Vec<String>> = mgr
            .client
            .call_rpc("system.multicall", vec![Value::Array(calls)])
            .await
            .unwrap();
        let waiting = mgr.client.tell_waiting().await.unwrap();
        assert_eq!(waiting.len(), 1001);
        assert_eq!(waiting[1000].gid, gids[1000][0]);
        mgr.shutdown().await;
    }
}
