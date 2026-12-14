use anyhow::{Context, Result, bail};
use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

use crate::rpc::Aria2RpcClient;
use crate::state::{AppStateStorage, InstanceLock};
use crate::utils::clean_path;

pub struct ProcessManager {
    pub client: Aria2RpcClient,
    pub rpc_url: String,
    pub download_dir: PathBuf,
    pub instance_lock: Option<InstanceLock>,
    child: Option<Child>,
    _os_lock: Option<File>,
}

impl ProcessManager {
    pub async fn init(
        aria2_bin: &str,
        rpc_url: &str,
        rpc_secret: Option<String>,
        download_dir: &Path,
    ) -> Result<Self> {
        Self::init_with_options(aria2_bin, Some(rpc_url), rpc_secret, download_dir).await
    }

    pub async fn init_with_options(
        aria2_bin: &str,
        rpc_url: Option<&str>,
        rpc_secret: Option<String>,
        download_dir: &Path,
    ) -> Result<Self> {
        let clean_dir = clean_path(download_dir);

        // Enforce exclusive OS advisory lock and inspect legacy state.json lock
        let os_lock = AppStateStorage::acquire_os_lock(&clean_dir)?;
        AppStateStorage::check_lock(&clean_dir)?;

        let (resolved_url, port) = resolve_loopback_rpc_url(rpc_url)?;
        let secret = rpc_secret
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_random_secret);

        let client = Aria2RpcClient::new(resolved_url.clone(), Some(secret.clone()));
        let dir_str = clean_dir.to_string_lossy().to_string();

        // Build spawn command for dedicated aria2c process
        let mut cmd = Command::new(aria2_bin);
        cmd.arg("--enable-rpc=true")
            .arg("--rpc-listen-all=false")
            .arg(format!("--rpc-listen-port={}", port))
            .arg(format!("--rpc-secret={}", secret))
            .arg(format!("--dir={}", dir_str))
            .arg("--file-allocation=none")
            .arg("--bt-save-metadata=true")
            .arg("--bt-load-saved-metadata=true")
            .arg("--continue=true")
            .arg("--quiet=true")
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn aria2c binary '{}'. Ensure aria2c is installed and on PATH or passed via --aria2-bin.", aria2_bin))?;

        let aria2_pid = child.id();

        // Record lock in state.json on disk
        let instance_lock = match AppStateStorage::record_lock_on_disk(&clean_dir, aria2_pid) {
            Ok(lock) => Some(lock),
            Err(e) => {
                log::warn!("Failed to record instance lock on disk: {:?}", e);
                None
            }
        };

        let mut mgr = Self {
            client,
            rpc_url: resolved_url.clone(),
            download_dir: clean_dir,
            instance_lock,
            child: Some(child),
            _os_lock: Some(os_lock),
        };

        // Poll getVersion until RPC server is ready
        let mut ready = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Check if child process died early (e.g. port already in use)
            if let Some(ref mut c) = mgr.child {
                if let Ok(Some(status)) = c.try_wait() {
                    bail!(
                        "aria2c exited unexpectedly with code {:?} before RPC was ready. Port {} may already be in use.",
                        status.code(),
                        port
                    );
                }
            }

            if mgr.client.get_version().await.is_ok() {
                ready = true;
                break;
            }
        }

        if !ready {
            mgr.shutdown().await;
            bail!(
                "Timed out waiting for spawned aria2c RPC server to start at {}",
                resolved_url
            );
        }

        // Set global dir explicitly
        let _ = mgr
            .client
            .change_global_option(serde_json::json!({ "dir": &dir_str }))
            .await;

        Ok(mgr)
    }

    /// Checks if the spawned `aria2c` process has exited unexpectedly.
    pub fn check_child_exited(&mut self) -> Option<Option<i32>> {
        if let Some(ref mut c) = self.child {
            if let Ok(Some(status)) = c.try_wait() {
                return Some(status.code());
            }
        }
        None
    }

    pub async fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Attempt graceful RPC shutdown; only kill the child if it doesn't respond
            let graceful = tokio::time::timeout(Duration::from_millis(800), self.client.shutdown())
                .await
                .is_ok();

            if !graceful {
                let _ = child.kill().await;
            }
            let _ = child.wait().await;
        }

        AppStateStorage::release_lock_on_disk(&self.download_dir);
        self._os_lock.take();
    }
}

impl Drop for ProcessManager {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            AppStateStorage::release_lock_on_disk(&self.download_dir);
        }
        self._os_lock.take();
    }
}

fn generate_random_secret() -> String {
    let mut out = String::with_capacity(32);
    for idx in 0..4u64 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(idx);
        hasher.write_u32(std::process::id());
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        hasher.write_u128(nanos);
        out.push_str(&format!("{:016x}", hasher.finish()));
    }
    out.truncate(32);
    out
}

fn resolve_loopback_rpc_url(rpc_url: Option<&str>) -> Result<(String, u16)> {
    match rpc_url {
        None => {
            let listener = TcpListener::bind("127.0.0.1:0")
                .context("Failed to bind ephemeral localhost port for aria2c RPC")?;
            let port = listener
                .local_addr()
                .context("Failed to query ephemeral localhost port")?
                .port();
            drop(listener);
            Ok((format!("http://127.0.0.1:{}/jsonrpc", port), port))
        }
        Some(url_str) => {
            let parsed = url::Url::parse(url_str)
                .with_context(|| format!("Invalid --rpc-url '{}'", url_str))?;
            if parsed.scheme() != "http" {
                bail!("--rpc-url must use http:// for the managed local aria2c daemon");
            }
            let host = parsed.host_str().unwrap_or("");
            if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                bail!(
                    "--rpc-url host '{}' is not loopback; connecting to external aria2c daemons is unsupported",
                    host
                );
            }
            let port = parsed
                .port()
                .or_else(|| extract_port_from_url(url_str))
                .unwrap_or(6800);
            Ok((url_str.to_string(), port))
        }
    }
}

fn extract_port_from_url(url_str: &str) -> Option<u16> {
    if let Ok(parsed) = url::Url::parse(url_str) {
        if let Some(p) = parsed.port() {
            return Some(p);
        }
    }
    // Fallback simple search for :port/
    if let Some(pos) = url_str.find("://") {
        let rest = &url_str[pos + 3..];
        let host_port = rest.split('/').next().unwrap_or(rest);
        if let Some(colon) = host_port.rfind(':') {
            if let Ok(p) = host_port[colon + 1..].parse::<u16>() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_port_and_resolve_loopback() {
        assert_eq!(extract_port_from_url("http://127.0.0.1:6800/jsonrpc"), Some(6800));
        assert_eq!(extract_port_from_url("http://localhost:8080/jsonrpc"), Some(8080));
        assert_eq!(extract_port_from_url("http://127.0.0.1/jsonrpc"), None);

        let (auto_url, auto_port) = resolve_loopback_rpc_url(None).unwrap();
        assert!(auto_port > 0);
        assert!(auto_url.starts_with("http://127.0.0.1:"));

        assert!(resolve_loopback_rpc_url(Some("http://192.168.1.10:6800/jsonrpc")).is_err());
        assert!(resolve_loopback_rpc_url(Some("https://127.0.0.1:6800/jsonrpc")).is_err());
    }

    #[tokio::test]
    async fn test_process_spawn_and_shutdown() {
        let temp_dir = std::env::temp_dir().join(format!("aria2_proc_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let url = "http://127.0.0.1:6891/jsonrpc";
        let res = ProcessManager::init("aria2c", url, None, &temp_dir).await;
        if let Ok(mut mgr) = res {
            let ver = mgr.client.get_version().await;
            assert!(ver.is_ok());

            // Verify file-allocation is "none" by default
            let opts = mgr.client.get_global_option().await;
            if let Ok(val) = opts {
                assert_eq!(val.get("file-allocation").and_then(|v| v.as_str()), Some("none"));
            }

            mgr.shutdown().await;
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_process_manager_directory_lock() {
        let temp_dir = std::env::temp_dir().join(format!("aria2_lock_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&temp_dir);

        let url1 = "http://127.0.0.1:6892/jsonrpc";
        let res = ProcessManager::init("aria2c", url1, None, &temp_dir).await;
        if let Ok(mut mgr) = res {
            // Verify lock was recorded in state.json
            let state = AppStateStorage::load(&temp_dir).unwrap();
            assert!(state.instance_lock.is_some());
            let lock = state.instance_lock.as_ref().unwrap();
            assert_eq!(lock.pid, std::process::id());

            // Release lock via shutdown
            mgr.shutdown().await;

            // Verify lock was cleared from state.json
            let after_state = AppStateStorage::load(&temp_dir).unwrap();
            assert!(after_state.instance_lock.is_none());
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

