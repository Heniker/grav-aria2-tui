# AGENTS.md — Developer & AI Agent Guide for `grav-aria2-tui`

This document provides architectural context, design invariants, coding conventions, and developer guidelines for AI agents and human contributors working on `grav-aria2-tui`.

---

## 1. Project Overview

`grav-aria2-tui` is a lightweight, robust BitTorrent terminal user interface (TUI) written in Rust. It manages torrent and magnet downloads through an internally spawned and supervised `aria2c` daemon.

### Key Technologies
- **TUI Framework**: [Ratatui](https://crates.io/crates/ratatui) (v0.30) with [Crossterm](https://crates.io/crates/crossterm) (v0.28).
- **Async Runtime**: [Tokio](https://crates.io/crates/tokio) (v1).
- **HTTP / RPC Client**: [Reqwest](https://crates.io/crates/reqwest) (JSON-RPC 2.0 to `aria2c`).
- **State Serialization**: [Serde](https://crates.io/crates/serde) / [serde_json](https://crates.io/crates/serde_json).
- **CLI Parsing**: [Clap](https://crates.io/crates/clap) (v4 with derive).

---

## 2. Architecture & Actor Model

The application follows a clean asynchronous actor separation:

```
┌────────────────────────────────────────────────────────┐
│                   Terminal (Crossterm)                 │
└───────────────────────┬────────▲───────────────────────┘
                        │ Key /  │ Draw calls
                        │ Paste  │ (60 FPS / on event)
                        ▼        │
┌────────────────────────────────────────────────────────┐
│                      UI Actor                          │
│     (src/app.rs, src/input.rs, src/ui.rs, main loop)   │
│                                                        │
│  - App: View state, filter tabs, selection cursor      │
│  - Input: Modal navigation, text editing, paste        │
│  - UI: Stateless Ratatui view rendering                │
└───────────────────────┬────────▲───────────────────────┘
          AppCommand    │        │ WorkerMessage
          (MPSC Sender) │        │ (MPSC Receiver)
                        ▼        │
┌────────────────────────────────────────────────────────┐
│                   Worker Actor                         │
│             (src/worker.rs, src/state.rs)              │
│                                                        │
│  - Polling loop (1000ms tick for aria2c stats)         │
│  - State management (.state.json, .torrent/ cache)     │
│  - Magnet metadata resolution & file selection flow    │
│  - Dirty-flagged disk persistence                      │
└───────────────────────┬────────▲───────────────────────┘
           JSON-RPC     │        │ RPC Responses
                        ▼        │
┌────────────────────────────────────────────────────────┐
│                 Aria2 RPC Client                       │
│                   (src/rpc.rs)                         │
└───────────────────────┬────────────────────────────────┘
                        │ Localhost HTTP
                        ▼
┌────────────────────────────────────────────────────────┐
│                 aria2c Daemon Process                  │
│                (src/process.rs supervisor)             │
└────────────────────────────────────────────────────────┘
```

### Module Responsibilities

| File | Purpose |
|---|---|
| [`src/main.rs`](file:///k:/_my/code/grav-aria2-tui/src/main.rs) | Sets up terminal raw mode, initializes channels, manages the daemon via `ProcessManager`, launches `AppWorker`, executes the Crossterm event loop, and coordinates graceful shutdown. |
| [`src/cli.rs`](file:///k:/_my/code/grav-aria2-tui/src/cli.rs) | Defines CLI arguments (`--dir`, `--rpc-url`, `--rpc-secret`, `--aria2-bin`). |
| [`src/app.rs`](file:///k:/_my/code/grav-aria2-tui/src/app.rs) | UI-side data models (`App`, `TorrentItem`, `TorrentStatus`, `Modal`, `FilterMode`, `Action`). Communicates commands via `UnboundedSender<AppCommand>`. |
| [`src/worker.rs`](file:///k:/_my/code/grav-aria2-tui/src/worker.rs) | Background task running on the Tokio runtime. Regularly queries aria2c via JSON-RPC, applies state changes, handles file selection workflows, resolves magnet metadata, and sends `SyncUpdate` messages to the UI. |
| [`src/process.rs`](file:///k:/_my/code/grav-aria2-tui/src/process.rs) | `ProcessManager` finds a free local TCP port, generates a secure random token, spawns `aria2c` with the required BitTorrent options, monitors daemon health, and cleanly terminates the process on exit. |
| [`src/rpc.rs`](file:///k:/_my/code/grav-aria2-tui/src/rpc.rs) | `Aria2Client` wrapping aria2c JSON-RPC methods (`tellActive`, `tellWaiting`, `tellStopped`, `addTorrent`, `addUri`, `changeOption`, `changeGlobalOption`, etc.). Provides `status_keys()` and helper getters on `DownloadStatus`. |
| [`src/state.rs`](file:///k:/_my/code/grav-aria2-tui/src/state.rs) | Persistent state (`AppState`, `TorrentEntry`, `GlobalLimitsConfig`) saved to `<base_dir>/.state.json`. Manages metadata files in `<base_dir>/.torrent/<hash>.torrent`. Houses the custom recursion-limited `BencodeParser` and startup filesystem sync. |
| [`src/input.rs`](file:///k:/_my/code/grav-aria2-tui/src/input.rs) | Handles keyboard events, modal dialog actions, cursor editing (`insert_char_at`, `backspace_at`, `delete_at`), and bracketed paste. |
| [`src/ui.rs`](file:///k:/_my/code/grav-aria2-tui/src/ui.rs) | Pure Ratatui rendering engine: top status header, category tabs, windowed torrent table, bottom shortcut bar, and modal popups. |
| [`src/utils.rs`](file:///k:/_my/code/grav-aria2-tui/src/utils.rs) | Security utilities (`safe_payload_path`), path normalization (`clean_path_str`), formatting (`format_bytes`, `format_speed`, `format_eta`), magnet parsing, and tag tokenization. |

---

## 3. Critical Invariants & Rules

When modifying or extending this codebase, the following invariants **must** be preserved:

### 1. Data Safety & Deletion Guards
- **Never delete user files using raw path concatenation.** Always use [`safe_payload_path(base_dir, name)`](file:///k:/_my/code/grav-aria2-tui/src/utils.rs). It enforces that paths remain strictly within `base_dir`, prevents directory traversal (`..`), and rejects root or empty component targets that could delete `base_dir`.
- **Startup Sync Pruning**: Only prune completed downloads whose files were removed by the user outside the app (`entry.is_complete && !entry.awaiting_file_selection`). **Never** prune unstarted, paused, or awaiting-file-selection torrents just because their payload on disk is currently 0 bytes.

### 2. State & Disk Persistence
- **Dirty-flag state saves**: In [`src/worker.rs`](file:///k:/_my/code/grav-aria2-tui/src/worker.rs), avoid saving `.state.json` on every 1000ms tick. Only invoke `self.state.save(&self.base_dir)` when `self.state_dirty` is `true`.
- **Canonical torrent metadata**: All torrent metadata files must reside in `<base_dir>/.torrent/<info_hash>.torrent`. When aria2c saves a metadata file into `base_dir`, the worker moves it into `.torrent/`.

### 3. Daemon Ownership
- `grav-aria2-tui` operates an internally spawned `aria2c` process. Connecting to arbitrary external existing RPC URLs is intentionally unsupported to prevent daemon conflicts and unexpected state mutations.
- `aria2c` is spawned with `--pause-metadata=true` and `--bt-save-metadata=true` so that magnet links pause automatically once metadata is fetched, allowing the user to select specific files before the download starts.

### 4. UI Rendering Conventions
- Ratatui drawing routines in [`src/ui.rs`](file:///k:/_my/code/grav-aria2-tui/src/ui.rs) must remain **stateless and read-only**. Do not mutate state or send channel messages inside `draw()` or helper render functions.
- The torrent table uses viewport windowing (`start_idx..end_idx`) calculated from the terminal widget height. Retain this to ensure the selection cursor remains visible and performance stays fast with hundreds of torrents.

### 5. Input Editing & Bracketed Paste
- Text modals in [`src/input.rs`](file:///k:/_my/code/grav-aria2-tui/src/input.rs) maintain cursor position (`cursor_pos`) and must support `Left`, `Right`, `Home`, `End`, `Backspace`, `Delete`, and `crossterm::event::Event::Paste`.
- Use `render_input_line` in [`src/ui.rs`](file:///k:/_my/code/grav-aria2-tui/src/ui.rs) for rendering text fields with block cursor styling.

### 6. Bencode Security
- The `BencodeParser` in [`src/state.rs`](file:///k:/_my/code/grav-aria2-tui/src/state.rs) enforces a recursion depth limit (`MAX_BENCODE_DEPTH = 64`) to prevent stack overflow when parsing adversarial or corrupted `.torrent` files.

### 7. Single Instance Directory Lock
- Only one instance of `grav-aria2-tui` may run per download directory. An `instance_lock` (storing app PID, aria2c PID, and creation timestamp) is validated and persisted in `<base_dir>/.torrent/state.json` when `ProcessManager::init` is called and at startup.
- If a lock is held by a living process, starting another instance in that directory immediately aborts with an error. If a lock is stale (the process is no longer alive), the stale lock is reclaimed and any orphaned child `aria2c` process is terminated. The lock is cleanly released on exit or panic.

---

## 4. Key Workflows

### A. Adding a Torrent
1. **Via `.torrent` file**:
   - The user inputs the file path in `Modal::AddTorrent`.
   - The file is read, info-hash calculated, and metadata parsed.
   - If multiple files are present, `Modal::CandidateSelection` opens so the user can toggle files.
   - The `.torrent` file is copied to `<base_dir>/.torrent/<hash>.torrent`.
   - The worker sends an `aria2.addTorrent` RPC call with selected file indexes.
2. **Via Magnet Link**:
   - The user inputs the magnet URI in `Modal::AddTorrent`.
   - The worker calls `aria2.addUri`.
   - Because `--pause-metadata=true` is enabled, aria2c downloads the metadata and immediately pauses the resulting download.
   - The worker detects metadata resolution, moves the `.torrent` file into `.torrent/`, marks `awaiting_file_selection: true`, and presents the file selection modal to the user.

### B. Deleting a Torrent
- Pressing `d` opens `Modal::ConfirmDelete`.
- The user can select `Delete metadata only` or `Delete metadata & payload files`.
- If payload deletion is selected, paths are verified via `safe_payload_path` before removal.

---

## 5. Development & Testing Commands

Run the following commands from the repository root:

```bash
# Check code syntax and types
cargo check

# Run all unit and integration tests (24+ tests)
cargo test

# Run linter
cargo clippy

# Build debug binary
cargo build

# Build release binary
cargo build --release

# Run locally with custom download directory
cargo run -- --dir ./test_downloads
```

### Logging
Logging is managed via `env_logger`. By default, logging output is suppressed (`warn` level) to keep the TUI clean. To enable detailed debugging when diagnosing worker issues:
```bash
# Direct logs to a file or test harness
$env:RUST_LOG="grav_aria2_tui=debug"
cargo run -- --dir ./test_downloads
```

---

## 6. Directory Structure Reference

```
grav-aria2-tui/
├── Cargo.toml
├── Cargo.lock
├── README.md
├── AGENTS.md             <-- This guide
└── src/
    ├── main.rs           <-- Application entry point & event loop
    ├── cli.rs            <-- Clap command line definitions
    ├── app.rs            <-- UI state model & message enums
    ├── worker.rs         <-- Async Tokio worker & polling coordinator
    ├── process.rs        <-- Child aria2c process supervisor
    ├── rpc.rs            <-- aria2c JSON-RPC client
    ├── state.rs          <-- Persistent state, bencode parser, startup sync
    ├── input.rs          <-- Keyboard & paste input event handlers
    ├── ui.rs             <-- Ratatui TUI render engine & modals
    └── utils.rs          <-- Path security, formatting, & string utilities
```
