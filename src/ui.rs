use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::Frame;

use crate::app::{App, Modal, TextInput, TorrentStatus};
use crate::utils::{format_bytes, format_eta, format_limit, format_speed};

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
    let rpc_badge = if app.rpc_connected {
        Span::styled(" [aria2c: active] ", Style::default().fg(Color::Green))
    } else {
        Span::styled(
            " [aria2c: disconnected] ",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )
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
            format!(" (lim: {})", format_limit(&app.global_dl_limit)),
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
            format!(" (lim: {})", format_limit(&app.global_ul_limit)),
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
    let active_tag_idx = app.tag_filter_index();
    let mut tag_spans = vec![Span::styled(
        " Tags: ",
        Style::default().fg(Color::DarkGray),
    )];

    for (i, tag) in tags.iter().enumerate() {
        let is_selected = i == active_tag_idx;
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

    let header = Row::new(vec![
        "Name", "Tags", "Size", "Progress", "Status", "DL Speed", "UL Speed", "Ratio", "ETA",
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
    .bottom_margin(0);

    let rows: Vec<Row> = filtered_items
        .iter()
        .map(|item| {
            let (status_text, status_style) = match item.status {
                TorrentStatus::Downloading => (
                    "Downloading",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                TorrentStatus::Seeding => (
                    "Seeding",
                    Style::default()
                        .fg(Color::LightBlue)
                        .add_modifier(Modifier::BOLD),
                ),
                TorrentStatus::Paused => ("Paused", Style::default().fg(Color::Yellow)),
                TorrentStatus::FetchingMetadata => {
                    ("Fetching Metadata...", Style::default().fg(Color::Magenta))
                }
                TorrentStatus::SelectFiles => (
                    "Select Files (f)",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                TorrentStatus::StoppedSaved => {
                    ("Stopped (Saved)", Style::default().fg(Color::DarkGray))
                }
                TorrentStatus::Error => (
                    "Error",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ),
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

            Row::new(vec![
                Span::raw(item.name.as_str()),
                Span::raw(tags_str),
                Span::raw(size_str),
                Span::raw(progress_str),
                Span::styled(status_text, status_style),
                Span::raw(format_speed(item.download_speed)),
                Span::raw(format_speed(item.upload_speed)),
                Span::raw(format!("{:.2}", item.ratio())),
                Span::raw(format_eta(item.eta_seconds())),
            ])
        })
        .collect();

    let widths = [
        Constraint::Min(15),    // Name (dynamically fills available width)
        Constraint::Length(14), // Tags
        Constraint::Length(10), // Size
        Constraint::Length(9),  // Progress
        Constraint::Length(18), // Status
        Constraint::Length(11), // DL Speed
        Constraint::Length(11), // UL Speed
        Constraint::Length(7),  // Ratio
        Constraint::Length(9),  // ETA
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" BitTorrent Tasks ({}) ", filtered_items.len()))
                .border_style(Style::default().fg(Color::Blue)),
        );

    let mut state = TableState::default().with_selected(app.selected_index());
    f.render_stateful_widget(table, area, &mut state);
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
        let hash_span = Span::styled(&item.info_hash, Style::default().fg(Color::Yellow));
        let sel_files_info = if item.selected_files.is_empty() {
            "All".to_string()
        } else {
            format!("Indices [{}]", item.selected_files)
        };
        let seed_time_str = if item.seed_time.is_empty() || item.seed_time == "0" {
            "∞".to_string()
        } else {
            format!("{}m", item.seed_time)
        };

        lines.push(Line::from(vec![
            Span::styled("Hash: ", Style::default().fg(Color::DarkGray)),
            hash_span,
            Span::raw(" | "),
            Span::styled("Files: ", Style::default().fg(Color::DarkGray)),
            Span::styled(sel_files_info, Style::default().fg(Color::White)),
            Span::raw(" | "),
            Span::styled("Limits: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!(
                "DL {} / UL {}",
                format_limit(&item.max_download_limit),
                format_limit(&item.max_upload_limit)
            )),
            Span::raw(" | "),
            Span::styled("Seed: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}x / {}", item.seed_ratio, seed_time_str)),
        ]));

        if let Some(ref err) = item.error_message {
            lines.push(Line::from(vec![
                Span::styled(
                    "Error: ",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ),
                Span::styled(err, Style::default().fg(Color::Red)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled("Peers: ", Style::default().fg(Color::DarkGray)),
                Span::raw(format!(
                    "{} seeders",
                    item.num_seeders.as_deref().unwrap_or("0")
                )),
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
        Span::styled("[q]:", Style::default().fg(Color::Yellow)),
        Span::raw("Quit"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

fn render_input_line(input: &TextInput, is_active: bool) -> Line<'_> {
    let text_style = Style::default().fg(Color::Cyan);
    if !is_active {
        return Line::from(vec![
            Span::raw("> "),
            Span::styled(input.value(), text_style),
        ]);
    }

    let (before, at_cursor, after) = input.split_for_cursor();
    let cursor_style = Style::default().fg(Color::Black).bg(Color::Yellow);
    let cursor_span = match at_cursor {
        Some(ch) => Span::styled(ch.to_string(), cursor_style),
        None => Span::styled(" ", cursor_style),
    };

    Line::from(vec![
        Span::raw("> "),
        Span::styled(before, text_style),
        cursor_span,
        Span::styled(after, text_style),
    ])
}

fn render_form_modal(
    f: &mut Frame,
    title: &str,
    fields: &[(&str, &TextInput)],
    active_field: usize,
    submit_label: &str,
) {
    let desired_height = (fields.len() as u16) * 2 + 4;
    let area = centered_rect_fixed(68, desired_height, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", title))
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut constraints: Vec<Constraint> = vec![Constraint::Length(2); fields.len()];
    constraints.push(Constraint::Min(1));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    for (i, (label, input)) in fields.iter().enumerate() {
        let is_active = i == active_field;
        let lbl_style = if is_active {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        let p = Paragraph::new(vec![
            Line::from(Span::styled(*label, lbl_style)),
            render_input_line(input, is_active),
        ]);
        f.render_widget(p, chunks[i]);
    }

    let mut legend_spans = Vec::new();
    if fields.len() > 1 {
        legend_spans.push(Span::styled(
            "[Tab/Up/Down]",
            Style::default().fg(Color::Yellow),
        ));
        legend_spans.push(Span::raw(" Switch  "));
    }
    legend_spans.extend([
        Span::styled("[Ctrl+U]", Style::default().fg(Color::DarkGray)),
        Span::raw(" Clear  "),
        Span::styled("[Enter]", Style::default().fg(Color::Green)),
        Span::raw(format!(" {}  ", submit_label)),
        Span::styled("[Esc]", Style::default().fg(Color::Red)),
        Span::raw(" Cancel"),
    ]);

    f.render_widget(
        Paragraph::new(Line::from(legend_spans)),
        chunks[fields.len()],
    );
}

fn render_modal(f: &mut Frame, app: &App) {
    match &app.modal {
        Modal::None => {}
        Modal::AddTorrent {
            fields,
            active_field,
        } => {
            render_form_modal(
                f,
                "Add BitTorrent (.torrent or magnet:)",
                &[
                    ("File path or magnet: URI:", &fields[0]),
                    ("Initial tags (comma-separated, optional):", &fields[1]),
                ],
                *active_field,
                "Add",
            );
        }
        Modal::EditTags { tags, .. } => {
            render_form_modal(
                f,
                "Edit Torrent Tags",
                &[("Enter comma-separated tags (e.g. linux, iso, arch):", tags)],
                0,
                "Save",
            );
        }
        Modal::TorrentOptions {
            fields,
            active_field,
            ..
        } => {
            render_form_modal(
                f,
                "Per-Torrent Options",
                &[
                    ("Max Download Limit (0 = unlim, e.g. 500K, 5M):", &fields[0]),
                    ("Max Upload Limit (0 = unlim, e.g. 200K, 2M):", &fields[1]),
                    ("Seed Ratio Target (e.g. 1.0, 0.0 = unlimited):", &fields[2]),
                    (
                        "Seed Time Target in minutes (0 = unlim, e.g. 60):",
                        &fields[3],
                    ),
                ],
                *active_field,
                "Save",
            );
        }
        Modal::GlobalOptions {
            fields,
            active_field,
        } => {
            render_form_modal(
                f,
                "Global Limits & Seeding Options",
                &[
                    (
                        "Max Overall Download Limit (0 = unlim, e.g. 10M):",
                        &fields[0],
                    ),
                    ("Max Overall Upload Limit (0 = unlim, e.g. 5M):", &fields[1]),
                    ("Default Seed Ratio (e.g. 1.0):", &fields[2]),
                    (
                        "Default Seed Time in minutes (0 = unlim, e.g. 60):",
                        &fields[3],
                    ),
                ],
                *active_field,
                "Save",
            );
        }
        Modal::FileSelection {
            files,
            selected_index,
            ..
        } => {
            let area = centered_rect(80, 75, f.area());
            f.render_widget(Clear, area);

            let selected_count = files.iter().filter(|f| f.selected).count();
            let block = Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " File Selection ({}/{} selected) ",
                    selected_count,
                    files.len()
                ))
                .border_style(Style::default().fg(Color::Yellow));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(3), Constraint::Length(2)])
                .split(inner);

            let visible_height = chunks[0].height as usize;
            let start_idx = if visible_height > 0 && *selected_index >= visible_height {
                *selected_index - visible_height + 1
            } else {
                0
            };

            let lines: Vec<Line> = files
                .iter()
                .enumerate()
                .skip(start_idx)
                .take(visible_height)
                .map(|(i, file)| {
                    let is_cur = i == *selected_index;
                    let check = if file.selected { "[x]" } else { "[ ]" };
                    let size_str = format_bytes(file.length);
                    let line_str = format!(
                        "{} {:>3}. {:<10} {}",
                        check, file.index, size_str, file.path
                    );

                    if is_cur {
                        Line::from(Span::styled(
                            line_str,
                            Style::default()
                                .bg(Color::DarkGray)
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ))
                    } else {
                        let color = if file.selected {
                            Color::White
                        } else {
                            Color::DarkGray
                        };
                        Line::from(Span::styled(line_str, Style::default().fg(color)))
                    }
                })
                .collect();

            f.render_widget(Paragraph::new(lines), chunks[0]);

            let legend = Paragraph::new(vec![Line::from(vec![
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
            ])]);
            f.render_widget(legend, chunks[1]);
        }
        Modal::DeleteConfirm {
            name,
            delete_files_from_disk,
            ..
        } => {
            let area = centered_rect_fixed(70, 11, f.area());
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
                    Constraint::Length(3),
                    Constraint::Length(2),
                    Constraint::Min(1),
                ])
                .split(inner);

            let prompt = Paragraph::new(vec![Line::from(vec![
                Span::styled("Target: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    name,
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            ])]);
            f.render_widget(prompt, chunks[0]);

            let opt1_style = if !*delete_files_from_disk {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let opt2_style = if *delete_files_from_disk {
                Style::default()
                    .fg(Color::White)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD)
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
                Paragraph::new(Line::from(vec![Span::styled(
                    " CAUTION: Downloaded files will be permanently erased from your disk! ",
                    Style::default().fg(Color::White).bg(Color::Red),
                )]))
            } else {
                Paragraph::new(Line::from(vec![Span::styled(
                    " Downloaded payload files will remain intact in your download folder. ",
                    Style::default().fg(Color::Green),
                )]))
            };
            f.render_widget(warning, chunks[2]);

            let legend = if *delete_files_from_disk {
                Paragraph::new(Line::from(vec![
                    Span::styled("[1/2 or Up/Down]", Style::default().fg(Color::Yellow)),
                    Span::raw(" Switch  "),
                    Span::styled(
                        "[y / Enter]",
                        Style::default()
                            .fg(Color::LightRed)
                            .add_modifier(Modifier::BOLD),
                    ),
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
            let area = centered_rect(72, 55, f.area());
            f.render_widget(Clear, area);

            let block = Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " New Torrents Detected in .torrent/ ({}) ",
                    torrents.len()
                ))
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

            let items: Vec<ListItem> = torrents
                .iter()
                .map(|candidate| {
                    let checkbox = if candidate.selected { "[x] " } else { "[ ] " };
                    let name_style = if candidate.selected {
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
                        Span::styled(&candidate.name, name_style),
                        Span::raw(" "),
                        Span::styled(
                            format!(
                                "({})",
                                &candidate.info_hash[..8.min(candidate.info_hash.len())]
                            ),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                })
                .collect();

            let list = List::new(items).highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            );
            let mut list_state = ListState::default().with_selected(if torrents.is_empty() {
                None
            } else {
                Some((*selected_index).min(torrents.len() - 1))
            });
            f.render_stateful_widget(list, chunks[1], &mut list_state);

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
            let area = centered_rect_fixed(60, 8, f.area());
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

fn centered_rect_fixed(percent_x: u16, height: u16, r: Rect) -> Rect {
    let box_height = height.min(r.height);
    let top_pad = r.height.saturating_sub(box_height) / 2;
    let width = ((u32::from(r.width) * u32::from(percent_x)) / 100) as u16;
    let box_width = width.max(50).min(r.width);
    let left_pad = r.width.saturating_sub(box_width) / 2;

    Rect::new(
        r.x.saturating_add(left_pad),
        r.y.saturating_add(top_pad),
        box_width,
        box_height,
    )
}
