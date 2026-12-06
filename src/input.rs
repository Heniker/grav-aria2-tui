use crossterm::event::{KeyCode, KeyModifiers};

use crate::app::{Action, App, Modal, PendingAction, TorrentStatus};
use crate::utils::{clean_path_str, parse_tag_string, strip_quotes};

fn insert_char_at(s: &mut String, pos: &mut usize, c: char) {
    let char_count = s.chars().count();
    *pos = (*pos).min(char_count);
    let byte_idx = s.char_indices().nth(*pos).map(|(i, _)| i).unwrap_or(s.len());
    s.insert(byte_idx, c);
    *pos += 1;
}

fn backspace_at(s: &mut String, pos: &mut usize) {
    let char_count = s.chars().count();
    *pos = (*pos).min(char_count);
    if *pos > 0 {
        *pos -= 1;
        if let Some((byte_idx, _)) = s.char_indices().nth(*pos) {
            s.remove(byte_idx);
        }
    }
}

fn delete_at(s: &mut String, pos: usize) {
    let char_count = s.chars().count();
    if pos < char_count {
        if let Some((byte_idx, _)) = s.char_indices().nth(pos) {
            s.remove(byte_idx);
        }
    }
}

fn insert_str_at(s: &mut String, pos: &mut usize, text: &str) {
    let clean: String = text.chars().filter(|c| !c.is_control() || *c == '\t').collect();
    let char_count = s.chars().count();
    *pos = (*pos).min(char_count);
    let byte_idx = s.char_indices().nth(*pos).map(|(i, _)| i).unwrap_or(s.len());
    s.insert_str(byte_idx, &clean);
    *pos += clean.chars().count();
}

/// Handles bracketed paste events delivered from the terminal.
pub async fn handle_paste_event(app: &mut App, text: &str) {
    match &mut app.modal {
        Modal::AddTorrent {
            path_or_magnet,
            tags,
            active_field,
            cursor_pos,
        } => {
            if *active_field == 0 {
                insert_str_at(path_or_magnet, cursor_pos, text);
            } else {
                insert_str_at(tags, cursor_pos, text);
            }
        }
        Modal::EditTags { tags, cursor_pos, .. } => {
            insert_str_at(tags, cursor_pos, text);
        }
        Modal::TorrentOptions {
            max_download_limit,
            max_upload_limit,
            seed_ratio,
            seed_time,
            active_field,
            cursor_pos,
            ..
        } => match *active_field {
            0 => insert_str_at(max_download_limit, cursor_pos, text),
            1 => insert_str_at(max_upload_limit, cursor_pos, text),
            2 => insert_str_at(seed_ratio, cursor_pos, text),
            3 => insert_str_at(seed_time, cursor_pos, text),
            _ => {}
        },
        Modal::GlobalOptions {
            max_overall_download_limit,
            max_overall_upload_limit,
            default_seed_ratio,
            default_seed_time,
            active_field,
            cursor_pos,
            ..
        } => match *active_field {
            0 => insert_str_at(max_overall_download_limit, cursor_pos, text),
            1 => insert_str_at(max_overall_upload_limit, cursor_pos, text),
            2 => insert_str_at(default_seed_ratio, cursor_pos, text),
            3 => insert_str_at(default_seed_time, cursor_pos, text),
            _ => {}
        },
        _ => {}
    }
}

/// Dispatches a key-press to the appropriate modal or main-view handler.
pub async fn handle_key_event(app: &mut App, code: KeyCode, _modifiers: KeyModifiers) {
    match &mut app.modal {
        // -----------------------------------------------------------------
        // No modal open – main torrent list controls
        // -----------------------------------------------------------------
        Modal::None => match code {
            KeyCode::Char('q') => {
                app.should_quit = true;
                let _ = app.action_tx.send(Action::Quit).await;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                app.next_torrent();
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.prev_torrent();
            }
            KeyCode::Tab | KeyCode::Char(']') => {
                app.next_tag_filter();
            }
            KeyCode::BackTab | KeyCode::Char('[') => {
                app.prev_tag_filter();
            }
            KeyCode::Char('s') | KeyCode::Char(' ') => {
                let maybe_target = app.selected_torrent().map(|item| {
                    let target_action = match item.status {
                        TorrentStatus::Downloading
                        | TorrentStatus::Seeding
                        | TorrentStatus::FetchingMetadata => PendingAction::Pausing,
                        TorrentStatus::Paused
                        | TorrentStatus::StoppedSaved
                        | TorrentStatus::SelectFiles
                        | TorrentStatus::Error => PendingAction::Starting,
                    };
                    (item.info_hash.clone(), target_action)
                });
                if let Some((hash, target_action)) = maybe_target {
                    if app.pending_action_for(&hash).is_none() {
                        app.set_pending_action(&hash, target_action);
                        let _ = app
                            .action_tx
                            .send(Action::ToggleStartPause(hash))
                            .await;
                    }
                }
            }
            KeyCode::Char('S') => {
                // Batch start all visible torrents in the current tag view
                let hashes: Vec<String> = app
                    .filtered_items()
                    .into_iter()
                    .map(|it| it.info_hash.clone())
                    .collect();
                for h in &hashes {
                    app.set_pending_action(h, PendingAction::Starting);
                }
                app.is_syncing = true;
                let _ = app.action_tx.send(Action::BatchStart(hashes)).await;
            }
            KeyCode::Char('P') => {
                // Batch pause all visible torrents in the current tag view
                let hashes: Vec<String> = app
                    .filtered_items()
                    .into_iter()
                    .map(|it| it.info_hash.clone())
                    .collect();
                for h in &hashes {
                    app.set_pending_action(h, PendingAction::Pausing);
                }
                app.is_syncing = true;
                let _ = app.action_tx.send(Action::BatchPause(hashes)).await;
            }
            KeyCode::Char('a') => {
                app.modal = Modal::AddTorrent {
                    path_or_magnet: String::new(),
                    tags: String::new(),
                    active_field: 0,
                    cursor_pos: 0,
                };
            }
            KeyCode::Char('f') => {
                let maybe_hash = app.selected_torrent().map(|it| it.info_hash.clone());
                if let Some(hash) = maybe_hash {
                    app.is_syncing = true;
                    let _ = app
                        .action_tx
                        .send(Action::FetchFilesForSelection(hash))
                        .await;
                }
            }
            KeyCode::Char('t') => {
                if let Some(item) = app.selected_torrent() {
                    let tags_str = item.tags.join(", ");
                    let cursor_pos = tags_str.chars().count();
                    app.modal = Modal::EditTags {
                        info_hash: item.info_hash.clone(),
                        tags: tags_str,
                        cursor_pos,
                    };
                }
            }
            KeyCode::Char('o') => {
                if let Some(item) = app.selected_torrent() {
                    let cursor_pos = item.max_download_limit.chars().count();
                    app.modal = Modal::TorrentOptions {
                        info_hash: item.info_hash.clone(),
                        max_download_limit: item.max_download_limit.clone(),
                        max_upload_limit: item.max_upload_limit.clone(),
                        seed_ratio: item.seed_ratio.clone(),
                        seed_time: item.seed_time.clone(),
                        active_field: 0,
                        cursor_pos,
                    };
                }
            }
            KeyCode::Char('g') => {
                let cursor_pos = app.global_limits.max_overall_download_limit.chars().count();
                app.modal = Modal::GlobalOptions {
                    max_overall_download_limit: app.global_limits.max_overall_download_limit.clone(),
                    max_overall_upload_limit: app.global_limits.max_overall_upload_limit.clone(),
                    default_seed_ratio: app.global_limits.default_seed_ratio.clone(),
                    default_seed_time: app.global_limits.default_seed_time.clone(),
                    active_field: 0,
                    cursor_pos,
                };
            }
            KeyCode::Char('v') => {
                let maybe_hash = app.selected_torrent().map(|it| it.info_hash.clone());
                if let Some(hash) = maybe_hash {
                    app.set_pending_action(&hash, PendingAction::Checking);
                    let _ = app
                        .action_tx
                        .send(Action::VerifyRecheck(hash))
                        .await;
                }
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                app.is_syncing = true;
                let _ = app.action_tx.send(Action::Refresh).await;
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(item) = app.selected_torrent() {
                    app.modal = Modal::DeleteConfirm {
                        info_hash: item.info_hash.clone(),
                        name: item.name.clone(),
                        delete_files_from_disk: false,
                    };
                }
            }
            KeyCode::Char('D') => {
                if let Some(item) = app.selected_torrent() {
                    app.modal = Modal::DeleteConfirm {
                        info_hash: item.info_hash.clone(),
                        name: item.name.clone(),
                        delete_files_from_disk: true,
                    };
                }
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // Add torrent modal
        // -----------------------------------------------------------------
        Modal::AddTorrent {
            path_or_magnet,
            tags,
            active_field,
            cursor_pos,
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Tab | KeyCode::Down => {
                *active_field = (*active_field + 1) % 2;
                *cursor_pos = if *active_field == 0 {
                    path_or_magnet.chars().count()
                } else {
                    tags.chars().count()
                };
            }
            KeyCode::BackTab | KeyCode::Up => {
                *active_field = if *active_field == 0 { 1 } else { 0 };
                *cursor_pos = if *active_field == 0 {
                    path_or_magnet.chars().count()
                } else {
                    tags.chars().count()
                };
            }
            KeyCode::Left => {
                *cursor_pos = cursor_pos.saturating_sub(1);
            }
            KeyCode::Right => {
                let max_len = if *active_field == 0 {
                    path_or_magnet.chars().count()
                } else {
                    tags.chars().count()
                };
                *cursor_pos = (*cursor_pos + 1).min(max_len);
            }
            KeyCode::Home => {
                *cursor_pos = 0;
            }
            KeyCode::End => {
                *cursor_pos = if *active_field == 0 {
                    path_or_magnet.chars().count()
                } else {
                    tags.chars().count()
                };
            }
            KeyCode::Enter => {
                let target = path_or_magnet.trim().to_string();
                let clean = if target.starts_with("magnet:") {
                    strip_quotes(&target)
                } else {
                    clean_path_str(&strip_quotes(&target))
                };
                let tag_list = parse_tag_string(tags);

                app.is_syncing = true;
                if clean.starts_with("magnet:") {
                    let _ = app
                        .action_tx
                        .send(Action::AddTorrentMagnet {
                            magnet: clean,
                            tags: tag_list,
                        })
                        .await;
                } else if !clean.is_empty() {
                    let _ = app
                        .action_tx
                        .send(Action::AddTorrentPath {
                            path: clean,
                            tags: tag_list,
                        })
                        .await;
                }
                app.modal = Modal::None;
            }
            KeyCode::Backspace => {
                if *active_field == 0 {
                    backspace_at(path_or_magnet, cursor_pos);
                } else {
                    backspace_at(tags, cursor_pos);
                }
            }
            KeyCode::Delete => {
                if *active_field == 0 {
                    delete_at(path_or_magnet, *cursor_pos);
                } else {
                    delete_at(tags, *cursor_pos);
                }
            }
            KeyCode::Char(c) => {
                if *active_field == 0 {
                    insert_char_at(path_or_magnet, cursor_pos, c);
                } else {
                    insert_char_at(tags, cursor_pos, c);
                }
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // File selection modal
        // -----------------------------------------------------------------
        Modal::FileSelection {
            info_hash,
            files,
            selected_index,
            ..
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !files.is_empty() && *selected_index + 1 < files.len() {
                    *selected_index += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if *selected_index > 0 {
                    *selected_index -= 1;
                }
            }
            KeyCode::Char(' ') => {
                if let Some(item) = files.get_mut(*selected_index) {
                    item.selected = !item.selected;
                }
            }
            KeyCode::Char('a') => {
                for f in files.iter_mut() {
                    f.selected = true;
                }
            }
            KeyCode::Char('n') => {
                for f in files.iter_mut() {
                    f.selected = false;
                }
            }
            KeyCode::Enter => {
                let indices_str = files
                    .iter()
                    .filter(|f| f.selected)
                    .map(|f| f.index.clone())
                    .collect::<Vec<_>>()
                    .join(",");
                app.is_syncing = true;
                let _ = app
                    .action_tx
                    .send(Action::ApplyFileSelection {
                        info_hash: info_hash.clone(),
                        selected_indices: indices_str,
                    })
                    .await;
                app.modal = Modal::None;
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // Edit tags modal
        // -----------------------------------------------------------------
        Modal::EditTags { info_hash, tags, cursor_pos } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Left => {
                *cursor_pos = cursor_pos.saturating_sub(1);
            }
            KeyCode::Right => {
                *cursor_pos = (*cursor_pos + 1).min(tags.chars().count());
            }
            KeyCode::Home => {
                *cursor_pos = 0;
            }
            KeyCode::End => {
                *cursor_pos = tags.chars().count();
            }
            KeyCode::Enter => {
                let tag_list = parse_tag_string(tags);
                app.is_syncing = true;
                let _ = app
                    .action_tx
                    .send(Action::UpdateTags {
                        info_hash: info_hash.clone(),
                        tags: tag_list,
                    })
                    .await;
                app.modal = Modal::None;
            }
            KeyCode::Backspace => {
                backspace_at(tags, cursor_pos);
            }
            KeyCode::Delete => {
                delete_at(tags, *cursor_pos);
            }
            KeyCode::Char(c) => {
                insert_char_at(tags, cursor_pos, c);
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // Per-torrent options modal
        // -----------------------------------------------------------------
        Modal::TorrentOptions {
            info_hash,
            max_download_limit,
            max_upload_limit,
            seed_ratio,
            seed_time,
            active_field,
            cursor_pos,
        } => {
            let field_len = match *active_field {
                0 => max_download_limit.chars().count(),
                1 => max_upload_limit.chars().count(),
                2 => seed_ratio.chars().count(),
                3 => seed_time.chars().count(),
                _ => 0,
            };

            match code {
                KeyCode::Esc => {
                    app.modal = Modal::None;
                }
                KeyCode::Tab | KeyCode::Down => {
                    *active_field = (*active_field + 1) % 4;
                    *cursor_pos = match *active_field {
                        0 => max_download_limit.chars().count(),
                        1 => max_upload_limit.chars().count(),
                        2 => seed_ratio.chars().count(),
                        3 => seed_time.chars().count(),
                        _ => 0,
                    };
                }
                KeyCode::BackTab | KeyCode::Up => {
                    *active_field = (*active_field + 3) % 4;
                    *cursor_pos = match *active_field {
                        0 => max_download_limit.chars().count(),
                        1 => max_upload_limit.chars().count(),
                        2 => seed_ratio.chars().count(),
                        3 => seed_time.chars().count(),
                        _ => 0,
                    };
                }
                KeyCode::Left => {
                    *cursor_pos = cursor_pos.saturating_sub(1);
                }
                KeyCode::Right => {
                    *cursor_pos = (*cursor_pos + 1).min(field_len);
                }
                KeyCode::Home => {
                    *cursor_pos = 0;
                }
                KeyCode::End => {
                    *cursor_pos = field_len;
                }
                KeyCode::Enter => {
                    app.is_syncing = true;
                    let _ = app
                        .action_tx
                        .send(Action::UpdateTorrentOptions {
                            info_hash: info_hash.clone(),
                            max_dl: max_download_limit.trim().to_string(),
                            max_ul: max_upload_limit.trim().to_string(),
                            ratio: seed_ratio.trim().to_string(),
                            time: seed_time.trim().to_string(),
                        })
                        .await;
                    app.modal = Modal::None;
                }
                KeyCode::Backspace => match *active_field {
                    0 => backspace_at(max_download_limit, cursor_pos),
                    1 => backspace_at(max_upload_limit, cursor_pos),
                    2 => backspace_at(seed_ratio, cursor_pos),
                    3 => backspace_at(seed_time, cursor_pos),
                    _ => {}
                },
                KeyCode::Delete => match *active_field {
                    0 => delete_at(max_download_limit, *cursor_pos),
                    1 => delete_at(max_upload_limit, *cursor_pos),
                    2 => delete_at(seed_ratio, *cursor_pos),
                    3 => delete_at(seed_time, *cursor_pos),
                    _ => {}
                },
                KeyCode::Char(c) => match *active_field {
                    0 => insert_char_at(max_download_limit, cursor_pos, c),
                    1 => insert_char_at(max_upload_limit, cursor_pos, c),
                    2 => insert_char_at(seed_ratio, cursor_pos, c),
                    3 => insert_char_at(seed_time, cursor_pos, c),
                    _ => {}
                },
                _ => {}
            }
        }

        // -----------------------------------------------------------------
        // Global options modal
        // -----------------------------------------------------------------
        Modal::GlobalOptions {
            max_overall_download_limit,
            max_overall_upload_limit,
            default_seed_ratio,
            default_seed_time,
            active_field,
            cursor_pos,
        } => {
            let field_len = match *active_field {
                0 => max_overall_download_limit.chars().count(),
                1 => max_overall_upload_limit.chars().count(),
                2 => default_seed_ratio.chars().count(),
                3 => default_seed_time.chars().count(),
                _ => 0,
            };

            match code {
                KeyCode::Esc => {
                    app.modal = Modal::None;
                }
                KeyCode::Tab | KeyCode::Down => {
                    *active_field = (*active_field + 1) % 4;
                    *cursor_pos = match *active_field {
                        0 => max_overall_download_limit.chars().count(),
                        1 => max_overall_upload_limit.chars().count(),
                        2 => default_seed_ratio.chars().count(),
                        3 => default_seed_time.chars().count(),
                        _ => 0,
                    };
                }
                KeyCode::BackTab | KeyCode::Up => {
                    *active_field = (*active_field + 3) % 4;
                    *cursor_pos = match *active_field {
                        0 => max_overall_download_limit.chars().count(),
                        1 => max_overall_upload_limit.chars().count(),
                        2 => default_seed_ratio.chars().count(),
                        3 => default_seed_time.chars().count(),
                        _ => 0,
                    };
                }
                KeyCode::Left => {
                    *cursor_pos = cursor_pos.saturating_sub(1);
                }
                KeyCode::Right => {
                    *cursor_pos = (*cursor_pos + 1).min(field_len);
                }
                KeyCode::Home => {
                    *cursor_pos = 0;
                }
                KeyCode::End => {
                    *cursor_pos = field_len;
                }
                KeyCode::Enter => {
                    app.is_syncing = true;
                    let _ = app
                        .action_tx
                        .send(Action::UpdateGlobalOptions {
                            max_dl: max_overall_download_limit.trim().to_string(),
                            max_ul: max_overall_upload_limit.trim().to_string(),
                            ratio: default_seed_ratio.trim().to_string(),
                            time: default_seed_time.trim().to_string(),
                        })
                        .await;
                    app.modal = Modal::None;
                }
                KeyCode::Backspace => match *active_field {
                    0 => backspace_at(max_overall_download_limit, cursor_pos),
                    1 => backspace_at(max_overall_upload_limit, cursor_pos),
                    2 => backspace_at(default_seed_ratio, cursor_pos),
                    3 => backspace_at(default_seed_time, cursor_pos),
                    _ => {}
                },
                KeyCode::Delete => match *active_field {
                    0 => delete_at(max_overall_download_limit, *cursor_pos),
                    1 => delete_at(max_overall_upload_limit, *cursor_pos),
                    2 => delete_at(default_seed_ratio, *cursor_pos),
                    3 => delete_at(default_seed_time, *cursor_pos),
                    _ => {}
                },
                KeyCode::Char(c) => match *active_field {
                    0 => insert_char_at(max_overall_download_limit, cursor_pos, c),
                    1 => insert_char_at(max_overall_upload_limit, cursor_pos, c),
                    2 => insert_char_at(default_seed_ratio, cursor_pos, c),
                    3 => insert_char_at(default_seed_time, cursor_pos, c),
                    _ => {}
                },
                _ => {}
            }
        }

        // -----------------------------------------------------------------
        // Delete confirmation modal
        // -----------------------------------------------------------------
        Modal::DeleteConfirm {
            info_hash,
            delete_files_from_disk,
            ..
        } => match code {
            KeyCode::Esc | KeyCode::Char('n') => {
                app.modal = Modal::None;
            }
            KeyCode::Char('1') => {
                *delete_files_from_disk = false;
            }
            KeyCode::Char('2') => {
                *delete_files_from_disk = true;
            }
            KeyCode::Up | KeyCode::Down => {
                *delete_files_from_disk = !*delete_files_from_disk;
            }
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                let hash = info_hash.clone();
                let del_files = *delete_files_from_disk;
                app.modal = Modal::None;
                app.set_pending_action(&hash, PendingAction::Deleting);
                let _ = app
                    .action_tx
                    .send(Action::DeleteTorrent {
                        info_hash: hash,
                        delete_files: del_files,
                    })
                    .await;
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // New torrents found modal
        // -----------------------------------------------------------------
        Modal::NewTorrentsFound {
            torrents,
            selected_index,
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !torrents.is_empty() && *selected_index + 1 < torrents.len() {
                    *selected_index += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if *selected_index > 0 {
                    *selected_index -= 1;
                }
            }
            KeyCode::Char(' ') => {
                if let Some(t) = torrents.get_mut(*selected_index) {
                    t.selected = !t.selected;
                }
            }
            KeyCode::Char('a') => {
                for t in torrents.iter_mut() {
                    t.selected = true;
                }
            }
            KeyCode::Char('n') => {
                for t in torrents.iter_mut() {
                    t.selected = false;
                }
            }
            KeyCode::Enter | KeyCode::Char('y') => {
                let selected: Vec<_> = torrents.iter().filter(|t| t.selected).cloned().collect();
                app.is_syncing = true;
                let _ = app
                    .action_tx
                    .send(Action::ImportUntrackedTorrents {
                        torrents: selected,
                        start_download: true,
                    })
                    .await;
                app.modal = Modal::None;
            }
            KeyCode::Char('s') => {
                let selected: Vec<_> = torrents.iter().filter(|t| t.selected).cloned().collect();
                app.is_syncing = true;
                let _ = app
                    .action_tx
                    .send(Action::ImportUntrackedTorrents {
                        torrents: selected,
                        start_download: false,
                    })
                    .await;
                app.modal = Modal::None;
            }
            _ => {}
        },

        // -----------------------------------------------------------------
        // Message / info modal
        // -----------------------------------------------------------------
        Modal::Message { .. } => match code {
            KeyCode::Enter | KeyCode::Esc => {
                app.modal = Modal::None;
            }
            _ => {}
        },
    }
}
