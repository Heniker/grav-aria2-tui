use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

pub mod manifest;

fn default_zero() -> String {
    "0".to_string()
}

fn default_seed_ratio() -> String {
    "1.0".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppStateStorage {
    #[serde(default)]
    pub global_limits: GlobalLimitsConfig,
    #[serde(default)]
    pub torrents: HashMap<String, TorrentMetadata>,
}

#[derive(Debug, Clone)]
pub struct NewTorrentCandidate {
    pub info_hash: String,
    pub name: String,
    pub file_path: PathBuf,
    pub selected: bool,
}

/// Validates that `name` is a single safe path component directly inside `base_dir`
/// (rejecting empty names, magnet placeholders, `.torrent`, traversal segments, and separators).
pub fn safe_payload_path(base_dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty()
        || name.starts_with("[Magnet]")
        || name.eq_ignore_ascii_case(".torrent")
        || cfg!(windows) && (name.contains(':') || name.ends_with(['.', ' ']))
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }

    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return None,
    }

    let joined = base_dir.join(name);
    if joined.parent() == Some(base_dir) {
        Some(joined)
    } else {
        None
    }
}

pub fn is_info_hash(hash: &str) -> bool {
    hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn archive_path(base_dir: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(is_info_hash(hash), "Invalid torrent info hash");
    Ok(AppStateStorage::torrent_meta_dir(base_dir)
        .join(format!("{}.torrent", hash.to_ascii_lowercase())))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().context("Missing parent directory")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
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
        fs::create_dir_all(&meta_dir)
            .with_context(|| format!("Failed to create metadata directory {meta_dir:?}"))?;
        let path = Self::state_file_path(base_dir);
        if !path.try_exists()? {
            let state = Self::default();
            state.save(base_dir)?;
            return Ok(state);
        }
        let data = fs::read(&path).with_context(|| format!("Failed to read {path:?}"))?;
        serde_json::from_slice(&data).with_context(|| format!("Failed to parse {path:?}"))
    }

    pub fn save(&self, base_dir: &Path) -> Result<()> {
        let path = Self::state_file_path(base_dir);
        let json = serde_json::to_vec_pretty(self)?;
        atomic_write(&path, &json).with_context(|| format!("Could not save {path:?}"))
    }

    /// Discovery is read-only. Missing payloads can be on an unmounted volume.
    pub fn scan_untracked(&self, base_dir: &Path) -> Result<Vec<NewTorrentCandidate>> {
        let mut candidates = Vec::new();
        for entry in fs::read_dir(Self::torrent_meta_dir(base_dir))? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
            {
                continue;
            }
            // Most archives are already indexed. Avoid reading every piece hash on startup.
            if path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| self.torrents.contains_key(s))
            {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            if let Some((info_hash, name)) = parse_torrent_info(&bytes) {
                if !self.torrents.contains_key(&info_hash) {
                    candidates.push(NewTorrentCandidate {
                        info_hash,
                        name,
                        file_path: path,
                        selected: true,
                    });
                }
            }
        }
        Ok(candidates)
    }
}

/// Persist the same bytes that will be sent to aria2, even if the source changes.
pub fn archive_torrent(bytes: &[u8], base_dir: &Path, hash: &str) -> Result<()> {
    let dest = archive_path(base_dir, hash)?;
    ensure!(
        parse_torrent_info(bytes).is_some_and(|(h, _)| h == hash),
        "Torrent metadata does not match {hash}"
    );
    if fs::read(&dest).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    atomic_write(&dest, bytes).with_context(|| format!("Failed to archive {dest:?}"))
}

/// Magnet resolution writes an info-hash named file next to the payload. Never
/// move an unrelated file just because its name happens to match.
pub fn archive_magnet(base_dir: &Path, hash: &str) -> Result<()> {
    let dest = archive_path(base_dir, hash)?;
    let src = base_dir.join(format!("{hash}.torrent"));
    match fs::symlink_metadata(&src) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let bytes = fs::read(&src)?;
    if !parse_torrent_info(&bytes).is_some_and(|(h, _)| h == hash) {
        return Ok(());
    }
    if dest.try_exists()? {
        // Do not replace a different archive or delete a user's original.
        if fs::read(&dest)? == bytes {
            fs::remove_file(&src)?;
        }
    } else {
        fs::rename(&src, &dest)?;
    }
    Ok(())
}

// Minimal, safe bencode parser to extract the info_hash and name from .torrent files
pub fn parse_torrent_info(bytes: &[u8]) -> Option<(String, String)> {
    let info = info_dictionary(bytes)?;
    let fields = BencodeParser::new(info).dictionary()?;
    let name = fields
        .get(b"name.utf-8".as_slice())
        .or_else(|| fields.get(b"name".as_slice()))
        .and_then(|v| BencodeParser::new(v).read_byte_string())
        .map(|v| String::from_utf8_lossy(v).into_owned())
        .unwrap_or_default();
    Some((hex::encode(Sha1::digest(info)), name))
}

fn info_dictionary(bytes: &[u8]) -> Option<&[u8]> {
    BencodeParser::new(bytes)
        .dictionary()?
        .get(b"info".as_slice())
        .copied()
}

const MAX_BENCODE_DEPTH: usize = 64;

struct BencodeParser<'a> {
    bytes: &'a [u8],
    idx: usize,
}

impl<'a> BencodeParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, idx: 0 }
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
    fn skip_value(&mut self, depth: usize) -> Option<&'a [u8]> {
        if depth > MAX_BENCODE_DEPTH {
            return None;
        }
        let start = self.idx;
        match self.peek()? {
            b'i' => {
                self.advance();
                if self.peek() == Some(b'-') {
                    self.advance();
                }
                let mut saw_digit = false;
                while let Some(b) = self.advance() {
                    if b == b'e' {
                        return saw_digit.then_some(&self.bytes[start..self.idx]);
                    }
                    if !b.is_ascii_digit() {
                        return None;
                    }
                    saw_digit = true;
                }
                None
            }
            b'l' => {
                self.advance();
                while self.peek()? != b'e' {
                    self.skip_value(depth + 1)?;
                }
                self.advance(); // consume 'e'
                Some(&self.bytes[start..self.idx])
            }
            b'd' => {
                self.advance();
                while self.peek()? != b'e' {
                    self.skip_value(depth + 1)?; // key
                    self.skip_value(depth + 1)?; // value
                }
                self.advance(); // consume 'e'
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
        let mut saw_colon = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                len_str.push(b as char);
                self.advance();
            } else if b == b':' {
                self.advance();
                saw_colon = true;
                break;
            } else {
                return None;
            }
        }
        if !saw_colon || len_str.is_empty() {
            return None;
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

    // Keep raw slices so the v1 info hash is over the original byte sequence.
    fn dictionary(&mut self) -> Option<HashMap<&'a [u8], &'a [u8]>> {
        if self.advance()? != b'd' {
            return None;
        }
        let mut fields = HashMap::new();
        while self.peek()? != b'e' {
            let key = self.read_byte_string()?;
            if fields.insert(key, self.skip_value(0)?).is_some() {
                return None;
            }
        }
        self.advance();
        Some(fields)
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
    fn test_state_load_save_and_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let temp_dir = tmp.path();

        // Load initially
        let mut state = AppStateStorage::load(temp_dir).unwrap();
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

        state.save(temp_dir).unwrap();

        // Reload state
        let reloaded = AppStateStorage::load(temp_dir).unwrap();
        assert_eq!(reloaded.global_limits.max_overall_download_limit, "5M");
        let item = reloaded
            .torrents
            .get("aabbccddeeff00112233445566778899aabbccdd")
            .unwrap();
        assert_eq!(item.name, "ArchLinux");
        assert_eq!(item.tags, vec!["linux", "iso"]);
        assert_eq!(item.seed_ratio, "2.0");
        assert!(item.is_complete);
    }

    #[test]
    fn startup_discovers_new_torrents_and_preserves_missing_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut state = AppStateStorage::load(root).unwrap();
        let raw = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (hash, name) = parse_torrent_info(raw).unwrap();
        archive_torrent(raw, root, &hash).unwrap();
        let found = state.scan_untracked(root).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].info_hash, hash);
        assert_eq!(found[0].name, name);

        let mut meta = TorrentMetadata::new(&hash, &name, vec![], &state.global_limits);
        meta.is_complete = true;
        state.torrents.insert(hash.clone(), meta);
        state.save(root).unwrap();
        fs::write(root.join("test.aria2"), b"resume").unwrap();
        assert!(state.scan_untracked(root).unwrap().is_empty());
        assert!(archive_path(root, &hash).unwrap().is_file());
        assert!(root.join("test.aria2").is_file());
        fs::remove_file(archive_path(root, &hash).unwrap()).unwrap();
        assert!(state.scan_untracked(root).unwrap().is_empty());
        assert_eq!(AppStateStorage::load(root).unwrap(), state);
    }

    #[test]
    fn magnet_archive_only_moves_matching_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        AppStateStorage::load(root).unwrap();
        let raw = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (hash, _) = parse_torrent_info(raw).unwrap();
        let src = root.join(format!("{hash}.torrent"));
        fs::write(&src, b"unrelated").unwrap();
        archive_magnet(root, &hash).unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"unrelated");
        fs::write(&src, raw).unwrap();
        archive_magnet(root, &hash).unwrap();
        assert_eq!(fs::read(archive_path(root, &hash).unwrap()).unwrap(), raw);
        assert!(!src.exists());
    }

    #[test]
    fn test_safe_payload_path_rejects_traversal() {
        let base = Path::new("/tmp/downloads");
        assert_eq!(
            safe_payload_path(base, "ubuntu.iso"),
            Some(base.join("ubuntu.iso"))
        );
        assert_eq!(
            safe_payload_path(base, "My Torrent Folder"),
            Some(base.join("My Torrent Folder"))
        );

        for bad in [
            "",
            ".",
            "..",
            ".torrent",
            "[Magnet] test",
            "../outside",
            "sub/file.bin",
            r"sub\file.bin",
            "/etc/passwd",
            "bad\0name",
        ] {
            assert!(
                safe_payload_path(base, bad).is_none(),
                "expected {:?} to be rejected",
                bad
            );
        }
    }

    #[test]
    fn test_startup_sync_preserves_incomplete_torrents() {
        let tmp = tempfile::tempdir().unwrap();
        let temp_dir = tmp.path();
        let meta_dir = AppStateStorage::torrent_meta_dir(temp_dir);
        let _ = fs::create_dir_all(&meta_dir);

        let raw_torrent = b"d4:infod4:name4:test12:piece lengthi16384eee";
        let (info_hash, name) = parse_torrent_info(raw_torrent).unwrap();
        let torrent_file = meta_dir.join(format!("{}.torrent", info_hash));
        fs::write(&torrent_file, raw_torrent).unwrap();

        let mut state = AppStateStorage::load(temp_dir).unwrap();
        let mut meta = TorrentMetadata::new(
            info_hash.clone(),
            name,
            vec!["queued".to_string()],
            &state.global_limits,
        );
        meta.is_complete = false;
        state.torrents.insert(info_hash.clone(), meta);
        state.save(temp_dir).unwrap();

        assert!(state.scan_untracked(temp_dir).unwrap().is_empty());
        assert!(torrent_file.is_file());
        assert!(state.torrents.contains_key(&info_hash));
    }

    #[test]
    fn test_bencode_parser_hardening() {
        // name.utf-8 takes precedence over name regardless of key order
        let utf8_after = b"d4:infod4:name8:fallback10:name.utf-87:utf8ok!ee";
        let (_, name) = parse_torrent_info(utf8_after).unwrap();
        assert_eq!(name, "utf8ok!");

        let utf8_before = b"d4:infod10:name.utf-87:utf8ok!4:name8:fallbackee";
        let (_, name2) = parse_torrent_info(utf8_before).unwrap();
        assert_eq!(name2, "utf8ok!");

        // Deep nesting hits MAX_BENCODE_DEPTH without overflowing the stack
        let mut deep = Vec::new();
        deep.extend_from_slice(b"d4:info");
        deep.extend(std::iter::repeat_n(b'l', 100));
        deep.extend(std::iter::repeat_n(b'e', 100));
        deep.push(b'e');
        assert!(parse_torrent_info(&deep).is_none());

        // Malformed byte-string length without colon
        assert!(parse_torrent_info(b"d4:infod4:name4").is_none());

        // Malformed integer containing non-digits
        assert!(parse_torrent_info(b"d4:infod12:piece lengthi12abeee").is_none());
    }
}
