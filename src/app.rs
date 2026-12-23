use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use tokio::sync::mpsc::{Receiver, Sender};

use crate::rpc::GlobalStat;

// ---------------------------------------------------------------------------
// TextInput – UTF-8 safe single-line text input with cursor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    value: String,
    /// Character offset in `0..=self.value.chars().count()`.
    cursor: usize,
}

impl TextInput {
    pub fn new(initial: impl Into<String>) -> Self {
        let value = initial.into();
        let cursor = value.chars().count();
        Self { value, cursor }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    fn byte_index(&self) -> usize {
        self.value
            .char_indices()
            .nth(self.cursor)
            .map_or(self.value.len(), |(idx, _)| idx)
    }

    pub fn insert_char(&mut self, c: char) {
        let idx = self.byte_index();
        self.value.insert(idx, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let idx = self.byte_index();
            self.value.remove(idx);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.value.chars().count() {
            let idx = self.byte_index();
            self.value.remove(idx);
        }
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.value.chars().count() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.value.chars().count();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    /// Splits text around the cursor for rendering: `(before, char_at_cursor, after)`.
    pub fn split_for_cursor(&self) -> (&str, Option<char>, &str) {
        let idx = self.byte_index();
        let before = &self.value[..idx];
        let rest = &self.value[idx..];
        let mut chars = rest.chars();
        match chars.next() {
            Some(ch) => (before, Some(ch), chars.as_str()),
            None => (before, None, ""),
        }
    }
}

// ---------------------------------------------------------------------------
// TorrentStatus
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentStatus {
    Downloading,
    Seeding,
    Paused,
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
        } else if status == "active" {
            if is_complete || is_seeder {
                Self::Seeding
            } else {
                Self::Downloading
            }
        } else {
            // "complete", "waiting", or anything else
            Self::StoppedSaved
        }
    }
}

// ---------------------------------------------------------------------------
// TorrentItem
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TorrentItem {
    pub info_hash: String,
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
    pub error_message: Option<String>,
    pub num_seeders: Option<String>,
    pub connections: Option<String>,
}

impl TorrentItem {
    pub fn progress_pct(&self) -> f64 {
        if self.size_bytes == 0 {
            if self.is_complete {
                100.0
            } else {
                0.0
            }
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
        if denom > 0.0 {
            self.uploaded_bytes as f64 / denom
        } else {
            0.0
        }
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
// Modal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Modal {
    None,
    AddTorrent {
        /// 0: path/magnet, 1: tags
        fields: [TextInput; 2],
        active_field: usize,
    },
    FileSelection {
        info_hash: String,
        files: Vec<FileSelectionItem>,
        selected_index: usize,
    },
    EditTags {
        info_hash: String,
        tags: TextInput,
    },
    TorrentOptions {
        info_hash: String,
        /// 0: max_dl, 1: max_ul, 2: seed_ratio, 3: seed_time
        fields: [TextInput; 4],
        active_field: usize,
    },
    GlobalOptions {
        /// 0: max_overall_dl, 1: max_overall_ul, 2: default_ratio, 3: default_time
        fields: [TextInput; 4],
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

// ---------------------------------------------------------------------------
// Action (UI -> Worker)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Action {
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
}

// ---------------------------------------------------------------------------
// WorkerMessage (Worker -> UI)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum WorkerMessage {
    SyncUpdate {
        items: Vec<TorrentItem>,
        global_stat: GlobalStat,
        global_dl_limit: String,
        global_ul_limit: String,
        default_seed_ratio: String,
        default_seed_time: String,
        rpc_connected: bool,
    },
    FilesLoaded {
        info_hash: String,
        files: Vec<FileSelectionItem>,
    },
    ShowMessage {
        title: String,
        message: String,
        is_error: bool,
    },
}

// ---------------------------------------------------------------------------
// App – UI state
// ---------------------------------------------------------------------------

pub struct App {
    pub dir: PathBuf,
    pub items: Vec<TorrentItem>,
    /// Tracks selected row stably by `info_hash` across background refreshes.
    selected_hash: Option<String>,
    /// Tracks active tag filter stably by lowercase tag name (`None` = "All").
    active_tag: Option<String>,
    /// Sorted, deduplicated tag list; always starts with "All". Updated on every SyncUpdate.
    tag_cache: Vec<String>,
    pub global_stat: GlobalStat,
    pub global_dl_limit: String,
    pub global_ul_limit: String,
    pub default_seed_ratio: String,
    pub default_seed_time: String,
    pub rpc_connected: bool,
    pub modal: Modal,
    pending_modals: VecDeque<Modal>,
    pub should_quit: bool,
    pub action_tx: Sender<Action>,
    pub worker_rx: Receiver<WorkerMessage>,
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
            selected_hash: None,
            active_tag: None,
            tag_cache: vec!["All".to_string()],
            global_stat: GlobalStat::default(),
            global_dl_limit: "0".to_string(),
            global_ul_limit: "0".to_string(),
            default_seed_ratio: "1.0".to_string(),
            default_seed_time: "0".to_string(),
            rpc_connected: true,
            modal: Modal::None,
            pending_modals: VecDeque::new(),
            should_quit: false,
            action_tx,
            worker_rx,
        }
    }

    /// Rebuilds the sorted, case-normalized tag cache from the current item list.
    fn rebuild_tag_cache(&mut self) {
        let mut set = BTreeSet::new();
        for item in &self.items {
            for tag in &item.tags {
                let normalized = tag.trim().to_lowercase();
                if !normalized.is_empty() {
                    set.insert(normalized);
                }
            }
        }
        let mut tags = vec!["All".to_string()];
        tags.extend(set);
        self.tag_cache = tags;

        // If the active tag no longer exists, fall back to "All".
        if let Some(ref active) = self.active_tag {
            let exists = self
                .tag_cache
                .iter()
                .skip(1)
                .any(|t| t.eq_ignore_ascii_case(active));
            if !exists {
                self.active_tag = None;
            }
        }
    }

    /// Reconciles `selected_hash` against the currently filtered list.
    fn sync_selection(&mut self) {
        let filtered = self.filtered_items();
        if filtered.is_empty() {
            self.selected_hash = None;
            return;
        }
        let still_present = self
            .selected_hash
            .as_deref()
            .is_some_and(|h| filtered.iter().any(|it| it.info_hash == h));
        if !still_present {
            self.selected_hash = Some(filtered[0].info_hash.clone());
        }
    }

    /// Returns all available tag filters, starting with "All".
    pub fn available_tags(&self) -> &[String] {
        &self.tag_cache
    }

    /// Returns the index of the active tag filter in `available_tags()`.
    pub fn tag_filter_index(&self) -> usize {
        let Some(ref active) = self.active_tag else {
            return 0;
        };
        self.tag_cache
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, t)| t.eq_ignore_ascii_case(active))
            .map_or(0, |(idx, _)| idx)
    }

    /// Returns the currently-active tag filter, or `None` if showing all.
    pub fn active_tag_filter(&self) -> Option<&str> {
        self.active_tag.as_deref()
    }

    /// Returns the subset of torrents matching the active tag filter.
    pub fn filtered_items(&self) -> Vec<&TorrentItem> {
        match self.active_tag_filter() {
            None => self.items.iter().collect(),
            Some(tag) => self
                .items
                .iter()
                .filter(|it| it.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(tag)))
                .collect(),
        }
    }

    /// Returns the index of the selected torrent within `filtered_items()`.
    pub fn selected_index(&self) -> Option<usize> {
        let filtered = self.filtered_items();
        if filtered.is_empty() {
            return None;
        }
        if let Some(ref hash) = self.selected_hash {
            if let Some(idx) = filtered.iter().position(|it| it.info_hash == *hash) {
                return Some(idx);
            }
        }
        Some(0)
    }

    pub fn selected_torrent(&self) -> Option<&TorrentItem> {
        let filtered = self.filtered_items();
        let idx = self.selected_index()?;
        filtered.get(idx).copied()
    }

    pub fn next_torrent(&mut self) {
        let filtered = self.filtered_items();
        if filtered.is_empty() {
            self.selected_hash = None;
            return;
        }
        let current = self.selected_index().unwrap_or(0);
        let next = (current + 1).min(filtered.len() - 1);
        self.selected_hash = Some(filtered[next].info_hash.clone());
    }

    pub fn prev_torrent(&mut self) {
        let filtered = self.filtered_items();
        if filtered.is_empty() {
            self.selected_hash = None;
            return;
        }
        let current = self.selected_index().unwrap_or(0);
        let prev = current.saturating_sub(1);
        self.selected_hash = Some(filtered[prev].info_hash.clone());
    }

    pub fn next_tag_filter(&mut self) {
        let len = self.tag_cache.len();
        if len > 0 {
            let next_idx = (self.tag_filter_index() + 1) % len;
            self.active_tag = if next_idx == 0 {
                None
            } else {
                Some(self.tag_cache[next_idx].clone())
            };
            self.selected_hash = None;
            self.sync_selection();
        }
    }

    pub fn prev_tag_filter(&mut self) {
        let len = self.tag_cache.len();
        if len > 0 {
            let cur = self.tag_filter_index();
            let prev_idx = if cur == 0 { len - 1 } else { cur - 1 };
            self.active_tag = if prev_idx == 0 {
                None
            } else {
                Some(self.tag_cache[prev_idx].clone())
            };
            self.selected_hash = None;
            self.sync_selection();
        }
    }

    /// Applies a single message received from the worker to the UI state.
    pub fn apply_worker_message(&mut self, msg: WorkerMessage) {
        match msg {
            WorkerMessage::SyncUpdate {
                items,
                global_stat,
                global_dl_limit,
                global_ul_limit,
                default_seed_ratio,
                default_seed_time,
                rpc_connected,
            } => {
                self.items = items;
                self.global_stat = global_stat;
                self.global_dl_limit = global_dl_limit;
                self.global_ul_limit = global_ul_limit;
                self.default_seed_ratio = default_seed_ratio;
                self.default_seed_time = default_seed_time;
                self.rpc_connected = rpc_connected;
                self.rebuild_tag_cache();
                self.sync_selection();
            }
            WorkerMessage::FilesLoaded { info_hash, files } => {
                let same_picker = |m: &Modal| matches!(m, Modal::FileSelection { info_hash: h, .. } if *h == info_hash);
                if !same_picker(&self.modal) && !self.pending_modals.iter().any(same_picker) {
                    self.show_modal(Modal::FileSelection {
                        info_hash,
                        files,
                        selected_index: 0,
                    });
                }
            }
            WorkerMessage::ShowMessage {
                title,
                message,
                is_error,
            } => {
                self.show_modal(Modal::Message {
                    title,
                    message,
                    is_error,
                });
            }
        }
    }

    fn show_modal(&mut self, modal: Modal) {
        if matches!(self.modal, Modal::None) {
            self.modal = modal;
        } else {
            self.pending_modals.push_back(modal);
        }
    }

    pub fn close_modal(&mut self) {
        self.modal = self.pending_modals.pop_front().unwrap_or(Modal::None);
    }

    /// Drains all pending messages from the worker channel and applies them to UI state.
    pub fn process_worker_messages(&mut self) {
        while let Ok(msg) = self.worker_rx.try_recv() {
            self.apply_worker_message(msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(hash: &str, name: &str, tags: &[&str]) -> TorrentItem {
        TorrentItem {
            info_hash: hash.to_string(),
            name: name.to_string(),
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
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
            error_message: None,
            num_seeders: Some("10".to_string()),
            connections: Some("5".to_string()),
        }
    }

    #[test]
    fn test_text_input_utf8_and_cursor() {
        let mut input = TextInput::new("aé");
        assert_eq!(input.split_for_cursor(), ("aé", None, ""));

        input.move_left();
        assert_eq!(input.split_for_cursor(), ("a", Some('é'), ""));

        input.insert_char('日');
        assert_eq!(input.value(), "a日é");
        assert_eq!(input.split_for_cursor(), ("a日", Some('é'), ""));

        input.delete();
        assert_eq!(input.value(), "a日");

        input.move_home();
        input.delete();
        assert_eq!(input.value(), "日");

        input.move_end();
        input.backspace();
        assert_eq!(input.value(), "");

        input.insert_char('x');
        input.clear();
        assert_eq!(input.value(), "");
    }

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
        let item = sample_item("hash1", "Test.iso", &["iso"]);
        assert_eq!(item.progress_pct(), 50.0);
        assert_eq!(item.ratio(), 2.0);
        assert_eq!(item.eta_seconds(), Some(5));
    }

    #[test]
    fn test_tag_filtering_and_stable_selection() {
        let (action_tx, _action_rx) = tokio::sync::mpsc::channel(10);
        let (_worker_tx, worker_rx) = tokio::sync::mpsc::channel(10);
        let mut app = App::new(PathBuf::from("."), action_tx, worker_rx);

        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![
                sample_item("1", "Linux A", &["Linux", "distro"]),
                sample_item("2", "Game B", &["games"]),
            ],
            global_stat: GlobalStat::default(),
            global_dl_limit: "0".to_string(),
            global_ul_limit: "0".to_string(),
            default_seed_ratio: "1.0".to_string(),
            default_seed_time: "0".to_string(),
            rpc_connected: true,
        });

        assert_eq!(
            app.available_tags(),
            vec!["All", "distro", "games", "linux"]
        );
        assert_eq!(app.filtered_items().len(), 2);

        // Select second torrent ("2")
        app.next_torrent();
        assert_eq!(app.selected_torrent().unwrap().info_hash, "2");

        // Re-sync with a new item inserted BEFORE "2": selection stays on "2"!
        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![
                sample_item("0", "Alpine", &["linux"]),
                sample_item("1", "Linux A", &["linux", "distro"]),
                sample_item("2", "Game B", &["games"]),
            ],
            global_stat: GlobalStat::default(),
            global_dl_limit: "0".to_string(),
            global_ul_limit: "0".to_string(),
            default_seed_ratio: "1.0".to_string(),
            default_seed_time: "0".to_string(),
            rpc_connected: true,
        });
        assert_eq!(app.selected_torrent().unwrap().info_hash, "2");
        assert_eq!(app.selected_index(), Some(2));

        // Switch to "games" tag and verify it stays pinned even if a new tag "arch" appears before it
        app.next_tag_filter(); // distro
        app.next_tag_filter(); // games
        assert_eq!(app.active_tag_filter(), Some("games"));

        app.apply_worker_message(WorkerMessage::SyncUpdate {
            items: vec![
                sample_item("0", "Alpine", &["arch", "linux"]),
                sample_item("2", "Game B", &["games"]),
            ],
            global_stat: GlobalStat::default(),
            global_dl_limit: "0".to_string(),
            global_ul_limit: "0".to_string(),
            default_seed_ratio: "1.0".to_string(),
            default_seed_time: "0".to_string(),
            rpc_connected: true,
        });
        assert_eq!(app.active_tag_filter(), Some("games"));
        assert_eq!(app.filtered_items().len(), 1);
        assert_eq!(app.filtered_items()[0].info_hash, "2");
    }

    #[test]
    fn background_dialogs_wait_for_edits_and_open_in_order() {
        let (tx, _) = tokio::sync::mpsc::channel(1);
        let (_, rx) = tokio::sync::mpsc::channel(1);
        let mut app = App::new(PathBuf::new(), tx, rx);
        app.modal = Modal::EditTags {
            info_hash: "a".into(),
            tags: TextInput::new("draft"),
        };
        for hash in ["b", "b", "c"] {
            app.apply_worker_message(WorkerMessage::FilesLoaded {
                info_hash: hash.into(),
                files: vec![],
            });
        }
        app.apply_worker_message(WorkerMessage::ShowMessage {
            title: "Save".into(),
            message: "Failed".into(),
            is_error: true,
        });
        assert!(matches!(&app.modal, Modal::EditTags { tags, .. } if tags.value() == "draft"));
        for hash in ["b", "c"] {
            app.close_modal();
            assert!(
                matches!(&app.modal, Modal::FileSelection { info_hash, .. } if info_hash == hash)
            );
        }
        app.close_modal();
        assert!(matches!(app.modal, Modal::Message { is_error: true, .. }));
        app.close_modal();
        assert!(matches!(app.modal, Modal::None));
    }
}
