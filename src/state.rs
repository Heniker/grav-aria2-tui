use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::utils::{clean_path, is_process_alive, safe_payload_path, terminate_process};

fn default_zero() -> String {
    "0".to_string()
}

fn default_seed_ratio() -> String {
    "1.0".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalLimitsConfig {
    #[serde(default = "default_zero")]
    pub max_overall_download_limit: String,
    #[serde(default = "default_zero")]
    pub max_overall_upload_limit: String,
    #[serde(default = "default_seed_ratio")]
    pub default_seed_ratio: String,
    #[serde(default = "default_zero")]
    pub default_seed_time: String,
}

impl Default for GlobalLimitsConfig {
    fn default() -> Self {
        Self {
            max_overall_download_limit: "0".to_string(),
            max_overall_upload_limit: "0".to_string(),
            default_seed_ratio: "1.0".to_string(),
            default_seed_time: "0".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentMetadata {
    pub info_hash: String,
    pub name: String,
    #[serde(default)]
    pub torrent_filename: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub selected_files: String,
    #[serde(default = "default_zero")]
    pub max_download_limit: String,
    #[serde(default = "default_zero")]
    pub max_upload_limit: String,
    #[serde(default = "default_seed_ratio")]
    pub seed_ratio: String,
    #[serde(default = "default_zero")]
    pub seed_time: String,
    #[serde(default)]
    pub is_complete: bool,
    #[serde(default)]
    pub awaiting_file_selection: bool,
}

impl TorrentMetadata {
    /// Creates a new entry with sane defaults derived from the global configuration.
    pub fn new(
        info_hash: impl Into<String>,
        name: impl Into<String>,
        tags: Vec<String>,
        global: &GlobalLimitsConfig,
    ) -> Self {
        let hash = info_hash.into();
        Self {
            torrent_filename: format!("{}.torrent", hash),
            info_hash: hash,
            name: name.into(),
            tags,
            selected_files: String::new(),
            max_download_limit: "0".into(),
            max_upload_limit: "0".into(),
            seed_ratio: global.default_seed_ratio.clone(),
            seed_time: global.default_seed_time.clone(),
            is_complete: false,
            awaiting_file_selection: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceLock {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aria2_pid: Option<u32>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppStateStorage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_lock: Option<InstanceLock>,
    #[serde(default)]
    pub global_limits: GlobalLimitsConfig,
    #[serde(default)]
    pub torrents: HashMap<String, TorrentMetadata>,
}

#[derive(Debug, Clone)]
pub struct NewTorrentCandidate {
    pub info_hash: String,
    pub name: String,
    #[allow(dead_code)]
    pub file_path: PathBuf,
    pub selected: bool,
}

#[derive(Debug, Default)]
pub struct StartupScanResult {
    #[allow(dead_code)]
    pub pruned_torrents: Vec<(String, String)>,
    pub new_untracked: Vec<NewTorrentCandidate>,
}

/// Checks if payload files or directory for a torrent exist in base_dir
pub fn check_torrent_payload_exists(base_dir: &Path, name: &str, info_hash: &str) -> bool {
    // 1. Check using entry name
    if !name.is_empty() && !name.starts_with("[Magnet]") {
        let p = base_dir.join(name);
        if p.exists() {
            return true;
        }
    }

    // 2. Check using bencoded name from .torrent file if available
    let meta_dir = AppStateStorage::torrent_meta_dir(base_dir);
    let torrent_file = meta_dir.join(format!("{}.torrent", info_hash.to_lowercase()));
    if torrent_file.is_file() {
        if let Ok(bytes) = fs::read(&torrent_file) {
            if let Some((_, bencode_name)) = parse_torrent_info(&bytes) {
                if !bencode_name.is_empty() {
                    let p = base_dir.join(&bencode_name);
                    if p.exists() {
                        return true;
                    }
                }
            }
        }
    }

    false
}

impl AppStateStorage {
    pub fn state_file_path(base_dir: &Path) -> PathBuf {
        base_dir.join(".torrent").join("state.json")
    }

    pub fn torrent_meta_dir(base_dir: &Path) -> PathBuf {
        base_dir.join(".torrent")
    }

    pub fn load(base_dir: &Path) -> Result<Self> {
        let meta_dir = Self::torrent_meta_dir(base_dir);
        if !meta_dir.exists() {
            fs::create_dir_all(&meta_dir)
                .with_context(|| format!("Failed to create .torrent metadata dir {:?}", meta_dir))?;
        }

        let path = Self::state_file_path(base_dir);
        if !path.exists() {
            let state = AppStateStorage::default();
            let _ = state.save(base_dir);
            return Ok(state);
        }

        let data = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read state file {:?}", path))?;
        let state: AppStateStorage = serde_json::from_str(&data)
            .with_context(|| format!("Failed to parse state file {:?}", path))?;

        Ok(state)
    }

    pub fn save(&self, base_dir: &Path) -> Result<()> {
        let meta_dir = Self::torrent_meta_dir(base_dir);
        if !meta_dir.exists() {
            fs::create_dir_all(&meta_dir)
                .with_context(|| format!("Failed to create .torrent metadata dir {:?}", meta_dir))?;
        }

        let path = Self::state_file_path(base_dir);
        let tmp_path = base_dir.join(".torrent").join("state.json.tmp");

        let json = serde_json::to_string_pretty(self)
            .context("Failed to serialize app state to JSON")?;

        fs::write(&tmp_path, json)
            .with_context(|| format!("Failed to write temporary state file {:?}", tmp_path))?;

        if let Err(e) = fs::rename(&tmp_path, &path) {
            // On Windows rename fails if target exists in some cases, so fallback to copy/remove
            let _ = fs::copy(&tmp_path, &path);
            let _ = fs::remove_file(&tmp_path);
            log::debug!("Used fallback save for state.json: {:?}", e);
        }

        Ok(())
    }

    /// Checks if an active instance of the application is currently running in `base_dir`.
    /// Returns Ok(()) if no active lock exists or if a stale lock was detected and cleaned up.
    /// Returns Err if another living process currently holds the lock.
    pub fn check_lock(base_dir: &Path) -> Result<()> {
        let path = Self::state_file_path(base_dir);
        if !path.exists() {
            return Ok(());
        }

        let data = match fs::read_to_string(&path) {
            Ok(d) => d,
            Err(_) => return Ok(()),
        };

        let state: AppStateStorage = match serde_json::from_str(&data) {
            Ok(s) => s,
            Err(_) => return Ok(()),
        };

        if let Some(ref lock) = state.instance_lock {
            let current_pid = std::process::id();
            if lock.pid != current_pid {
                if is_process_alive(lock.pid) {
                    anyhow::bail!(
                        "Another instance of grav-aria2-tui is already running in {:?} (PID: {}, aria2c PID: {:?})",
                        base_dir,
                        lock.pid,
                        lock.aria2_pid
                    );
                } else {
                    log::warn!(
                        "Detected stale instance lock from dead process (PID: {}). Reclaiming lock.",
                        lock.pid
                    );
                    if let Some(apid) = lock.aria2_pid {
                        if is_process_alive(apid) {
                            log::warn!("Terminating orphaned aria2c process (PID: {}).", apid);
                            terminate_process(apid);
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Records an instance lock on disk for `base_dir`, binding the current process ID and optional aria2c PID.
    /// Fails if another living process currently holds the lock.
    pub fn record_lock_on_disk(base_dir: &Path, aria2_pid: Option<u32>) -> Result<InstanceLock> {
        Self::check_lock(base_dir)?;

        let mut state = Self::load(base_dir).unwrap_or_default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let lock = InstanceLock {
            pid: std::process::id(),
            aria2_pid,
            created_at: now,
        };

        state.instance_lock = Some(lock.clone());
        state.save(base_dir)?;
        Ok(lock)
    }

    /// Releases any instance lock on disk for `base_dir` if owned by the current process.
    pub fn release_lock_on_disk(base_dir: &Path) {
        let path = Self::state_file_path(base_dir);
        if !path.exists() {
            return;
        }

        if let Ok(mut state) = Self::load(base_dir) {
            if let Some(ref lock) = state.instance_lock {
                if lock.pid == std::process::id() {
                    state.instance_lock = None;
                    let _ = state.save(base_dir);
                }
            }
        }
    }

    /// Acquires an instance lock for this AppStateStorage instance and persists it to disk.
    #[allow(dead_code)]
    pub fn acquire_instance_lock(
        &mut self,
        base_dir: &Path,
        aria2_pid: Option<u32>,
    ) -> Result<InstanceLock> {
        let lock = Self::record_lock_on_disk(base_dir, aria2_pid)?;
        self.instance_lock = Some(lock.clone());
        Ok(lock)
    }

    /// Releases this instance's lock and updates state on disk.
    pub fn release_instance_lock(&mut self, base_dir: &Path) -> Result<()> {
        self.instance_lock = None;
        self.save(base_dir)?;
        Ok(())
    }

    /// Locates or restores the canonical .torrent file for the given info_hash.
    /// Checks <base_dir>/.torrent/<hash>.torrent, moves saved metadata if in base_dir,
    /// or restores from entry.torrent_filename if present.
    pub fn find_or_restore_torrent_file(&self, base_dir: &Path, info_hash: &str) -> Option<PathBuf> {
        let h = info_hash.to_lowercase();
        let meta_dir = Self::torrent_meta_dir(base_dir);
        let canonical = meta_dir.join(format!("{}.torrent", h));

        if canonical.is_file() {
            // Clean up any duplicate sitting in base_dir
            let dup = base_dir.join(format!("{}.torrent", h));
            if dup.is_file() {
                let _ = fs::remove_file(&dup);
            }
            return Some(canonical);
        }

        if let Some(dest) = detect_and_move_saved_metadata(base_dir, &h) {
            return Some(dest);
        }

        if let Some(entry) = self.torrents.get(&h) {
            if !entry.torrent_filename.is_empty() {
                let alt = meta_dir.join(&entry.torrent_filename);
                if alt.is_file() {
                    let _ = archive_torrent_file(&alt, base_dir, &h);
                    if canonical.is_file() {
                        return Some(canonical);
                    }
                }
            }
        }

        None
    }

    /// Synchronizes on startup:
    /// 1. If torrent was marked complete in state & .torrent exists, but no payload files detected: delete .torrent file and remove from state.
    /// 2. Incomplete, paused, or awaiting-selection torrents are safely preserved.
    /// 3. If new .torrent files exist in .torrent/ that are not in state: returns them as untracked candidates to prompt the user.
    pub fn sync_on_startup(&mut self, base_dir: &Path) -> Result<StartupScanResult> {
        let mut pruned = Vec::new();
        let mut to_remove = Vec::new();
        let meta_dir = Self::torrent_meta_dir(base_dir);

        // 1. Scan existing torrents in state
        for (hash, entry) in &self.torrents {
            let h = hash.to_lowercase();
            let torrent_file = self.find_or_restore_torrent_file(base_dir, &h);
            let torrent_exists = torrent_file.as_ref().is_some_and(|p| p.is_file());
            let payload_exists = check_torrent_payload_exists(base_dir, &entry.name, hash);

            // Only completed downloads whose payload was removed by user are pruned.
            // Never prune incomplete downloads, unstarted torrents, or torrents awaiting file selection!
            let should_prune_complete = entry.is_complete && !entry.awaiting_file_selection;

            if torrent_exists && !payload_exists && should_prune_complete {
                // Completed payload deleted by user -> remove .torrent file and state
                if let Some(tf) = torrent_file {
                    let _ = fs::remove_file(&tf);
                }
                let duplicate_in_base = base_dir.join(format!("{}.torrent", h));
                if duplicate_in_base.is_file() {
                    let _ = fs::remove_file(&duplicate_in_base);
                }
                if let Some(aria2_file) = safe_payload_path(base_dir, &format!("{}.aria2", entry.name)) {
                    if aria2_file.is_file() {
                        let _ = fs::remove_file(&aria2_file);
                    }
                }
                to_remove.push(hash.clone());
                pruned.push((hash.clone(), entry.name.clone()));
            } else if !torrent_exists && !payload_exists && should_prune_complete {
                // Both missing and was marked complete -> remove from state
                let duplicate_in_base = base_dir.join(format!("{}.torrent", h));
                if duplicate_in_base.is_file() {
                    let _ = fs::remove_file(&duplicate_in_base);
                }
                to_remove.push(hash.clone());
                pruned.push((hash.clone(), entry.name.clone()));
            }
        }

        for hash in to_remove {
            self.torrents.remove(&hash);
        }

        if !pruned.is_empty() {
            let _ = self.save(base_dir);
        }

        // 2. Scan .torrent folder and download folder for untracked torrent files
        let mut new_untracked = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();

        let mut scan_folder = |dir: &Path| {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        if let Some(ext) = path.extension() {
                            if ext.to_string_lossy().eq_ignore_ascii_case("torrent") {
                                if let Ok(bytes) = fs::read(&path) {
                                    if let Some((info_hash, name)) = parse_torrent_info(&bytes) {
                                        let key = info_hash.to_lowercase();
                                        if !self.torrents.contains_key(&key) && seen_keys.insert(key.clone()) {
                                            let display_name = if name.is_empty() {
                                                path.file_stem()
                                                    .map(|s| s.to_string_lossy().to_string())
                                                    .unwrap_or_else(|| key.clone())
                                            } else {
                                                name
                                            };
                                            new_untracked.push(NewTorrentCandidate {
                                                info_hash: key,
                                                name: display_name,
                                                file_path: path.clone(),
                                                selected: true,
                                            });
                                        } else if self.torrents.contains_key(&key) {
                                            // Torrent is already tracked in state.
                                            // Ensure any duplicate in base_dir or unrenamed file is cleaned up!
                                            let _ = archive_torrent_file(&path, base_dir, &key);
                                        }
                                    } else if let Some(stem) = path.file_stem() {
                                        let stem_str = stem.to_string_lossy().to_lowercase();
                                        if stem_str.len() == 40 && stem_str.chars().all(|c| c.is_ascii_hexdigit()) {
                                            let key = stem_str.clone();
                                            if !self.torrents.contains_key(&key) && seen_keys.insert(key.clone()) {
                                                new_untracked.push(NewTorrentCandidate {
                                                    info_hash: key.clone(),
                                                    name: key,
                                                    file_path: path.clone(),
                                                    selected: true,
                                                });
                                            } else if self.torrents.contains_key(&key) {
                                                let _ = archive_torrent_file(&path, base_dir, &key);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };

        scan_folder(&meta_dir);
        if base_dir != meta_dir {
            scan_folder(base_dir);
        }

        Ok(StartupScanResult {
            pruned_torrents: pruned,
            new_untracked,
        })
    }


}

/// Archives a .torrent file into <DIR>/.torrent/<info_hash>.torrent.
/// If the source file is inside the .torrent/ metadata folder or the base download directory,
/// it is renamed/moved to prevent dangling duplicate or untracked files.
/// External files are copied so the user's original file is preserved.
pub fn archive_torrent_file(source: &Path, base_dir: &Path, info_hash: &str) -> Result<PathBuf> {
    let dest_dir = AppStateStorage::torrent_meta_dir(base_dir);
    if !dest_dir.exists() {
        fs::create_dir_all(&dest_dir)?;
    }
    let dest_filename = format!("{}.torrent", info_hash.to_lowercase());
    let dest_path = dest_dir.join(dest_filename);

    let resolved_source = if source.exists() {
        source.to_path_buf()
    } else if base_dir.join(source).exists() {
        base_dir.join(source)
    } else if dest_dir.join(source).exists() {
        dest_dir.join(source)
    } else {
        source.to_path_buf()
    };

    let clean_source = clean_path(&resolved_source);
    let clean_dest = clean_path(&dest_path);
    let clean_dest_dir = clean_path(&dest_dir);
    let clean_base_dir = clean_path(base_dir);

    let is_same = clean_source
        .to_string_lossy()
        .eq_ignore_ascii_case(&clean_dest.to_string_lossy());

    if !is_same && clean_source.exists() {
        let abs_source = if clean_source.is_absolute() {
            clean_source.clone()
        } else if let Ok(canon) = std::fs::canonicalize(&resolved_source) {
            clean_path(&canon)
        } else {
            clean_path(base_dir.join(&clean_source))
        };

        let abs_base = if clean_base_dir.is_absolute() {
            clean_base_dir.clone()
        } else if let Ok(canon) = std::fs::canonicalize(base_dir) {
            clean_path(&canon)
        } else {
            clean_base_dir.clone()
        };

        let parent_str = abs_source
            .parent()
            .map(|p| clean_path(p).to_string_lossy().to_string())
            .unwrap_or_default();
        let base_str = abs_base
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let dest_dir_str = clean_dest_dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let parent_clean = parent_str.trim_end_matches(['\\', '/']);

        let is_internal = parent_clean.eq_ignore_ascii_case(&base_str)
            || parent_clean.eq_ignore_ascii_case(&dest_dir_str)
            || abs_source.starts_with(&abs_base);

        if dest_path.exists() {
            if is_internal {
                let _ = fs::remove_file(&clean_source);
                if abs_source != clean_source && abs_source.exists() {
                    let _ = fs::remove_file(&abs_source);
                }
            }
        } else if is_internal {
            if fs::rename(&clean_source, &dest_path).is_err() {
                fs::copy(&clean_source, &dest_path).with_context(|| {
                    format!(
                        "Failed to copy torrent file {:?} to {:?}",
                        clean_source, dest_path
                    )
                })?;
                let _ = fs::remove_file(&clean_source);
                if abs_source != clean_source && abs_source.exists() {
                    let _ = fs::remove_file(&abs_source);
                }
            }
        } else {
            fs::copy(&clean_source, &dest_path).with_context(|| {
                format!(
                    "Failed to copy torrent file {:?} to {:?}",
                    clean_source, dest_path
                )
            })?;
        }
    }
    Ok(dest_path)
}

/// Detects if aria2 saved <info_hash>.torrent directly in <DIR> and moves it to <DIR>/.torrent/<info_hash>.torrent.
/// If the destination file already exists in <DIR>/.torrent/, the duplicate in <DIR> is cleaned up.
pub fn detect_and_move_saved_metadata(base_dir: &Path, info_hash: &str) -> Option<PathBuf> {
    let hash_lower = info_hash.to_lowercase();
    let src_filename = format!("{}.torrent", hash_lower);
    let src_path = base_dir.join(&src_filename);
    let dest_dir = AppStateStorage::torrent_meta_dir(base_dir);
    let dest_path = dest_dir.join(&src_filename);

    let clean_src = clean_path(&src_path);
    let clean_dest = clean_path(&dest_path);

    if clean_src.is_file() {
        let _ = fs::create_dir_all(&dest_dir);

        if clean_src != clean_dest {
            if clean_dest.is_file() {
                // If canonical file already exists in .torrent/, remove the duplicate from download directory
                let _ = fs::remove_file(&clean_src);
                return Some(clean_dest);
            } else if fs::rename(&clean_src, &clean_dest).is_ok()
                || (fs::copy(&clean_src, &clean_dest).is_ok() && fs::remove_file(&clean_src).is_ok())
            {
                return Some(clean_dest);
            }
        } else {
            return Some(clean_dest);
        }
    } else if clean_dest.is_file() {
        return Some(clean_dest);
    }
    None
}

// Minimal, safe bencode parser to extract the info_hash and name from .torrent files
pub fn parse_torrent_info(bytes: &[u8]) -> Option<(String, String)> {
    let mut parser = BencodeParser::new(bytes);
    parser.parse_torrent()
}

const MAX_BENCODE_DEPTH: usize = 64;

struct BencodeParser<'a> {
    bytes: &'a [u8],
    idx: usize,
    depth: usize,
}

impl<'a> BencodeParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            idx: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.idx).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.idx).copied()?;
        self.idx += 1;
        Some(b)
    }

    // Skips a complete bencoded value and returns its slice [start..end]
    fn skip_value(&mut self) -> Option<&'a [u8]> {
        let start = self.idx;
        match self.peek()? {
            b'i' => {
                self.advance();
                while let Some(b) = self.advance() {
                    if b == b'e' {
                        return Some(&self.bytes[start..self.idx]);
                    }
                }
                None
            }
            b'l' => {
                if self.depth >= MAX_BENCODE_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.advance();
                while self.peek()? != b'e' {
                    self.skip_value()?;
                }
                self.advance(); // consume 'e'
                self.depth -= 1;
                Some(&self.bytes[start..self.idx])
            }
            b'd' => {
                if self.depth >= MAX_BENCODE_DEPTH {
                    return None;
                }
                self.depth += 1;
                self.advance();
                while self.peek()? != b'e' {
                    self.skip_value()?; // key
                    self.skip_value()?; // value
                }
                self.advance(); // consume 'e'
                self.depth -= 1;
                Some(&self.bytes[start..self.idx])
            }
            b'0'..=b'9' => {
                let len = self.read_length()?;
                let end = self.idx.checked_add(len)?;
                if end <= self.bytes.len() {
                    self.idx = end;
                    Some(&self.bytes[start..self.idx])
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn read_length(&mut self) -> Option<usize> {
        let mut len_str = String::new();
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                len_str.push(b as char);
                self.advance();
            } else if b == b':' {
                self.advance();
                break;
            } else {
                return None;
            }
        }
        len_str.parse::<usize>().ok()
    }

    fn read_byte_string(&mut self) -> Option<&'a [u8]> {
        let len = self.read_length()?;
        let start = self.idx;
        let end = self.idx.checked_add(len)?;
        if end <= self.bytes.len() {
            self.idx = end;
            Some(&self.bytes[start..end])
        } else {
            None
        }
    }

    pub fn parse_torrent(&mut self) -> Option<(String, String)> {
        // Must start with 'd'
        if self.advance()? != b'd' {
            return None;
        }

        let mut info_bytes: Option<&'a [u8]> = None;
        let mut name: Option<String> = None;

        while let Some(ch) = self.peek() {
            if ch == b'e' {
                break;
            }
            let key = self.read_byte_string()?;
            if key == b"info" {
                let start = self.idx;
                let slice = self.skip_value()?;
                info_bytes = Some(slice);

                // Parse inside info dictionary to find name
                let mut info_parser = BencodeParser::new(&self.bytes[start..start + slice.len()]);
                if info_parser.advance() == Some(b'd') {
                    while let Some(b) = info_parser.peek() {
                        if b == b'e' {
                            break;
                        }
                        if let Some(k) = info_parser.read_byte_string() {
                            if k == b"name.utf-8" || (k == b"name" && name.is_none()) {
                                if let Some(v) = info_parser.read_byte_string() {
                                    name = Some(String::from_utf8_lossy(v).to_string());
                                }
                            } else {
                                info_parser.skip_value();
                            }
                        } else {
                            break;
                        }
                    }
                }
            } else {
                self.skip_value()?;
            }
        }

        let info = info_bytes?;
        let mut hasher = Sha1::new();
        hasher.update(info);
        let hash = hasher.finalize();
        let info_hash = hex::encode(hash);

        Some((info_hash, name.unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bencode_parser() {
        // Simple torrent bencode structure: d4:infod4:name4:test12:piece lengthi16384ee4:nodee
        let raw = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let res = parse_torrent_info(raw);
        assert!(res.is_some());
        let (hash, name) = res.unwrap();
        assert_eq!(name, "test");
        assert_eq!(hash.len(), 40);
    }

    #[test]
    fn test_bencode_depth_limit() {
        let mut deeply_nested = Vec::new();
        deeply_nested.push(b'd');
        deeply_nested.extend_from_slice(b"4:info");
        for _ in 0..100 {
            deeply_nested.push(b'l');
        }
        for _ in 0..100 {
            deeply_nested.push(b'e');
        }
        deeply_nested.push(b'e');

        let res = parse_torrent_info(&deeply_nested);
        assert!(res.is_none());
    }

    #[test]
    fn test_state_load_save_and_scan() {
        let temp_dir = std::env::temp_dir().join(format!("grav_aria2_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);

        // Load initially
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        assert_eq!(state.global_limits.default_seed_ratio, "1.0");
        assert_eq!(state.global_limits.default_seed_time, "0");
        assert!(state.torrents.is_empty());

        // Modify limits and add a torrent
        state.global_limits.max_overall_download_limit = "5M".to_string();
        let mut meta = TorrentMetadata::new(
            "aabbccddeeff00112233445566778899aabbccdd",
            "ArchLinux",
            vec!["linux".to_string(), "iso".to_string()],
            &state.global_limits,
        );
        meta.selected_files = "1,2".to_string();
        meta.seed_ratio = "2.0".to_string();
        meta.seed_time = "60".to_string();
        meta.is_complete = true;
        state.torrents.insert(meta.info_hash.clone(), meta);

        state.save(&temp_dir).unwrap();

        // Reload state
        let reloaded = AppStateStorage::load(&temp_dir).unwrap();
        assert_eq!(reloaded.global_limits.max_overall_download_limit, "5M");
        let item = reloaded.torrents.get("aabbccddeeff00112233445566778899aabbccdd").unwrap();
        assert_eq!(item.name, "ArchLinux");
        assert_eq!(item.tags, vec!["linux", "iso"]);
        assert_eq!(item.seed_ratio, "2.0");
        assert!(item.is_complete);

        // Clean up
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_check_torrent_payload_exists() {
        let temp_dir = std::env::temp_dir().join(format!("grav_payload_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);

        let hash = "1122334455667788990011223344556677889900";
        assert!(!check_torrent_payload_exists(&temp_dir, "ubuntu.iso", hash));

        // Create payload file
        let file_path = temp_dir.join("ubuntu.iso");
        let _ = fs::write(&file_path, b"dummy iso payload");
        assert!(check_torrent_payload_exists(&temp_dir, "ubuntu.iso", hash));

        // Delete payload file
        let _ = fs::remove_file(&file_path);
        assert!(!check_torrent_payload_exists(&temp_dir, "ubuntu.iso", hash));

        // Create multi-file directory payload
        let dir_path = temp_dir.join("MyFolder");
        let _ = fs::create_dir_all(&dir_path);
        assert!(check_torrent_payload_exists(&temp_dir, "MyFolder", hash));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_startup_sync_pruning_and_untracked() {
        let temp_dir = std::env::temp_dir().join(format!("grav_sync_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        // Raw bencoded torrent for "test" torrent
        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, name) = parse_torrent_info(raw_torrent).unwrap();

        // 1. Create a torrent file in .torrent/
        let torrent_file = meta_dir.join(format!("{}.torrent", info_hash));
        let _ = fs::write(&torrent_file, raw_torrent);

        // Load empty state
        let mut state = AppStateStorage::load(&temp_dir).unwrap();

        // Initially, .torrent file exists in folder but not in state -> should be detected as untracked
        let sync1 = state.sync_on_startup(&temp_dir).unwrap();
        assert_eq!(sync1.new_untracked.len(), 1);
        assert_eq!(sync1.new_untracked[0].info_hash, info_hash);
        assert_eq!(sync1.new_untracked[0].name, name);
        assert!(sync1.pruned_torrents.is_empty());

        // Now add it to state (simulating it was downloaded), but do NOT create payload file on disk
        let mut meta = TorrentMetadata::new(info_hash.clone(), name.clone(), vec![], &state.global_limits);
        meta.is_complete = true;
        state.torrents.insert(info_hash.clone(), meta);
        state.save(&temp_dir).unwrap();

        // 2. Next sync_on_startup: torrent is in state, .torrent file exists, but NO payload files exist!
        // Should prune .torrent file and remove from state!
        let sync2 = state.sync_on_startup(&temp_dir).unwrap();
        assert_eq!(sync2.pruned_torrents.len(), 1);
        assert_eq!(sync2.pruned_torrents[0].0, info_hash);
        assert!(!torrent_file.exists()); // .torrent file was deleted!
        assert!(!state.torrents.contains_key(&info_hash)); // Removed from state!

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_startup_sync_preserves_incomplete_and_unstarted_torrents() {
        let temp_dir = std::env::temp_dir().join(format!("grav_preserve_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, name) = parse_torrent_info(raw_torrent).unwrap();

        // 1. Create .torrent file
        let torrent_file = meta_dir.join(format!("{}.torrent", info_hash));
        fs::write(&torrent_file, raw_torrent).unwrap();

        // 2. Add as INCOMPLETE (downloading/stopped, 0% downloaded, no payload on disk)
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        let mut meta = TorrentMetadata::new(info_hash.clone(), name.clone(), vec![], &state.global_limits);
        meta.is_complete = false;
        meta.awaiting_file_selection = false;
        state.torrents.insert(info_hash.clone(), meta);
        state.save(&temp_dir).unwrap();

        // 3. Run sync_on_startup
        let sync = state.sync_on_startup(&temp_dir).unwrap();
        assert!(sync.pruned_torrents.is_empty(), "Incomplete torrent must NOT be pruned!");
        assert!(torrent_file.is_file(), "Incomplete .torrent file must NOT be deleted!");
        assert!(state.torrents.contains_key(&info_hash), "Incomplete torrent must remain in state!");

        // 4. Same for awaiting_file_selection = true
        if let Some(entry) = state.torrents.get_mut(&info_hash) {
            entry.awaiting_file_selection = true;
        }
        let sync2 = state.sync_on_startup(&temp_dir).unwrap();
        assert!(sync2.pruned_torrents.is_empty(), "Awaiting-selection torrent must NOT be pruned!");
        assert!(torrent_file.is_file());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_archive_and_rename_untracked_torrent() {
        let temp_dir = std::env::temp_dir().join(format!("grav_archive_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, _) = parse_torrent_info(raw_torrent).unwrap();

        // 1. Create unrenamed .torrent in .torrent/ folder
        let unrenamed_in_meta = meta_dir.join("ubuntu-24.04-desktop.iso.torrent");
        let _ = fs::write(&unrenamed_in_meta, raw_torrent);

        // 2. Create another unrenamed .torrent in base_dir
        let raw_torrent2 = b"d4:infod4:name5:test212:piece lengthi16384eee";
        let (info_hash2, _) = parse_torrent_info(raw_torrent2).unwrap();
        let unrenamed_in_base = temp_dir.join("archlinux.torrent");
        let _ = fs::write(&unrenamed_in_base, raw_torrent2);

        // Scan untracked on startup
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        let scan = state.sync_on_startup(&temp_dir).unwrap();
        assert_eq!(scan.new_untracked.len(), 2);

        // Archive / rename candidate 1 (internal in .torrent/)
        let dest1 = archive_torrent_file(&unrenamed_in_meta, &temp_dir, &info_hash).unwrap();
        assert_eq!(dest1, meta_dir.join(format!("{}.torrent", info_hash)));
        assert!(dest1.is_file());
        assert!(!unrenamed_in_meta.exists()); // Original unrenamed file in .torrent/ was renamed

        // Archive / rename candidate 2 (internal in base_dir)
        let dest2 = archive_torrent_file(&unrenamed_in_base, &temp_dir, &info_hash2).unwrap();
        assert_eq!(dest2, meta_dir.join(format!("{}.torrent", info_hash2)));
        assert!(dest2.is_file());
        assert!(!unrenamed_in_base.exists()); // Original in base_dir was moved into .torrent/

        // Archive / rename candidate 3 (relative path inside base_dir)
        let rel_file = temp_dir.join("rel.torrent");
        let _ = fs::write(&rel_file, raw_torrent2);
        let dest_rel = archive_torrent_file(Path::new("rel.torrent"), &temp_dir, &info_hash2).unwrap();
        assert_eq!(dest_rel, meta_dir.join(format!("{}.torrent", info_hash2)));
        assert!(dest_rel.is_file());
        assert!(!rel_file.exists(), "Relative internal file must be removed!");

        // Archive external file
        let external_dir = std::env::temp_dir().join(format!("grav_ext_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&external_dir);
        let external_file = external_dir.join("external.torrent");
        let _ = fs::write(&external_file, raw_torrent);
        let dest_ext = archive_torrent_file(&external_file, &temp_dir, &info_hash).unwrap();
        assert!(dest_ext.is_file());
        assert!(external_file.exists()); // External file is preserved

        let _ = fs::remove_dir_all(&external_dir);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_detect_and_move_saved_metadata() {
        let temp_dir = std::env::temp_dir().join(format!("grav_detect_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let hash = "22ed4d5475c2aca00b347a78c9cd43d49462e45f";
        let in_base = temp_dir.join(format!("{}.torrent", hash));
        fs::write(&in_base, b"dummy torrent content").unwrap();

        // 1. dest does not exist yet -> should move
        let moved = detect_and_move_saved_metadata(&temp_dir, hash);
        assert!(moved.is_some());
        let dest = meta_dir.join(format!("{}.torrent", hash));
        assert!(dest.is_file());
        assert!(!in_base.exists());

        // 2. Now recreate in base (as if aria2 wrote it again or dest already existed)
        fs::write(&in_base, b"dummy torrent content 2").unwrap();
        assert!(dest.is_file());
        let moved2 = detect_and_move_saved_metadata(&temp_dir, hash);
        assert!(moved2.is_some());
        assert!(dest.is_file());
        assert!(!in_base.exists(), "in_base must not exist after detect_and_move when dest already exists!");

        // 3. When in_base does not exist, returns dest if it exists
        let moved3 = detect_and_move_saved_metadata(&temp_dir, hash);
        assert_eq!(moved3, Some(dest));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sync_on_startup_cleans_duplicate_in_base_dir() {
        let temp_dir = std::env::temp_dir().join(format!("grav_dup_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, name) = parse_torrent_info(raw_torrent).unwrap();

        // 1. Both .torrent/ and base_dir have the <hash>.torrent file!
        let torrent_file = meta_dir.join(format!("{}.torrent", info_hash));
        fs::write(&torrent_file, raw_torrent).unwrap();
        let dup_file = temp_dir.join(format!("{}.torrent", info_hash));
        fs::write(&dup_file, raw_torrent).unwrap();

        // 2. Create payload folder so it's not pruned
        let payload_folder = temp_dir.join(&name);
        fs::create_dir_all(&payload_folder).unwrap();

        // 3. Torrent is tracked in state
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        let meta = TorrentMetadata::new(info_hash.clone(), name.clone(), vec![], &state.global_limits);
        state.torrents.insert(info_hash.clone(), meta);
        state.save(&temp_dir).unwrap();

        // 4. Run sync_on_startup
        let scan = state.sync_on_startup(&temp_dir).unwrap();
        assert!(scan.pruned_torrents.is_empty());
        assert!(scan.new_untracked.is_empty(), "duplicate file must not be prompted as untracked!");
        assert!(torrent_file.is_file(), "metadata in .torrent/ must remain intact");
        assert!(!dup_file.exists(), "duplicate .torrent file in base_dir must be removed!");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sync_on_startup_moves_untracked_duplicate_in_base_dir() {
        let temp_dir = std::env::temp_dir().join(format!("grav_dup_move_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);
        let meta_dir = AppStateStorage::torrent_meta_dir(&temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, name) = parse_torrent_info(raw_torrent).unwrap();

        // ONLY base_dir has the <hash>.torrent file (e.g. saved by aria2 bt-save-metadata)
        let dup_file = temp_dir.join(format!("{}.torrent", info_hash));
        fs::write(&dup_file, raw_torrent).unwrap();

        // Create payload folder
        let payload_folder = temp_dir.join(&name);
        fs::create_dir_all(&payload_folder).unwrap();

        // Torrent is tracked in state
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        let meta = TorrentMetadata::new(info_hash.clone(), name.clone(), vec![], &state.global_limits);
        state.torrents.insert(info_hash.clone(), meta);
        state.save(&temp_dir).unwrap();

        // Run sync_on_startup
        let scan = state.sync_on_startup(&temp_dir).unwrap();
        assert!(scan.pruned_torrents.is_empty());
        assert!(scan.new_untracked.is_empty());
        let torrent_file = meta_dir.join(format!("{}.torrent", info_hash));
        assert!(torrent_file.is_file(), "file must be moved into .torrent/");
        assert!(!dup_file.exists(), "file in base_dir must be removed!");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_state_instance_lock_lifecycle() {
        let temp_dir = std::env::temp_dir().join(format!("grav_lock_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);

        // 1. Initial directory: check_lock must succeed
        assert!(AppStateStorage::check_lock(&temp_dir).is_ok());

        // 2. Acquire instance lock
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        let lock = state.acquire_instance_lock(&temp_dir, Some(5555)).unwrap();
        assert_eq!(lock.pid, std::process::id());
        assert_eq!(lock.aria2_pid, Some(5555));

        // 3. Verify state.json on disk contains the lock
        let on_disk = AppStateStorage::load(&temp_dir).unwrap();
        assert!(on_disk.instance_lock.is_some());
        let disk_lock = on_disk.instance_lock.as_ref().unwrap();
        assert_eq!(disk_lock.pid, std::process::id());
        assert_eq!(disk_lock.aria2_pid, Some(5555));

        // 4. check_lock for the same process returns Ok
        assert!(AppStateStorage::check_lock(&temp_dir).is_ok());

        // 5. Stale lock from dead process: simulate dead PID
        let mut stale_state = AppStateStorage::load(&temp_dir).unwrap();
        stale_state.instance_lock = Some(InstanceLock {
            pid: 99_999_999,
            aria2_pid: None,
            created_at: 100,
        });
        stale_state.save(&temp_dir).unwrap();

        // check_lock should detect that PID 99_999_999 is dead and allow acquiring
        assert!(AppStateStorage::check_lock(&temp_dir).is_ok());

        // 6. Release lock clears it from disk
        state.release_instance_lock(&temp_dir).unwrap();
        let after_release = AppStateStorage::load(&temp_dir).unwrap();
        assert!(after_release.instance_lock.is_none());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_state_instance_lock_conflict_with_active_process() {
        let temp_dir = std::env::temp_dir().join(format!("grav_conflict_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = fs::create_dir_all(&temp_dir);

        // Spawn a real child process that sleeps
        #[cfg(windows)]
        let mut child = std::process::Command::new("powershell")
            .arg("-Command")
            .arg("Start-Sleep -Seconds 10")
            .spawn()
            .unwrap();

        #[cfg(unix)]
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .spawn()
            .unwrap();

        let foreign_pid = child.id();

        // Write foreign active lock to state.json
        let mut state = AppStateStorage::load(&temp_dir).unwrap();
        state.instance_lock = Some(InstanceLock {
            pid: foreign_pid,
            aria2_pid: None,
            created_at: 100,
        });
        state.save(&temp_dir).unwrap();

        // 1. check_lock must fail because the foreign process is alive
        let err = AppStateStorage::check_lock(&temp_dir);
        assert!(err.is_err(), "check_lock must fail when foreign process is alive");
        let msg = err.err().unwrap().to_string();
        assert!(msg.contains("Another instance of grav-aria2-tui is already running"));

        // 2. Kill the foreign process
        let _ = child.kill();
        let _ = child.wait();

        // Brief delay to allow OS process table to reflect termination
        std::thread::sleep(std::time::Duration::from_millis(50));

        // 3. check_lock must now succeed because the process is dead (stale lock reclaimed)
        assert!(AppStateStorage::check_lock(&temp_dir).is_ok());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}

