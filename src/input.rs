use crossterm::event::{KeyCode, KeyModifiers};
use std::collections::HashSet;

use crate::app::{Action, App, Modal, TextInput};
use crate::utils::{clean_path_str, strip_quotes};

/// Dispatches a key-press to the appropriate modal or main-view handler.
pub async fn handle_key_event(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    // Allow Ctrl+C to quit cleanly from anywhere
    if modifiers.contains(KeyModifiers::CONTROL)
        && matches!(code, KeyCode::Char('c') | KeyCode::Char('C'))
    {
        app.should_quit = true;
        return;
    }

    match &mut app.modal {
        // -----------------------------------------------------------------
        // No modal open – main torrent list controls
        // -----------------------------------------------------------------
        Modal::None => {
            if modifiers.contains(KeyModifiers::CONTROL) || modifiers.contains(KeyModifiers::ALT) {
                return;
            }
            match code {
                KeyCode::Char('q') => {
                    app.should_quit = true;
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
                    if let Some(item) = app.selected_torrent() {
                        let _ = app
                            .action_tx
                            .send(Action::ToggleStartPause(item.info_hash.clone()))
                            .await;
                    }
                }
                KeyCode::Char('S') => {
                    // Batch start all visible torrents in the current tag view
                    let hashes: Vec<String> = app
                        .filtered_items()
                        .into_iter()
                        .map(|it| it.info_hash.clone())
                        .collect();
                    let _ = app.action_tx.send(Action::BatchStart(hashes)).await;
                }
                KeyCode::Char('P') => {
                    // Batch pause all visible torrents in the current tag view
                    let hashes: Vec<String> = app
                        .filtered_items()
                        .into_iter()
                        .map(|it| it.info_hash.clone())
                        .collect();
                    let _ = app.action_tx.send(Action::BatchPause(hashes)).await;
                }
                KeyCode::Char('a') => {
                    app.modal = Modal::AddTorrent {
                        fields: [TextInput::default(), TextInput::default()],
                        active_field: 0,
                    };
                }
                KeyCode::Char('f') => {
                    if let Some(item) = app.selected_torrent() {
                        let _ = app
                            .action_tx
                            .send(Action::FetchFilesForSelection(item.info_hash.clone()))
                            .await;
                    }
                }
                KeyCode::Char('t') => {
                    if let Some(item) = app.selected_torrent() {
                        app.modal = Modal::EditTags {
                            info_hash: item.info_hash.clone(),
                            tags: TextInput::new(item.tags.join(", ")),
                        };
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(item) = app.selected_torrent() {
                        app.modal = Modal::TorrentOptions {
                            info_hash: item.info_hash.clone(),
                            fields: [
                                TextInput::new(item.max_download_limit.clone()),
                                TextInput::new(item.max_upload_limit.clone()),
                                TextInput::new(item.seed_ratio.clone()),
                                TextInput::new(item.seed_time.clone()),
                            ],
                            active_field: 0,
                        };
                    }
                }
                KeyCode::Char('g') => {
                    app.modal = Modal::GlobalOptions {
                        fields: [
                            TextInput::new(app.global_dl_limit.clone()),
                            TextInput::new(app.global_ul_limit.clone()),
                            TextInput::new(app.default_seed_ratio.clone()),
                            TextInput::new(app.default_seed_time.clone()),
                        ],
                        active_field: 0,
                    };
                }
                KeyCode::Char('v') => {
                    if let Some(item) = app.selected_torrent() {
                        let _ = app
                            .action_tx
                            .send(Action::VerifyRecheck(item.info_hash.clone()))
                            .await;
                    }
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
            }
        }

        // -----------------------------------------------------------------
        // Add torrent modal
        // -----------------------------------------------------------------
        Modal::AddTorrent {
            fields,
            active_field,
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Tab | KeyCode::Down => {
                *active_field = (*active_field + 1) % fields.len();
            }
            KeyCode::BackTab | KeyCode::Up => {
                *active_field = (*active_field + fields.len() - 1) % fields.len();
            }
            KeyCode::Enter => {
                let stripped = strip_quotes(fields[0].value());
                let tag_list = parse_tags(fields[1].value());

                if stripped.to_ascii_lowercase().starts_with("magnet:") {
                    let _ = app
                        .action_tx
                        .send(Action::AddTorrentMagnet {
                            magnet: stripped,
                            tags: tag_list,
                        })
                        .await;
                } else {
                    let clean = clean_path_str(&stripped);
                    if !clean.is_empty() {
                        let _ = app
                            .action_tx
                            .send(Action::AddTorrentPath {
                                path: clean,
                                tags: tag_list,
                            })
                            .await;
                    }
                }
                app.modal = Modal::None;
            }
            _ => {
                handle_text_input_key(&mut fields[*active_field], code, modifiers);
            }
        },

        // -----------------------------------------------------------------
        // File selection modal
        // -----------------------------------------------------------------
        Modal::FileSelection {
            info_hash,
            files,
            selected_index,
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
        Modal::EditTags { info_hash, tags } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Enter => {
                let tag_list = parse_tags(tags.value());
                let _ = app
                    .action_tx
                    .send(Action::UpdateTags {
                        info_hash: info_hash.clone(),
                        tags: tag_list,
                    })
                    .await;
                app.modal = Modal::None;
            }
            _ => {
                handle_text_input_key(tags, code, modifiers);
            }
        },

        // -----------------------------------------------------------------
        // Per-torrent options modal
        // -----------------------------------------------------------------
        Modal::TorrentOptions {
            info_hash,
            fields,
            active_field,
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Tab | KeyCode::Down => {
                *active_field = (*active_field + 1) % fields.len();
            }
            KeyCode::BackTab | KeyCode::Up => {
                *active_field = (*active_field + fields.len() - 1) % fields.len();
            }
            KeyCode::Enter => {
                let _ = app
                    .action_tx
                    .send(Action::UpdateTorrentOptions {
                        info_hash: info_hash.clone(),
                        max_dl: fields[0].value().trim().to_string(),
                        max_ul: fields[1].value().trim().to_string(),
                        ratio: fields[2].value().trim().to_string(),
                        time: fields[3].value().trim().to_string(),
                    })
                    .await;
                app.modal = Modal::None;
            }
            _ => {
                handle_text_input_key(&mut fields[*active_field], code, modifiers);
            }
        },

        // -----------------------------------------------------------------
        // Global options modal
        // -----------------------------------------------------------------
        Modal::GlobalOptions {
            fields,
            active_field,
        } => match code {
            KeyCode::Esc => {
                app.modal = Modal::None;
            }
            KeyCode::Tab | KeyCode::Down => {
                *active_field = (*active_field + 1) % fields.len();
            }
            KeyCode::BackTab | KeyCode::Up => {
                *active_field = (*active_field + fields.len() - 1) % fields.len();
            }
            KeyCode::Enter => {
                let _ = app
                    .action_tx
                    .send(Action::UpdateGlobalOptions {
                        max_dl: fields[0].value().trim().to_string(),
                        max_ul: fields[1].value().trim().to_string(),
                        ratio: fields[2].value().trim().to_string(),
                        time: fields[3].value().trim().to_string(),
                    })
                    .await;
                app.modal = Modal::None;
            }
            _ => {
                handle_text_input_key(&mut fields[*active_field], code, modifiers);
            }
        },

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
                let _ = app
                    .action_tx
                    .send(Action::DeleteTorrent {
                        info_hash: info_hash.clone(),
                        delete_files: *delete_files_from_disk,
                    })
                    .await;
                app.modal = Modal::None;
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

fn handle_text_input_key(input: &mut TextInput, code: KeyCode, modifiers: KeyModifiers) {
    if modifiers.contains(KeyModifiers::CONTROL) {
        match code {
            KeyCode::Char('u') | KeyCode::Char('U') => input.clear(),
            KeyCode::Char('a') | KeyCode::Char('A') => input.move_home(),
            KeyCode::Char('e') | KeyCode::Char('E') => input.move_end(),
            _ => {}
        }
        return;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        return;
    }
    match code {
        KeyCode::Left => input.move_left(),
        KeyCode::Right => input.move_right(),
        KeyCode::Home => input.move_home(),
        KeyCode::End => input.move_end(),
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete(),
        KeyCode::Char(c) => input.insert_char(c),
        _ => {}
    }
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in raw.split(',') {
        let tag = part.trim().to_lowercase();
        if !tag.is_empty() && seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    out
}
