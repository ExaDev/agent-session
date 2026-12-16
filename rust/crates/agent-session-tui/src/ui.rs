//! Deterministic `ratatui` renderer across the four synchronized Agent Session TUI views
//! and guided mutation confirmation overlay.

use crate::state::{AppState, ViewTab, WorkflowKind, WorkflowPreview};
use agent_session::SessionEntry;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Row, Table, Tabs, Wrap};

/// Renders the entire Agent Session TUI screen onto `frame` cleanly and deterministically.
pub fn render(state: &AppState, frame: &mut Frame) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    render_header(state, frame, chunks[0]);
    match state.active_tab {
        ViewTab::Browser => render_browser(state, frame, chunks[1]),
        ViewTab::Explorer => render_explorer(state, frame, chunks[1]),
        ViewTab::Inspector => render_inspector(state, frame, chunks[1]),
        ViewTab::Workflow => render_workflow_view(state, frame, chunks[1]),
    }
    render_footer(state, frame, chunks[2]);

    if let Some(preview) = &state.workflow_modal {
        render_workflow_modal(preview, frame, frame.area());
    }
}

fn render_header(state: &AppState, frame: &mut Frame, area: Rect) {
    let titles = [
        Line::from("[1] Browser"),
        Line::from("[2] Explorer"),
        Line::from("[3] Inspector"),
        Line::from("[4] Workflow"),
    ];
    let tabs = Tabs::new(titles)
        .select(state.active_tab.index())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Agent Session TUI (Read-Safe)"),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        );
    frame.render_widget(tabs, area);
}

fn render_browser(state: &AppState, frame: &mut Frame, area: Rect) {
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(5)])
        .split(area);

    let filter_title = if state.filter_editing {
        "Filter (ACTIVE - substring or Trilean JSON `{...}`)"
    } else {
        "Filter (press `/` to search or pass Trilean JSON `{...}`)"
    };
    let filter_body = if let Some(err) = &state.filter_error {
        format!("{}  [ERROR: {}]", state.filter_input, err)
    } else if state.filter_input.is_empty() {
        "(showing all sessions)".to_owned()
    } else {
        state.filter_input.clone()
    };
    let filter_widget = Paragraph::new(filter_body)
        .block(Block::default().borders(Borders::ALL).title(filter_title));
    frame.render_widget(filter_widget, layout[0]);

    let rows: Vec<Row<'_>> = state
        .filtered_indices
        .iter()
        .enumerate()
        .filter_map(|(pos, &idx)| {
            let row = state.sessions.get(idx)?;
            let marker = if pos == state.selected_session {
                ">"
            } else {
                " "
            };
            let badge = format!("[{}]", row.discovered.harness.as_str());
            let identity = row
                .discovered
                .identity_id
                .clone()
                .unwrap_or_else(|| "-".to_owned());
            let cwd = row
                .cwd
                .clone()
                .unwrap_or_else(|| row.discovered.path.display().to_string());
            let metrics = format!(
                "s:{} e:{} ep:{} sync:{}",
                row.stream_count, row.entry_count, row.compaction_epochs, row.sync_peer_count
            );
            let style = if pos == state.selected_session {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Some(
                Row::new(vec![
                    marker.to_owned(),
                    badge,
                    identity,
                    row.discovered.native_session_id.clone(),
                    cwd,
                    metrics,
                ])
                .style(style),
            )
        })
        .collect();

    let header = Row::new([
        "",
        "Harness",
        "Identity",
        "Session ID",
        "Workspace",
        "Metrics",
    ])
    .style(Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
    let table = Table::new(
        rows,
        [
            Constraint::Length(2),
            Constraint::Length(14),
            Constraint::Length(12),
            Constraint::Length(24),
            Constraint::Min(20),
            Constraint::Length(24),
        ],
    )
    .header(header)
    .block(Block::default().borders(Borders::ALL).title(format!(
        "Cross-Harness Sessions ({})",
        state.filtered_indices.len()
    )));
    frame.render_widget(table, layout[1]);
}

fn render_explorer(state: &AppState, frame: &mut Frame, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(area);

    let stream_items: Vec<ListItem<'_>> = match &state.loaded_session {
        Some(session) => session
            .streams
            .iter()
            .map(|s| {
                let active_tag = state
                    .active_branch
                    .as_ref()
                    .filter(|b| b.stream.id == s.id)
                    .map_or("", |_| " *active*");
                let line = format!(
                    "{} ({:?}) leaf={}{}",
                    s.id,
                    s.kind,
                    s.active_leaf_id.as_deref().unwrap_or("-"),
                    active_tag
                );
                ListItem::new(line)
            })
            .collect(),
        None => vec![ListItem::new("(no session loaded)")],
    };
    let streams_list = List::new(stream_items).block(
        Block::default()
            .borders(Borders::ALL)
            .title("ExecutionStreams & Active Leaves"),
    );
    frame.render_widget(streams_list, cols[0]);

    let entries = state.visible_entries();
    let omitted_set = state
        .active_branch
        .as_ref()
        .map(|b| b.omitted_entry_ids.as_slice())
        .unwrap_or(&[]);
    let replaced_set = state
        .active_branch
        .as_ref()
        .map(|b| b.replaced_entry_ids.as_slice())
        .unwrap_or(&[]);

    let entry_items: Vec<ListItem<'_>> = if entries.is_empty() {
        vec![ListItem::new("(no entries in stream)")]
    } else {
        entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let marker = if idx == state.selected_entry {
                    ">"
                } else {
                    " "
                };
                let base = entry.base();
                let parent_hint = match (&base.parent_id, &base.logical_parent_id) {
                    (Some(p), Some(lp)) => format!("p={p} lp={lp}"),
                    (Some(p), None) => format!("p={p}"),
                    (None, Some(lp)) => format!("lp={lp}"),
                    (None, None) => "root".to_owned(),
                };
                let edit_tag = if omitted_set.contains(&base.id) {
                    " [omitted]"
                } else if replaced_set.contains(&base.id) {
                    " [edited]"
                } else {
                    ""
                };
                let line = format!(
                    "{marker} #{} [{}] {} ({}) {}{edit_tag}",
                    base.seq,
                    base.origin.harness.as_str(),
                    entry.kind(),
                    base.id,
                    parent_hint
                );
                let style = if idx == state.selected_entry {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(line).style(style)
            })
            .collect()
    };

    let dag_list = List::new(entry_items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!("Tree / DAG / Timeline ({} entries)", entries.len())),
    );
    frame.render_widget(dag_list, cols[1]);
}

fn render_inspector(state: &AppState, frame: &mut Frame, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
        .split(area);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(rows[0]);

    let (ir_text, raw_text) = match state.current_entry() {
        Some(entry) => {
            let mut stripped_entry = entry.clone();
            let base = stripped_entry.base_mut();
            let raw_val = base.origin.raw.clone();
            let raw_pb = base.origin.raw_protobuf_b64.clone();
            let is_tunnel = matches!(
                entry,
                SessionEntry::Custom(c) if c.custom_type == agent_session::TUNNEL_ENVELOPE_CUSTOM_TYPE
            );
            base.origin.raw = None;
            base.origin.raw_protobuf_b64 = None;

            let ir_pretty = serde_json::to_string_pretty(&stripped_entry)
                .unwrap_or_else(|_| "(unable to serialize entry)".to_owned());

            let mut raw_sections = vec![format!(
                "Origin Harness: {}\nTunnelEnvelope: {}\nNative ID: {}\nNative Seq: {}",
                entry.base().origin.harness,
                is_tunnel,
                entry.base().origin.native_id.as_deref().unwrap_or("-"),
                entry
                    .base()
                    .origin
                    .native_seq
                    .map_or_else(|| "-".to_owned(), |n| n.to_string()),
            )];
            if let Some(raw_json) = raw_val {
                let s = serde_json::to_string_pretty(&raw_json).unwrap_or_default();
                raw_sections.push(format!("EntryOrigin.raw:\n{s}"));
            }
            if let Some(pb) = raw_pb {
                raw_sections.push(format!("EntryOrigin.raw_protobuf_b64:\n{pb}"));
            }
            if let Some(extra) = &entry.base().origin.extra_fields {
                let s = serde_json::to_string_pretty(extra).unwrap_or_default();
                raw_sections.push(format!("EntryOrigin.extra_fields:\n{s}"));
            }
            (ir_pretty, raw_sections.join("\n\n"))
        }
        None => (
            "(no entry selected)".to_owned(),
            "(select an entry in Explorer to inspect raw provenance)".to_owned(),
        ),
    };

    frame.render_widget(
        Paragraph::new(ir_text).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Normalized Canonical IR"),
        ),
        panes[0],
    );
    frame.render_widget(
        Paragraph::new(raw_text).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Tunnel & Raw Provenance"),
        ),
        panes[1],
    );

    let deg_lines: Vec<Line<'_>> = match state
        .loaded_session
        .as_ref()
        .and_then(|s| s.fidelity_report.as_ref())
    {
        Some(fr) if !fr.degradations.is_empty() => fr
            .degradations
            .iter()
            .map(|d| {
                Line::from(format!(
                    "[{}] entry={} :: {}",
                    d.code.as_str(),
                    d.entry_id.as_deref().unwrap_or("-"),
                    d.message
                ))
            })
            .collect(),
        Some(fr) => vec![Line::from(format!(
            "Fidelity lossless={} (mode={:?}, 0 degradations)",
            fr.lossless, fr.mode
        ))],
        None => vec![Line::from("No FidelityReport recorded on document.")],
    };

    frame.render_widget(
        Paragraph::new(deg_lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title("FidelityReport Degradations"),
        ),
        rows[1],
    );
}

fn render_workflow_view(state: &AppState, frame: &mut Frame, area: Rect) {
    let summary = match &state.workflow_modal {
        Some(preview) => format!(
            "Active Workflow Preview (confirmed={}):\n{}\nTargets: {}",
            preview.confirmed,
            preview.backup_summary,
            preview.planned_files.len()
        ),
        None => "No workflow mutation staged. Trigger dry-run Convert, Sync, or Rollback preview to inspect target paths, backups, and predicted degradations before confirming.".to_owned(),
    };
    frame.render_widget(
        Paragraph::new(summary).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Guided Convert / Sync / Rollback Workflow"),
        ),
        area,
    );
}

fn render_workflow_modal(preview: &WorkflowPreview, frame: &mut Frame, area: Rect) {
    let width = area
        .width
        .saturating_mul(76)
        .saturating_div(100)
        .max(40)
        .min(area.width);
    let height = area
        .height
        .saturating_mul(70)
        .saturating_div(100)
        .max(12)
        .min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let popup = Rect::new(x, y, width, height);

    frame.render_widget(Clear, popup);

    let kind_label = match &preview.kind {
        WorkflowKind::Convert { target_harness, .. } => {
            format!("Confirm Convert -> {}", target_harness)
        }
        WorkflowKind::Sync { peers, .. } => {
            format!("Confirm Bidirectional Sync ({} peers)", peers.len())
        }
        WorkflowKind::Rollback { backup_id, .. } => {
            format!("Confirm Rollback ({backup_id})")
        }
    };

    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "Lossless: {}   Confirmed: {}",
                preview.lossless, preview.confirmed
            ),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(format!("Backup Plan: {}", preview.backup_summary)),
        Line::from("Planned Target Files:"),
    ];
    for p in &preview.planned_files {
        lines.push(Line::from(format!("  - {}", p.display())));
    }
    if preview.degradations.is_empty() {
        lines.push(Line::from("Predicted Degradations: none (lossless)"));
    } else {
        lines.push(Line::from(format!(
            "Predicted Degradations ({}):",
            preview.degradations.len()
        )));
        for d in &preview.degradations {
            lines.push(Line::from(format!(
                "  * [{}] {}",
                d.code.as_str(),
                d.message
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "[y] Confirm & Apply   |   [Esc] Cancel (Zero Writes)",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(kind_label)),
        popup,
    );
}

fn render_footer(state: &AppState, frame: &mut Frame, area: Rect) {
    let footer = Paragraph::new(format!(
        "{}\nKeys: [1-4/Tab] View  [j/k] Select  [/] Filter  [r] Refresh  [y/Esc] Modal  [q] Quit",
        state.status_line
    ))
    .style(Style::default().fg(Color::Gray));
    frame.render_widget(footer, area);
}
