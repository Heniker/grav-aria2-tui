use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{Receiver, Sender};

use crate::rpc::GlobalStat;

// ---------------------------------------------------------------------------
// TorrentStatus
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentStatus {
    Downloading,
    Seeding,
    Paused,
    Waiting,
    FetchingMetadata,
    SelectFiles,
    StoppedSaved,
    Error,
}

impl TorrentStatus {
    /// Maps an aria2 status string + context flags to a `TorrentStatus`.
    pub fn from_aria2(
        status: &str,
        is_complete: bool,
        is_seeder: bool,
        awaiting_files: bool,
    ) -> Self {
        if awaiting_files {
            Self::SelectFiles
        } else if status == "error" {
            Self::Error
        } else if status == "paused" {
            Self::Paused
        } else if status == "waiting" {
            Self::Waiting
        } else if status == "active" {
            if is_complete || is_seeder {
                Self::Seeding
            } else {
                Self::Downloading
            }
        } else {
            // "complete" or anything else
            Self::StoppedSaved
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonStatus {
    Active,
    Disconnected(String),
}

// ---------------------------------------------------------------------------
// TorrentItem
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TorrentItem {
    pub info_hash: String,
    pub gid: Option<String>,
    pub name: String,
    pub tags: Vec<String>,
    pub size_bytes: u64,
    pub completed_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub status: TorrentStatus,
    pub selected_files: String,
    pub max_download_limit: String,
    pub max_upload_limit: String,
    pub seed_ratio: String,
    pub seed_time: String,
    pub is_complete: bool,
    pub awaiting_file_selection: bool,
    pub error_message: Option<String>,
    pub num_seeders: Option<String>,
    pub connections: Option<String>,
}

impl TorrentItem {
    pub fn progress_pct(&self) -> f64 {
        if self.size_bytes == 0 {
            if self.is_complete { 100.0 } else { 0.0 }
        } else {
            ((self.completed_bytes as f64 / self.size_bytes as f64) * 100.0).clamp(0.0, 100.0)
        }
    }

    pub fn ratio(&self) -> f64 {
        let denom = if self.completed_bytes > 0 {
            self.completed_bytes as f64
        } else if self.size_bytes > 0 {
            self.size_bytes as f64
        } else {
            0.0
        };
        if denom > 0.0 { self.uploaded_bytes as f64 / denom } else { 0.0 }
    }

    pub fn eta_seconds(&self) -> Option<u64> {
        if self.download_speed > 0 && self.size_bytes > self.completed_bytes {
            Some((self.size_bytes - self.completed_bytes) / self.download_speed)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// FileSelectionItem
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FileSelectionItem {
    pub index: String,
    pub path: String,
    pub length: u64,
    pub selected: bool,
}

// ---------------------------------------------------------------------------
// TextField – reusable single-line text input with cursor management
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TextField {
    pub label: &'static str,
    pub value: String,
    pub cursor_pos: usize,
}

impl TextField {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor_pos = value.chars().count();
        Self {
            label,
            value,
            cursor_pos,
        }
    }

    pub fn move_left(&mut self) {
        self.cursor_pos = self.cursor_pos.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let max_len = self.value.chars().count();
        self.cursor_pos = (self.cursor_pos + 1).min(max_len);
    }

    pub fn move_home(&mut self) {
        self.cursor_pos = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_pos = self.value.chars().count();
    }

    pub fn insert_char(&mut self, c: char) {
        let char_count = self.value.chars().count();
        self.cursor_pos = self.cursor_pos.min(char_count);
        let byte_idx = self
            .value
            .char_indices()
            .nth(self.cursor_pos)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len());
        self.value.insert(byte_idx, c);
        self.cursor_pos += 1;
    }

    pub fn insert_str(&mut self, text: &str) {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        let char_count = self.value.chars().count();
        self.cursor_pos = self.cursor_pos.min(char_count);
        let byte_idx = self
            .value
            .char_indices()
            .nth(self.cursor_pos)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len());
        self.value.insert_str(byte_idx, &clean);
        self.cursor_pos += clean.chars().count();
    }

    pub fn backspace(&mut self) {
        let char_count = self.value.chars().count();
        self.cursor_pos = self.cursor_pos.min(char_count);
        if self.cursor_pos > 0 {
            self.cursor_pos -= 1;
            if let Some((byte_idx, _)) = self.value.char_indices().nth(self.cursor_pos) {
                self.value.remove(byte_idx);
            }
        }
    }

    pub fn delete(&mut self) {
        let char_count = self.value.chars().count();
        self.cursor_pos = self.cursor_pos.min(char_count);
        if self.cursor_pos < char_count {
            if let Some((byte_idx, _)) = self.value.char_indices().nth(self.cursor_pos) {
                self.value.remove(byte_idx);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Modal {
    None,
    AddTorrent {
        path_or_magnet: TextField,
        tags: TextField,
        active_field: usize, // 0: path/magnet, 1: tags
    },
    FileSelection {
        info_hash: String,
        files: Vec<FileSelectionItem>,
        selected_index: usize,
    },
    EditTags {
        info_hash: String,
        tags: TextField,
    },
    TorrentOptions {
        info_hash: String,
        fields: [TextField; 4],
        active_field: usize,
    },
    GlobalOptions {
        fields: [TextField; 4],
        active_field: usize,
    },
    DeleteConfirm {
        info_hash: String,
        name: String,
        delete_files_from_disk: bool,
    },
    NewTorrentsFound {
        torrents: Vec<crate::state::NewTorrentCandidate>,
        selected_index: usize,
    },
    Message {
        title: String,
        message: String,
        is_error: bool,
    },
}

impl Modal {
    /// Returns a mutable reference to the currently focused `TextField`, if any.
    pub fn active_text_field_mut(&mut self) -> Option<&mut TextField> {
        match self {
            Modal::AddTorrent {
                path_or_magnet,
                tags,
                active_field,
            } => {
                if *active_field == 0 {
                    Some(path_or_magnet)
                } else {
                    Some(tags)
                }
            }
            Modal::EditTags { tags, .. } => Some(tags),
            Modal::TorrentOptions {
                fields,
                active_field,
                ..
            }
            | Modal::GlobalOptions {
                fields,
                active_field,
            } => fields.get_mut(*active_field),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Action (UI → Worker)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Action {
    Refresh,
    ToggleStartPause(String),
    BatchStart(Vec<String>),
    BatchPause(Vec<String>),
    VerifyRecheck(String),
    AddTorrentPath {
        path: String,
        tags: Vec<String>,
    },
    AddTorrentMagnet {
        magnet: String,
        tags: Vec<String>,
    },
    FetchFilesForSelection(String),
    ApplyFileSelection {
        info_hash: String,
        selected_indices: String,
    },
    UpdateTags {
        info_hash: String,
        tags: Vec<String>,
    },
    UpdateTorrentOptions {
        info_hash: String,
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    },
    UpdateGlobalOptions {
        max_dl: String,
        max_ul: String,
        ratio: String,
        time: String,
    },
    DeleteTorrent {
        info_hash: String,
        delete_files: bool,
    },
    ImportUntrackedTorrents {
        torrents: Vec<crate::state::NewTorrentCandidate>,
        start_download: bool,
    },
    Quit,
}

// ---------------------------------------------------------------------------
// PendingAction & Progress Indicator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingAction {
    Pausing,
    Starting,
    Checking,
    Deleting,
}

impl PendingAction {
    pub fn label(&self) -> &'static str {
        match self {
            PendingAction::Pausing => "Pausing...",
            PendingAction::Starting => "Starting...",
            PendingAction::Checking => "Checking...",
            PendingAction::Deleting => "Deleting...",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingTorrentState {
    pub action: PendingAction,
    pub created_at: Instant,
}

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// ---------------------------------------------------------------------------
// WorkerMessage (Worker → UI)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum WorkerMessage {
    SyncUpdate {
        items: Vec<TorrentItem>,
        global_stat: GlobalStat,
        global_limits: crate::state::GlobalLimitsConfig,
        daemon_status: DaemonStatus,
    },
    FilesLoaded {
        info_hash: String,
        files: Vec<FileSelectionItem>,
    },
    AutoOpenFileSelection {
        info_hash: String,
        files: Vec<FileSelectionItem>,
    },
    ShowMessage {
        info_hash: Option<String>,
        title: String,
        message: String,
        is_error: bool,
    },
    Syncing(bool),
}

// ---------------------------------------------------------------------------
// App – UI state
// ---------------------------------------------------------------------------

pub struct App {
    pub dir: PathBuf,
    pub items: Vec<TorrentItem>,
    pub selected_index: usize,
    pub tag_filter_index: usize,
    active_tag: Option<String>,
    /// Sorted, deduplicated tag list; always starts with "All". Updated on every SyncUpdate.
    tag_cache: Vec<String>,
    pub global_stat: GlobalStat,
    pub global_limits: crate::state::GlobalLimitsConfig,
    pub daemon_status: DaemonStatus,
    pub modal: Modal,
    pub should_quit: bool,
    pub action_tx: Sender<Action>,
    pub worker_rx: Receiver<WorkerMessage>,
    pub pending_actions: HashMap<String, PendingTorrentState>,
    pub is_syncing: bool,
    pub start_time: Instant,
}

impl App {
    pub fn new(
        dir: PathBuf,
        action_tx: Sender<Action>,
        worker_rx: Receiver<WorkerMessage>,
    ) -> Self {
        Self {
            dir,
            items: Vec::new(),
            selected_index: 0,
            tag_filter_index: 0,
            active_tag: None,
            tag_cache: vec!["All".to_string()],
            global_stat: GlobalStat::default(),
            global_limits: crate::state::GlobalLimitsConfig::default(),
            daemon_status: DaemonStatus::Active,
            modal: Modal::None,
            should_quit: false,
            action_tx,
            worker_rx,
            pending_actions: HashMap::new(),
            is_syncing: false,
            start_time: Instant::now(),
        }
    }

    /// Sends an action to the background worker and marks the UI as syncing.
    pub async fn dispatch_action(&mut self, action: Action) {
        match self.action_tx.try_send(action) {
            Ok(()) => {
                self.is_syncing = true;
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(act)) => {
                if self.action_tx.send(act).await.is_ok() {
                    self.is_syncing = true;
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                self.is_syncing = false;
            }
        }
    }

    /// Rebuilds the sorted tag cache from the current item list while preserving the active tag.
    fn rebuild_tag_cache(&mut self) {
        let mut set = BTreeSet::new();
        for item in &self.items {
            for tag in &item.tags {
                if !tag.is_empty() {
                    set.insert(tag.clone());
                }
            }
        }
        let mut tags = vec!["All".to_string()];
        tags.extend(set);
        self.tag_cache = tags;

        if let Some(ref current) = self.active_tag {
            if let Some(pos) = self
                .tag_cache
                .iter()
                .skip(1)
                .position(|t| t.eq_ignore_ascii_case(current))
            {
                self.tag_filter_index = pos + 1;
            } else {
                self.active_tag = None;
                self.tag_filter_index = 0;
            }
        } else {
            self.tag_filter_index = 0;
        }
    }

    /// Returns all available tag filters, starting with "All".
    pub fn available_tags(&self) -> &[String] {
        &self.tag_cache
    }

    /// Returns the currently-active tag filter, or `None` if showing all.
    pub fn active_tag_filter(&self) -> Option<&str> {
        if self.tag_filter_index == 0 || self.tag_filter_index >= self.tag_cache.len() {
            None
        } else {
            Some(&self.tag_cache[self.tag_filter_index])
        }
    }

    /// Returns the subset of torrents matching the active tag filter.
    pub fn filtered_items(&self) -> Vec<&TorrentItem> {
        match self.active_tag_filter() {
            None => self.items.iter().collect(),
            Some(tag) => self
                .items
                .iter()
                .filter(|it| it.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
                .collect(),
        }
    }

    pub fn selected_torrent(&self) -> Option<&TorrentItem> {
        let filtered = self.filtered_items();
        if filtered.is_empty() {
            None
        } else {
            Some(filtered[self.selected_index.min(filtered.len() - 1)])
        }
    }

    pub fn next_torrent(&mut self) {
        let count = self.filtered_items().len();
        if count > 0 && self.selected_index + 1 < count {
            self.selected_index += 1;
        }
    }

    pub fn prev_torrent(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
        }
    }

    fn set_tag_filter_index(&mut self, idx: usize) {
        if self.tag_cache.is_empty() {
            self.tag_filter_index = 0;
            self.active_tag = None;
            return;
        }
        self.tag_filter_index = idx % self.tag_cache.len();
        self.active_tag = if self.tag_filter_index == 0 {
            None
        } else {
            Some(self.tag_cache[self.tag_filter_index].clone())
        };
        self.selected_index = 0;
    }

    pub fn next_tag_filter(&mut self) {
        if !self.tag_cache.is_empty() {
            self.set_tag_filter_index(self.tag_filter_index + 1);
        }
    }

    pub fn prev_tag_filter(&mut self) {
        let len = self.tag_cache.len();
        if len > 0 {
            let prev = if self.tag_filter_index == 0 {
                len - 1
            } else {
                self.tag_filter_index - 1
            };
            self.set_tag_filter_index(prev);
        }
    }

    /// Returns the current spinner frame character based on app start time.
    pub fn spinner_frame(&self) -> &'static str {
        let elapsed_ms = self.start_time.elapsed().as_millis();
        let idx = ((elapsed_ms / 80) % SPINNER_FRAMES.len() as u128) as usize;
        SPINNER_FRAMES[idx]
    }

    /// Returns true if aria2 is currently executing an operation or waiting for sync.
    pub fn is_working(&self) -> bool {
        self.is_syncing || !self.pending_actions.is_empty()
    }

    /// Returns true if the UI needs periodic spinner redraws (working or fetching metadata).
    pub fn has_active_spinner(&self) -> bool {
        self.is_working()
            || self
                .items
                .iter()
                .any(|it| it.status == TorrentStatus::FetchingMetadata)
    }

    /// Sets a pending action for a torrent info-hash.
    pub fn set_pending_action(&mut self, info_hash: &str, action: PendingAction) {
        self.pending_actions.insert(
            info_hash.to_lowercase(),
            PendingTorrentState {
                action,
                created_at: Instant::now(),
            },
        );
        self.is_syncing = true;
    }

    /// Returns the pending action for a given torrent info-hash if active and not timed out.
    pub fn pending_action_for(&self, info_hash: &str) -> Option<PendingAction> {
        let state = self.pending_actions.get(&info_hash.to_lowercase())?;
        if state.created_at.elapsed() < Duration::from_secs(8) {
            Some(state.action)
        } else {
            None
        }
    }

    /// Cleans up timed out pending actions (> 8 seconds).
    pub fn clean_expired_pending_actions(&mut self) {
        let timeout = Duration::from_secs(8);
        self.pending_actions
            .retain(|_, state| state.created_at.elapsed() < timeout);
    }

    /// Reconciles pending actions against newly received items from aria2.
    pub fn reconcile_pending_actions(&mut self) {
        let timeout = Duration::from_secs(8);
        self.pending_actions.retain(|hash, state| {
            if state.created_at.elapsed() >= timeout {
                return false;
            }
            let item = self.items.iter().find(|it| it.info_hash.eq_ignore_ascii_case(hash));
            match state.action {
                PendingAction::Pausing => {
                    // Clear once paused/stopped, or if item errored/left active state
                    if let Some(it) = item {
                        matches!(
                            it.status,
                            TorrentStatus::Downloading
                                | TorrentStatus::Seeding
                                | TorrentStatus::Waiting
                                | TorrentStatus::FetchingMetadata
                        )
                    } else {
                        false
                    }
                }
                PendingAction::Starting => {
                    // Clear once active/waiting/fetching or errored
                    if let Some(it) = item {
                        !matches!(
                            it.status,
                            TorrentStatus::Downloading
                                | TorrentStatus::Seeding
                                | TorrentStatus::Waiting
                                | TorrentStatus::FetchingMetadata
                                | TorrentStatus::Error
                        )
                    } else {
                        false
                    }
                }
                PendingAction::Checking => {
                    // Verify recheck: clear after 2 seconds
                    state.created_at.elapsed() < Duration::from_secs(2)
                }
                PendingAction::Deleting => {
                    // Still deleting if item is still present in items
                    item.is_some()
                }
            }
        });
        if self.pending_actions.is_empty() {
            self.is_syncing = false;
        }
    }

    /// Applies a single message received from the worker to the UI state.
    pub fn apply_worker_message(&mut self, msg: WorkerMessage) {
        match msg {
            WorkerMessage::SyncUpdate {
                items,
                global_stat,
                global_limits,
                daemon_status,
            } => {
                self.items = items;
                self.global_stat = global_stat;
                self.global_limits = global_limits;
                self.daemon_status = daemon_status;
                self.rebuild_tag_cache();
                self.reconcile_pending_actions();

                // Clamp selection if the filtered list shrank
                let filtered_count = self.filtered_items().len();
                if filtered_count == 0 {
                    self.selected_index = 0;
                } else if self.selected_index >= filtered_count {
                    self.selected_index = filtered_count - 1;
                }
            }
            WorkerMessage::Syncing(is_syncing) => {
                self.is_syncing = is_syncing;
            }
            WorkerMessage::FilesLoaded { info_hash, files } => {
                self.is_syncing = false;
                self.modal = Modal::FileSelection {
                    info_hash,
                    files,
                    selected_index: 0,
                };
            }
            WorkerMessage::AutoOpenFileSelection { info_hash, files } => {
                self.is_syncing = false;
                // Only auto-open if no other modal is currently shown
                if matches!(self.modal, Modal::None) {
                    self.modal = Modal::FileSelection {
                        info_hash,
                        files,
                        selected_index: 0,
                    };
                }
            }
            WorkerMessage::ShowMessage {
                info_hash,
                title,
                message,
                is_error,
            } => {
                self.is_syncing = false;
                if let Some(ref hash) = info_hash {
                    self.pending_actions.remove(&hash.to_lowercase());
                } else {
                    self.pending_actions.clear();
                }
                self.modal = Modal::Message {
                    title,
                    message,
                    is_error,
                };
            }
        }
    }

    /// Drains all pending messages from the worker channel and applies them to UI state.
    /// Returns `false` if the worker channel has disconnected unexpectedly.
    pub fn process_worker_messages(&mut self) -> bool {
        loop {
            match self.worker_rx.try_recv() {
                Ok(msg) => self.apply_worker_message(msg),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    self.clean_expired_pending_actions();
                    return false;
                }
            }
        }
        self.clean_expired_pending_actions();
        true
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_torrent_status_from_aria2() {
        assert_eq!(
            TorrentStatus::from_aria2("active", false, false, false),
            TorrentStatus::Downloading
        );
        assert_eq!(
            TorrentStatus::from_aria2("active", true, false, false),
            TorrentStatus::Seeding
        );
        assert_eq!(
            TorrentStatus::from_aria2("active", false, true, false),
            TorrentStatus::Seeding
        );
        assert_eq!(
            TorrentStatus::from_aria2("paused", false, false, false),
            TorrentStatus::Paused
        );
        assert_eq!(
            TorrentStatus::from_aria2("error", false, false, false),
            TorrentStatus::Error
        );
        assert_eq!(
            TorrentStatus::from_aria2("complete", false, false, false),
            TorrentStatus::StoppedSaved
        );
        assert_eq!(
            TorrentStatus::from_aria2("active", false, false, true),
            TorrentStatus::SelectFiles
        );
    }

    #[test]
    fn test_torrent_item_calculations() {
        let item = TorrentItem {
            info_hash: "hash1".to_string(),
            gid: Some("1".to_string()),
            name: "Test.iso".to_string(),
            tags: vec!["iso".to_string()],
            size_bytes: 1_000_000,
            completed_bytes: 500_000,
            uploaded_bytes: 1_000_000,
            download_speed: 100_000,
            upload_speed: 50_000,
            status: TorrentStatus::Downloading,
            selected_files: String::new(),
            max_download_limit: "0".to_string(),
            max_upload_limit: "0".to_string(),
            seed_ratio: "1.0".to_string(),
            seed_time: "0".to_string(),
            is_complete: false,
            awaiting_file_selection: false,
            error_message: None,
            num_seeders: Some("10".to_string()),
            connections: Some("5".to_string()),
        };

        assert_eq!(item.progress_pct(), 50.0);
        assert_eq!(item.ratio(), 2.0);
        assert_eq!(item.eta_seconds(), Some(5));
    }

    #[test]
    fn test_tag_filtering() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        app.items = vec![
            TorrentItem {
                info_hash: "1".to_string(),
                gid: None,
                name: "Linux A".to_string(),
                tags: vec!["linux".to_string(), "distro".to_string()],
                size_bytes: 100,
                completed_bytes: 100,
                uploaded_bytes: 0,
                download_speed: 0,
                upload_speed: 0,
                status: TorrentStatus::Seeding,
                selected_files: String::new(),
                max_download_limit: "0".to_string(),
                max_upload_limit: "0".to_string(),
                seed_ratio: "1.0".to_string(),
                seed_time: "0".to_string(),
                is_complete: true,
                awaiting_file_selection: false,
                error_message: None,
                num_seeders: None,
                connections: None,
            },
            TorrentItem {
                info_hash: "2".to_string(),
                gid: None,
                name: "Game B".to_string(),
                tags: vec!["games".to_string()],
                size_bytes: 200,
                completed_bytes: 50,
                uploaded_bytes: 0,
                download_speed: 10,
                upload_speed: 0,
                status: TorrentStatus::Downloading,
                selected_files: String::new(),
                max_download_limit: "0".to_string(),
                max_upload_limit: "0".to_string(),
                seed_ratio: "1.0".to_string(),
                seed_time: "0".to_string(),
                is_complete: false,
                awaiting_file_selection: false,
                error_message: None,
                num_seeders: None,
                connections: None,
            },
        ];
        app.rebuild_tag_cache();

        let tags = app.available_tags();
        assert_eq!(tags, vec!["All", "distro", "games", "linux"]);

        // "All" view: both items visible
        assert_eq!(app.filtered_items().len(), 2);

        // Switch to "distro" (index 1)
        app.next_tag_filter();
        assert_eq!(app.filtered_items().len(), 1);
        assert_eq!(app.filtered_items()[0].name, "Linux A");

        // Switch to "games" (index 2)
        app.next_tag_filter();
        assert_eq!(app.filtered_items().len(), 1);
        assert_eq!(app.filtered_items()[0].name, "Game B");
    }

    #[test]
    fn test_sync_update_preserves_global_limits() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        let custom_limits = crate::state::GlobalLimitsConfig {
            max_overall_download_limit: "10M".to_string(),
            max_overall_upload_limit: "2M".to_string(),
            default_seed_ratio: "2.5".to_string(),
            default_seed_time: "120".to_string(),
        };

        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: Vec::new(),
            global_stat: GlobalStat::default(),
            global_limits: custom_limits.clone(),
            daemon_status: DaemonStatus::Active,
        });

        assert_eq!(app.global_limits.max_overall_download_limit, "10M");
        assert_eq!(app.global_limits.max_overall_upload_limit, "2M");
        assert_eq!(app.global_limits.default_seed_ratio, "2.5");
        assert_eq!(app.global_limits.default_seed_time, "120");
    }

    #[test]
    fn test_pending_action_pausing_lifecycle() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        let dl_item = TorrentItem {
            info_hash: "hash_pause".to_string(),
            gid: Some("1".to_string()),
            name: "Test DL".to_string(),
            tags: Vec::new(),
            size_bytes: 1000,
            completed_bytes: 500,
            uploaded_bytes: 0,
            download_speed: 100,
            upload_speed: 0,
            status: TorrentStatus::Downloading,
            selected_files: String::new(),
            max_download_limit: "0".to_string(),
            max_upload_limit: "0".to_string(),
            seed_ratio: "1.0".to_string(),
            seed_time: "0".to_string(),
            is_complete: false,
            awaiting_file_selection: false,
            error_message: None,
            num_seeders: None,
            connections: None,
        };

        app.items = vec![dl_item.clone()];
        assert!(!app.is_working());

        // User triggers pause
        app.set_pending_action("hash_pause", PendingAction::Pausing);
        assert!(app.is_working());
        assert_eq!(
            app.pending_action_for("hash_pause"),
            Some(PendingAction::Pausing)
        );

        // Periodic sync arrives while aria2 is still in the middle of pausing (status still Downloading)
        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![dl_item.clone()],
            global_stat: GlobalStat::default(),
            global_limits: crate::state::GlobalLimitsConfig::default(),
            daemon_status: DaemonStatus::Active,
        });
        // Must remain pending!
        assert!(app.is_working());
        assert_eq!(
            app.pending_action_for("hash_pause"),
            Some(PendingAction::Pausing)
        );

        // aria2 confirms pause (status now Paused)
        let mut paused_item = dl_item.clone();
        paused_item.status = TorrentStatus::Paused;
        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![paused_item],
            global_stat: GlobalStat::default(),
            global_limits: crate::state::GlobalLimitsConfig::default(),
            daemon_status: DaemonStatus::Active,
        });
        // Now pending action is resolved and cleared!
        assert_eq!(app.pending_action_for("hash_pause"), None);
        assert!(!app.is_working());
    }

    #[test]
    fn test_pending_action_starting_lifecycle() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        let paused_item = TorrentItem {
            info_hash: "hash_start".to_string(),
            gid: Some("2".to_string()),
            name: "Test Paused".to_string(),
            tags: Vec::new(),
            size_bytes: 1000,
            completed_bytes: 500,
            uploaded_bytes: 0,
            download_speed: 0,
            upload_speed: 0,
            status: TorrentStatus::Paused,
            selected_files: String::new(),
            max_download_limit: "0".to_string(),
            max_upload_limit: "0".to_string(),
            seed_ratio: "1.0".to_string(),
            seed_time: "0".to_string(),
            is_complete: false,
            awaiting_file_selection: false,
            error_message: None,
            num_seeders: None,
            connections: None,
        };

        app.items = vec![paused_item.clone()];

        // User triggers start
        app.set_pending_action("hash_start", PendingAction::Starting);
        assert!(app.is_working());
        assert_eq!(
            app.pending_action_for("hash_start"),
            Some(PendingAction::Starting)
        );

        // aria2 starts download
        let mut active_item = paused_item.clone();
        active_item.status = TorrentStatus::Downloading;
        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![active_item],
            global_stat: GlobalStat::default(),
            global_limits: crate::state::GlobalLimitsConfig::default(),
            daemon_status: DaemonStatus::Active,
        });

        assert_eq!(app.pending_action_for("hash_start"), None);
        assert!(!app.is_working());
    }

    #[test]
    fn test_spinner_frames_and_working_state() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        let frame = app.spinner_frame();
        assert!(SPINNER_FRAMES.contains(&frame));

        assert!(!app.is_working());
        app.apply_worker_message(WorkerMessage::Syncing(true));
        assert!(app.is_working());
        app.apply_worker_message(WorkerMessage::Syncing(false));
        assert!(!app.is_working());
    }
}
