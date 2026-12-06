use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Row, Table, Wrap};

use crate::app::{App, Modal, TorrentStatus};
use crate::utils::{format_bytes, format_eta, format_speed};


pub fn render(f: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4), // Header + Tag Filter Bar
            Constraint::Min(6),    // Main Table
            Constraint::Length(5), // Detail & Help Bar
        ])
        .split(f.area());

    render_header(f, app, chunks[0]);
    render_table(f, app, chunks[1]);
    render_footer(f, app, chunks[2]);

    render_modal(f, app);
}

fn render_header(f: &mut Frame, app: &App, area: Rect) {
    let header_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Length(2)])
        .split(area);

    // Top row: App title + directory + RPC badge | Speeds and limits
    let rpc_badge = if app.is_working() {
        Span::styled(
            format!(" [aria2c: updating {}] ", app.spinner_frame()),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" [aria2c: active] ", Style::default().fg(Color::Green))
    };

    let dl_spd = app.global_stat.download_speed.parse::<u64>().unwrap_or(0);
    let ul_spd = app.global_stat.upload_speed.parse::<u64>().unwrap_or(0);

    let left_spans = vec![
        Span::styled(
            " GRAV-ARIA2 ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("dir: {}", app.dir.display()),
            Style::default().fg(Color::Yellow),
        ),
        rpc_badge,
    ];

    let right_spans = vec![
        Span::styled("DL: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format_speed(dl_spd),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" (lim: {})", app.global_limits.max_overall_download_limit),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw("  "),
        Span::styled("UL: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format_speed(ul_spd),
            Style::default()
                .fg(Color::LightBlue)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" (lim: {})", app.global_limits.max_overall_upload_limit),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw(" "),
    ];

    let row_layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(header_chunks[0]);

    f.render_widget(Paragraph::new(Line::from(left_spans)), row_layout[0]);
    f.render_widget(
        Paragraph::new(Line::from(right_spans)).alignment(Alignment::Right),
        row_layout[1],
    );

    // Bottom row: Tag Filter Bar
    let tags = app.available_tags();
    let mut tag_spans = vec![Span::styled(
        " Tags: ",
        Style::default().fg(Color::DarkGray),
    )];

    for (i, tag) in tags.iter().enumerate() {
        let is_selected = i == app.tag_filter_index;
        let style = if is_selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        tag_spans.push(Span::styled(format!(" [{}] ", tag), style));
        tag_spans.push(Span::raw(" "));
    }

    f.render_widget(Paragraph::new(Line::from(tag_spans)), header_chunks[1]);
}

fn render_table(f: &mut Frame, app: &App, area: Rect) {
    let filtered_items = app.filtered_items();
    let total_count = filtered_items.len();

    let header = Row::new(vec![
        "Name",
        "Tags",
        "Size",
        "Progress",
        "Status",
        "DL Speed",
        "UL Speed",
        "Ratio",
        "ETA",
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
    .bottom_margin(0);

    // Borders (2 lines) + Table Header (1 line) = 3 lines overhead
    let visible_rows = (area.height.saturating_sub(3) as usize).max(1);

    let start_idx = if total_count <= visible_rows {
        0
    } else if app.selected_index >= visible_rows {
        (app.selected_index + 1)
            .saturating_sub(visible_rows)
            .min(total_count.saturating_sub(visible_rows))
    } else {
        0
    };
    let end_idx = (start_idx + visible_rows).min(total_count);

    let rows: Vec<Row> = if total_count == 0 {
        Vec::new()
    } else {
        filtered_items[start_idx..end_idx]
            .iter()
            .enumerate()
            .map(|(rel_idx, item)| {
                let actual_idx = start_idx + rel_idx;
                let is_selected = actual_idx == app.selected_index;

                let (status_text, status_style) = if let Some(pending) = app.pending_action_for(&item.info_hash) {
                    match pending {
                        crate::app::PendingAction::Pausing => (
                            format!("Pausing... {}", app.spinner_frame()),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        crate::app::PendingAction::Starting => (
                            format!("Starting... {}", app.spinner_frame()),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        crate::app::PendingAction::Checking => (
                            format!("Checking... {}", app.spinner_frame()),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        crate::app::PendingAction::Deleting => (
                            format!("Deleting... {}", app.spinner_frame()),
                            Style::default()
                                .fg(Color::Red)
                                .add_modifier(Modifier::BOLD),
                        ),
                    }
                } else {
                    match item.status {
                        TorrentStatus::Downloading => (
                            "Downloading".to_string(),
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        ),
                        TorrentStatus::Seeding => (
                            "Seeding".to_string(),
                            Style::default()
                                .fg(Color::LightBlue)
                                .add_modifier(Modifier::BOLD),
                        ),
                        TorrentStatus::Paused => ("Paused".to_string(), Style::default().fg(Color::Yellow)),
                        TorrentStatus::FetchingMetadata => (
                            format!("Fetching Meta {}", app.spinner_frame()),
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        TorrentStatus::SelectFiles => (
                            "Select Files (f)".to_string(),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        TorrentStatus::StoppedSaved => {
                            ("Stopped (Saved)".to_string(), Style::default().fg(Color::DarkGray))
                        }
                        TorrentStatus::Error => {
                            ("Error".to_string(), Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
                        }
                    }
                };

                let progress_str = if item.status == TorrentStatus::FetchingMetadata {
                    "-".to_string()
                } else {
                    format!("{:.1}%", item.progress_pct())
                };

                let tags_str = if item.tags.is_empty() {
                    "-".to_string()
                } else {
                    item.tags.join(",")
                };

                let size_str = if item.size_bytes == 0 {
                    "-".to_string()
                } else {
                    format_bytes(item.size_bytes)
                };

                let dl_spd_str = format_speed(item.download_speed);
                let ul_spd_str = format_speed(item.upload_speed);
                let ratio_str = format!("{:.2}", item.ratio());
                let eta_str = format_eta(item.eta_seconds());

                let row = Row::new(vec![
                    Span::raw(truncate_str(&item.name, 45)),
                    Span::raw(truncate_str(&tags_str, 15)),
                    Span::raw(size_str),
                    Span::raw(progress_str),
                    Span::styled(status_text, status_style),
                    Span::raw(dl_spd_str),
                    Span::raw(ul_spd_str),
                    Span::raw(ratio_str),
                    Span::raw(eta_str),
                ]);

                if is_selected {
                    row.style(
                        Style::default()
                            .bg(Color::DarkGray)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    row
                }
            })
            .collect()
    };

    let widths = [
        Constraint::Percentage(32), // Name
        Constraint::Length(12),     // Tags
        Constraint::Length(10),     // Size
        Constraint::Length(9),      // Progress
        Constraint::Length(18),     // Status
        Constraint::Length(11),     // DL Speed
        Constraint::Length(11),     // UL Speed
        Constraint::Length(7),      // Ratio
        Constraint::Length(9),      // ETA
    ];

    let title = if app.is_working() {
        if total_count > 0 {
            format!(
                " BitTorrent Tasks [{}/{}] [Updating {}] ",
                app.selected_index + 1,
                total_count,
                app.spinner_frame()
            )
        } else {
            format!(" BitTorrent Tasks [Updating {}] ", app.spinner_frame())
        }
    } else if total_count > 0 {
        format!(" BitTorrent Tasks [{}/{}] ", app.selected_index + 1, total_count)
    } else {
        " BitTorrent Tasks ".to_string()
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(Style::default().fg(Color::Blue)),
        );

    f.render_widget(table, area);
}

fn render_footer(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Details & Controls ")
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let sel = app.selected_torrent();
    let mut lines = Vec::new();

    if let Some(item) = sel {
        // Line 1: InfoHash and Name
        let hash_span = Span::styled(&item.info_hash, Style::default().fg(Color::Yellow));
        let sel_files_info = if item.selected_files.is_empty() {
            "All".to_string()
        } else {
            format!("Indices [{}]", item.selected_files)
        };

        let mut line1_spans = vec![
            Span::styled("Hash: ", Style::default().fg(Color::DarkGray)),
            hash_span,
            Span::raw(" | "),
            Span::styled("Files: ", Style::default().fg(Color::DarkGray)),
            Span::styled(sel_files_info, Style::default().fg(Color::White)),
            Span::raw(" | "),
            Span::styled("Limits: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("DL {} / UL {}", item.max_download_limit, item.max_upload_limit)),
            Span::raw(" | "),
            Span::styled("Seed: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}x / {}m", item.seed_ratio, item.seed_time)),
        ];

        if let Some(pending) = app.pending_action_for(&item.info_hash) {
            line1_spans.push(Span::raw(" | "));
            line1_spans.push(Span::styled(
                format!("[{} {}]", pending.label(), app.spinner_frame()),
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ));
        }

        lines.push(Line::from(line1_spans));

        if let Some(ref err) = item.error_message {
            lines.push(Line::from(vec![
                Span::styled("Error: ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
                Span::styled(err, Style::default().fg(Color::Red)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled("Peers: ", Style::default().fg(Color::DarkGray)),
                Span::raw(format!("{} seeders", item.num_seeders.as_deref().unwrap_or("0"))),
                Span::raw(" | "),
                Span::styled("Connections: ", Style::default().fg(Color::DarkGray)),
                Span::raw(item.connections.as_deref().unwrap_or("0")),
            ]));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "No torrent selected. Press 'a' to add a torrent.",
            Style::default().fg(Color::DarkGray),
        )));
        lines.push(Line::default());
    }

    // Legend line
    lines.push(Line::from(vec![
        Span::styled("[j/k]:", Style::default().fg(Color::Yellow)),
        Span::raw("Nav "),
        Span::styled("[Tab]:", Style::default().fg(Color::Yellow)),
        Span::raw("Tag "),
        Span::styled("[s/Space]:", Style::default().fg(Color::Yellow)),
        Span::raw("Toggle "),
        Span::styled("[S/P]:", Style::default().fg(Color::Yellow)),
        Span::raw("Batch "),
        Span::styled("[a]:", Style::default().fg(Color::Yellow)),
        Span::raw("Add "),
        Span::styled("[f]:", Style::default().fg(Color::Yellow)),
        Span::raw("Files "),
        Span::styled("[t]:", Style::default().fg(Color::Yellow)),
        Span::raw("Tags "),
        Span::styled("[o]:", Style::default().fg(Color::Yellow)),
        Span::raw("Opts "),
        Span::styled("[g]:", Style::default().fg(Color::Yellow)),
        Span::raw("Global "),
        Span::styled("[v]:", Style::default().fg(Color::Yellow)),
        Span::raw("Verify "),
        Span::styled("[d]:", Style::default().fg(Color::Yellow)),
        Span::raw("Del "),
        Span::styled("[D]:", Style::default().fg(Color::LightRed)),
        Span::raw("Del+Data "),
        Span::styled("[r]:", Style::default().fg(Color::Yellow)),
        Span::raw("Refresh "),
        Span::styled("[q]:", Style::default().fg(Color::Yellow)),
        Span::raw("Quit"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

fn render_input_line(text: &str, cursor_pos: usize, is_active: bool) -> Line<'static> {
    if !is_active {
        return Line::from(vec![
            Span::raw("> "),
            Span::styled(text.to_string(), Style::default().fg(Color::Cyan)),
        ]);
    }

    let char_count = text.chars().count();
    let pos = cursor_pos.min(char_count);

    let before: String = text.chars().take(pos).collect();
    let cursor_char: String = text.chars().skip(pos).take(1).collect();
    let after: String = text.chars().skip(pos + 1).collect();

    let display_cursor = if cursor_char.is_empty() {
        " ".to_string()
    } else {
        cursor_char
    };

    Line::from(vec![
        Span::raw("> "),
        Span::styled(before, Style::default().fg(Color::Cyan)),
        Span::styled(
            display_cursor,
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(after, Style::default().fg(Color::Cyan)),
    ])
}

fn render_modal(f: &mut Frame, app: &App) {
    match &app.modal {
        Modal::None => {}
        Modal::AddTorrent {
            path_or_magnet,
            tags,
            active_field,
            cursor_pos,
        } => {
            let area = centered_rect(65, 30, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Add BitTorrent (.torrent or magnet:) ")
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2), // Path/Magnet label + input
                    Constraint::Length(2), // Tags label + input
                    Constraint::Length(1), // Help legend
                ])
                .split(inner);

            let f0_style = if *active_field == 0 {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            let f1_style = if *active_field == 1 {
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };

            let p0 = Paragraph::new(vec![
                Line::from(Span::styled("File path or magnet: URI:", f0_style)),
                render_input_line(path_or_magnet, *cursor_pos, *active_field == 0),
            ]);
            f.render_widget(p0, chunks[0]);

            let p1 = Paragraph::new(vec![
                Line::from(Span::styled("Initial tags (comma-separated, optional):", f1_style)),
                render_input_line(tags, *cursor_pos, *active_field == 1),
            ]);
            f.render_widget(p1, chunks[1]);

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Tab/Down/Up]", Style::default().fg(Color::Yellow)),
                Span::raw(" Switch  "),
                Span::styled("[Enter]", Style::default().fg(Color::Green)),
                Span::raw(" Add  "),
                Span::styled("[Esc]", Style::default().fg(Color::Red)),
                Span::raw(" Cancel"),
            ]));
            f.render_widget(legend, chunks[2]);
        }
        Modal::FileSelection {
            files,
            selected_index,
            ..
        } => {
            let area = centered_rect(80, 75, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" File Selection Modal (Choose files to download) ")
                .border_style(Style::default().fg(Color::Yellow));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Length(2)])
                .split(inner);

            // Render scrollable file list
            let total_files = files.len();
            let visible_height = chunks[0].height as usize;
            let start_idx = if *selected_index >= visible_height {
                *selected_index - visible_height + 1
            } else {
                0
            };
            let end_idx = (start_idx + visible_height).min(total_files);

            let mut lines = Vec::new();
            for (i, file) in files.iter().enumerate().take(end_idx).skip(start_idx) {
                let is_cur = i == *selected_index;
                let check = if file.selected { "[x]" } else { "[ ]" };
                let size_str = format_bytes(file.length);

                let line_str = format!(
                    "{} {:>3}. {:<10} {}",
                    check, file.index, size_str, file.path
                );

                if is_cur {
                    lines.push(Line::from(Span::styled(
                        line_str,
                        Style::default()
                            .bg(Color::DarkGray)
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    )));
                } else {
                    let color = if file.selected {
                        Color::White
                    } else {
                        Color::DarkGray
                    };
                    lines.push(Line::from(Span::styled(line_str, Style::default().fg(color))));
                }
            }

            f.render_widget(Paragraph::new(lines), chunks[0]);

            let legend = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled("[j/k / Up/Down]", Style::default().fg(Color::Yellow)),
                    Span::raw(" Move  "),
                    Span::styled("[Space]", Style::default().fg(Color::Cyan)),
                    Span::raw(" Toggle  "),
                    Span::styled("[a]", Style::default().fg(Color::Cyan)),
                    Span::raw(" All  "),
                    Span::styled("[n]", Style::default().fg(Color::Cyan)),
                    Span::raw(" None  "),
                    Span::styled("[Enter]", Style::default().fg(Color::Green)),
                    Span::raw(" Confirm & Start  "),
                    Span::styled("[Esc]", Style::default().fg(Color::Red)),
                    Span::raw(" Cancel"),
                ]),
            ]);
            f.render_widget(legend, chunks[1]);
        }
        Modal::EditTags { tags, cursor_pos, .. } => {
            let area = centered_rect(55, 20, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Edit Torrent Tags ")
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Length(1)])
                .split(inner);

            let input_lines = vec![
                Line::from("Enter comma-separated tags (e.g. linux, iso, arch):"),
                render_input_line(tags, *cursor_pos, true),
            ];
            f.render_widget(Paragraph::new(input_lines), chunks[0]);

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Enter]", Style::default().fg(Color::Green)),
                Span::raw(" Save  "),
                Span::styled("[Esc]", Style::default().fg(Color::Red)),
                Span::raw(" Cancel"),
            ]));
            f.render_widget(legend, chunks[1]);
        }
        Modal::TorrentOptions {
            max_download_limit,
            max_upload_limit,
            seed_ratio,
            seed_time,
            active_field,
            cursor_pos,
            ..
        } => {
            let area = centered_rect(65, 45, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Per-Torrent Options ")
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(1),
                ])
                .split(inner);

            let fields = [
                ("Max Download Limit (0 = unlim, e.g. 500K, 5M):", max_download_limit),
                ("Max Upload Limit (0 = unlim, e.g. 200K, 2M):", max_upload_limit),
                ("Seed Ratio Target (e.g. 1.0, 0.0 = unlimited):", seed_ratio),
                ("Seed Time Target in minutes (0 = unlim, e.g. 60):", seed_time),
            ];

            for (i, (label, val)) in fields.iter().enumerate() {
                let is_active = i == *active_field;
                let lbl_style = if is_active {
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };

                let p = Paragraph::new(vec![
                    Line::from(Span::styled(*label, lbl_style)),
                    render_input_line(val, *cursor_pos, is_active),
                ]);
                f.render_widget(p, chunks[i]);
            }

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Tab/Down/Up]", Style::default().fg(Color::Yellow)),
                Span::raw(" Switch  "),
                Span::styled("[Enter]", Style::default().fg(Color::Green)),
                Span::raw(" Save  "),
                Span::styled("[Esc]", Style::default().fg(Color::Red)),
                Span::raw(" Cancel"),
            ]));
            f.render_widget(legend, chunks[4]);
        }
        Modal::GlobalOptions {
            max_overall_download_limit,
            max_overall_upload_limit,
            default_seed_ratio,
            default_seed_time,
            active_field,
            cursor_pos,
            ..
        } => {
            let area = centered_rect(65, 45, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Global Limits & Seeding Options ")
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Length(1),
                ])
                .split(inner);

            let fields = [
                ("Max Overall Download Limit (0 = unlim, e.g. 10M):", max_overall_download_limit),
                ("Max Overall Upload Limit (0 = unlim, e.g. 5M):", max_overall_upload_limit),
                ("Default Seed Ratio (e.g. 1.0):", default_seed_ratio),
                ("Default Seed Time in minutes (0 = unlim, e.g. 60):", default_seed_time),
            ];

            for (i, (label, val)) in fields.iter().enumerate() {
                let is_active = i == *active_field;
                let lbl_style = if is_active {
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };

                let p = Paragraph::new(vec![
                    Line::from(Span::styled(*label, lbl_style)),
                    render_input_line(val, *cursor_pos, is_active),
                ]);
                f.render_widget(p, chunks[i]);
            }

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Tab/Down/Up]", Style::default().fg(Color::Yellow)),
                Span::raw(" Switch  "),
                Span::styled("[Enter]", Style::default().fg(Color::Green)),
                Span::raw(" Save  "),
                Span::styled("[Esc]", Style::default().fg(Color::Red)),
                Span::raw(" Cancel"),
            ]));
            f.render_widget(legend, chunks[4]);
        }
        Modal::DeleteConfirm {
            name,
            delete_files_from_disk,
            ..
        } => {
            let area = centered_rect(68, 38, f.area());
            f.render_widget(Clear, area);

            let border_color = if *delete_files_from_disk {
                Color::LightRed
            } else {
                Color::Yellow
            };

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Delete Torrent Confirmation ")
                .border_style(Style::default().fg(border_color));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Length(4),
                    Constraint::Length(2),
                    Constraint::Length(1),
                ])
                .split(inner);

            let prompt = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled("Target: ", Style::default().fg(Color::DarkGray)),
                    Span::styled(name, Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                ]),
            ]);
            f.render_widget(prompt, chunks[0]);

            let opt1_style = if !*delete_files_from_disk {
                Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let opt2_style = if *delete_files_from_disk {
                Style::default().fg(Color::White).bg(Color::Red).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            let options = Paragraph::new(vec![
                Line::from(Span::styled(
                    " [1] Remove from TUI and .torrent/ ONLY (Keep payload files on disk)",
                    opt1_style,
                )),
                Line::from(Span::styled(
                    " [2] PERMANENTLY DELETE payload data files from disk AND remove torrent",
                    opt2_style,
                )),
            ]);
            f.render_widget(options, chunks[1]);

            let warning = if *delete_files_from_disk {
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " CAUTION: Downloaded files will be permanently erased from your disk! ",
                        Style::default().fg(Color::White).bg(Color::Red),
                    ),
                ]))
            } else {
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " Downloaded payload files will remain intact in your download folder. ",
                        Style::default().fg(Color::Green),
                    ),
                ]))
            };
            f.render_widget(warning, chunks[2]);

            let legend = if *delete_files_from_disk {
                Paragraph::new(Line::from(vec![
                    Span::styled("[1/2 or Up/Down]", Style::default().fg(Color::Yellow)),
                    Span::raw(" Switch  "),
                    Span::styled("[y / Enter]", Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD)),
                    Span::raw(" CONFIRM DELETE DATA  "),
                    Span::styled("[Esc / n]", Style::default().fg(Color::Cyan)),
                    Span::raw(" Cancel"),
                ]))
            } else {
                Paragraph::new(Line::from(vec![
                    Span::styled("[1/2 or Up/Down]", Style::default().fg(Color::Yellow)),
                    Span::raw(" Switch  "),
                    Span::styled("[Enter]", Style::default().fg(Color::Green)),
                    Span::raw(" Confirm Remove  "),
                    Span::styled("[Esc / n]", Style::default().fg(Color::Cyan)),
                    Span::raw(" Cancel"),
                ]))
            };
            f.render_widget(legend, chunks[3]);
        }
        Modal::NewTorrentsFound {
            torrents,
            selected_index,
        } => {
            let area = centered_rect(72, 50, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(" New BitTorrent Files Detected ")
                .border_style(Style::default().fg(Color::Cyan));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Min(3),
                    Constraint::Length(2),
                ])
                .split(inner);

            let intro = Paragraph::new(vec![
                Line::from(Span::styled(
                    "The following .torrent files were found and are not yet in state:",
                    Style::default().fg(Color::White),
                )),
                Line::from(Span::styled(
                    "Would you like to import and start downloading them?",
                    Style::default().fg(Color::DarkGray),
                )),
            ]);
            f.render_widget(intro, chunks[0]);

            let total_candidates = torrents.len();
            let visible_height = chunks[1].height as usize;
            let start_idx = if total_candidates <= visible_height {
                0
            } else if *selected_index >= visible_height {
                (*selected_index + 1)
                    .saturating_sub(visible_height)
                    .min(total_candidates.saturating_sub(visible_height))
            } else {
                0
            };
            let end_idx = (start_idx + visible_height).min(total_candidates);

            let items: Vec<ListItem> = torrents[start_idx..end_idx]
                .iter()
                .enumerate()
                .map(|(rel_idx, candidate)| {
                    let actual_idx = start_idx + rel_idx;
                    let checkbox = if candidate.selected { "[x] " } else { "[ ] " };
                    let is_active = actual_idx == *selected_index;
                    let style = if is_active {
                        Style::default().fg(Color::Black).bg(Color::Cyan)
                    } else if candidate.selected {
                        Style::default().fg(Color::White)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            checkbox,
                            if candidate.selected {
                                Style::default().fg(Color::Green)
                            } else {
                                Style::default().fg(Color::DarkGray)
                            },
                        ),
                        Span::styled(&candidate.name, style),
                        Span::raw(" "),
                        Span::styled(
                            format!("({})", &candidate.info_hash[..8.min(candidate.info_hash.len())]),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                })
                .collect();

            let list = List::new(items);
            f.render_widget(list, chunks[1]);

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Space]", Style::default().fg(Color::Yellow)),
                Span::raw(" Toggle  "),
                Span::styled("[a/n]", Style::default().fg(Color::Yellow)),
                Span::raw(" All/None  "),
                Span::styled("[Enter/y]", Style::default().fg(Color::Green)),
                Span::raw(" Start  "),
                Span::styled("[s]", Style::default().fg(Color::Cyan)),
                Span::raw(" Stopped  "),
                Span::styled("[Esc]", Style::default().fg(Color::Red)),
                Span::raw(" Ignore"),
            ]));
            f.render_widget(legend, chunks[2]);
        }
        Modal::Message {
            title,
            message,
            is_error,
        } => {
            let area = centered_rect(55, 25, f.area());
            f.render_widget(Clear, area);

            let border_color = if *is_error { Color::Red } else { Color::Cyan };
            let block = Block::default()
                .borders(Borders::ALL)
                .title(format!(" {} ", title))
                .border_style(Style::default().fg(border_color));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(2), Constraint::Length(1)])
                .split(inner);

            let msg_paragraph = Paragraph::new(message.as_str())
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(Color::White));
            f.render_widget(msg_paragraph, chunks[0]);

            let legend = Paragraph::new(Line::from(vec![
                Span::styled("[Enter / Esc]", Style::default().fg(Color::Yellow)),
                Span::raw(" Close"),
            ]));
            f.render_widget(legend, chunks[1]);
        }
    }
}

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_len.saturating_sub(3)).collect();
        format!("{}...", truncated)
    }
}
fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
