use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap,
    },
};

use crate::i18n::{tr, trf};
use crate::report::{format_bytes, format_duration, format_signed_bytes};
use crate::runner::CompactLogKind;

use super::session::{MIN_HEIGHT, MIN_WIDTH, admin_badge, render_too_small};
use super::state::{ActiveView, AppState, DriveRunStatus, DriveUiState};
use super::theme::Theme;

/// Narrow breakpoint below which multi-drive boxes collapse to a single tabbed pane.
const NARROW_WIDTH: u16 = 80;

pub fn render(frame: &mut Frame<'_>, state: &mut AppState, t: Theme) {
    state.drive_rects.clear();
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        render_too_small(
            frame,
            area,
            t,
            Some(tr("resize the window or press q to quit")),
        );
        return;
    }

    // Layout:
    //   1. Main (Fill):     1 log box per running compact (or the final report)
    //   2. Bottom (Fixed):  Run status (global totals + 1 compact line per drive)
    //   3. Footer (1 line): Contextual shortcuts
    let status_height = status_panel_height(state, area.height);
    let [main_area, status_area, footer_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(status_height),
        Constraint::Length(1),
    ])
    .areas(area);

    match state.active_view {
        ActiveView::LiveBoxes => render_drive_log_boxes(frame, main_area, state, t),
        ActiveView::SummaryReport => render_summary_view(frame, main_area, state, t),
    }

    render_run_status_panel(frame, status_area, state, t);
    render_footer(frame, footer_area, state, t);

    if state.show_help {
        render_help_popup(frame, area, t);
    }
}

fn status_panel_height(state: &AppState, total_height: u16) -> u16 {
    let ideal = 3u16.saturating_add(state.drives.len().min(6) as u16);
    let max_allowed = (total_height / 2).max(5);
    ideal.min(max_allowed)
}

fn render_drive_log_boxes(frame: &mut Frame<'_>, area: Rect, state: &mut AppState, t: Theme) {
    if state.drives.is_empty() {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(t.border))
            .title(Span::styled(
                " compact-runner ",
                Style::new().fg(t.title).add_modifier(Modifier::BOLD),
            ));
        frame.render_widget(
            Paragraph::new(tr("No drive configured.")).block(block),
            area,
        );
        return;
    }

    // Drives that already ended leave the grid; only the ones still running take up space.
    let visible = state.visible_drive_indices();
    let focused = if visible.contains(&state.focused_drive) {
        state.focused_drive
    } else {
        visible[0]
    };
    let spinner = state.spinner_char();

    // Single-pane fallback for narrow terminals (<80 cols) or explicit zoom (`z`)
    if state.zoomed || area.width < NARROW_WIDTH || visible.len() == 1 {
        let [tabs_area, box_area] = if visible.len() > 1 {
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area)
        } else {
            [Rect::default(), area]
        };

        if visible.len() > 1 {
            render_pane_tab_strip(frame, tabs_area, state, &visible, focused, t);
        }

        state.drive_rects.push((focused, box_area));
        render_single_drive_log_box(
            frame,
            box_area,
            focused,
            &state.drives[focused],
            true,
            spinner,
            t,
        );
        return;
    }

    // Wide / Standard multi-box grid: 2 columns x ceil(N/2) rows (4 drives => 2x2)
    let grid_rows = visible.len().div_ceil(2);
    let row_constraints = vec![Constraint::Fill(1); grid_rows];
    let rows = Layout::vertical(row_constraints).split(area);

    for (row_rect, pair) in rows.iter().zip(visible.chunks(2)) {
        let rects: Vec<Rect> = if pair.len() == 2 {
            Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
                .split(*row_rect)
                .to_vec()
        } else {
            vec![*row_rect]
        };
        for (&idx, &rect) in pair.iter().zip(rects.iter()) {
            state.drive_rects.push((idx, rect));
            render_single_drive_log_box(
                frame,
                rect,
                idx,
                &state.drives[idx],
                idx == focused,
                spinner,
                t,
            );
        }
    }
}

fn render_pane_tab_strip(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    visible: &[usize],
    focused: usize,
    t: Theme,
) {
    let mut spans = Vec::with_capacity(visible.len() * 2 + 1);
    for &idx in visible {
        let d = &state.drives[idx];
        let label = format!(" [{}] {} {} ", idx + 1, d.label, status_short_tag(d.status));
        let style = if idx == focused {
            Style::new()
                .fg(t.accent)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::new().fg(t.label)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
    }
    if state.zoomed {
        spans.push(Span::styled(
            " [ZOOM] ",
            Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// ` · Modding`, or ` · Modding · LZX` when a `[[folders]]` rule gives the folder another
/// algorithm than the drive's (the drive's algorithm is already in the title).
fn folder_title_part(drive: &DriveUiState) -> String {
    match (&drive.current_folder, &drive.current_folder_algorithm) {
        (Some(name), Some(alg)) if *alg != drive.algorithm => format!(" · {name} · {alg}"),
        (Some(name), _) => format!(" · {name}"),
        (None, _) => String::new(),
    }
}

fn render_single_drive_log_box(
    frame: &mut Frame<'_>,
    area: Rect,
    idx: usize,
    drive: &DriveUiState,
    focused: bool,
    spinner: &str,
    t: Theme,
) {
    let status_tag = match drive.status {
        DriveRunStatus::Pending => "WAIT".to_owned(),
        DriveRunStatus::Running => format!("{spinner} RUN"),
        DriveRunStatus::Completed => "DONE".to_owned(),
        DriveRunStatus::Unavailable => "OFF".to_owned(),
        DriveRunStatus::Cancelled => "STOP".to_owned(),
    };

    let folder_part = folder_title_part(drive);

    let title_left = format!(
        " [{}] {} {} [{}]{} ({}/{}) ",
        idx + 1,
        drive.label,
        drive.algorithm,
        status_tag,
        folder_part,
        drive.folders_done,
        drive.folders_total,
    );

    let title_right = if !drive.follow {
        if drive.unseen_lines > 0 {
            trf!(" PAUSED ▾ {0} new ", drive.unseen_lines)
        } else {
            tr(" PAUSED ").to_owned()
        }
    } else if let Some(sub_label) = drive.subdir_progress_label() {
        format!(" {sub_label} ")
    } else if drive.status == DriveRunStatus::Running {
        tr(" FOLLOW ").to_owned()
    } else {
        String::new()
    };

    // Neutral rounded borders; thick border + accent on focus (survives NO_COLOR).
    let (border_type, border_color) = if focused {
        (BorderType::Thick, t.border_focus)
    } else {
        (BorderType::Rounded, t.border)
    };

    let title_color = if focused { t.accent } else { t.title };
    let mut block = Block::bordered()
        .border_type(border_type)
        .border_style(Style::new().fg(border_color))
        .title(Span::styled(
            title_left,
            Style::new().fg(title_color).add_modifier(Modifier::BOLD),
        ));

    if !title_right.is_empty() {
        let right_style = if drive.follow {
            Style::new().fg(t.label)
        } else {
            Style::new().fg(t.warn).add_modifier(Modifier::BOLD)
        };
        block = block.title_top(Line::from(Span::styled(title_right, right_style)).right_aligned());
    }

    let inner = block.inner(area);
    let visible_rows = inner.height as usize;
    let total_lines = drive.logs.len();

    let end = total_lines.saturating_sub(drive.scroll_from_bottom);
    let start = end.saturating_sub(visible_rows);

    let items: Vec<ListItem<'_>> = drive
        .logs
        .iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .map(|entry| {
            let style = match entry.kind {
                CompactLogKind::DirHeader => Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
                CompactLogKind::FileOk => Style::new().fg(t.text),
                CompactLogKind::FileErr => Style::new().fg(t.fail),
                CompactLogKind::Summary => Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
                CompactLogKind::Info => Style::new().fg(t.label),
            };
            ListItem::new(Line::from(Span::styled(entry.text.as_str(), style)))
        })
        .collect();

    frame.render_widget(List::new(items).block(block), area);
}

fn render_run_status_panel(frame: &mut Frame<'_>, area: Rect, state: &AppState, t: Theme) {
    let run_badge = if state.all_done {
        if state.cancelling {
            Span::styled(
                tr(" CANCELLED "),
                Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                tr(" DONE "),
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            )
        }
    } else if state.cancelling {
        Span::styled(
            tr(" CANCELLING... "),
            Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            trf!(
                " {0} RUNNING ({1} active) ",
                state.spinner_char(),
                state.active_drive_count()
            ),
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        )
    };

    let admin_span = admin_badge(state.elevated, t);

    let mut title_spans = vec![
        Span::styled(
            tr(" Run status "),
            Style::new().fg(t.title).add_modifier(Modifier::BOLD),
        ),
        Span::styled("│", Style::new().fg(t.border)),
        run_badge,
        Span::styled("│ ", Style::new().fg(t.border)),
        admin_span,
        Span::raw(" "),
    ];
    if let Some(notice) = &state.status_notice {
        title_spans.push(Span::styled(
            format!("│ {notice} "),
            Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
        ));
    }

    let right_meta = trf!(
        " theme: {0} │ mouse: {1} ",
        t.name,
        if state.mouse_enabled { "on" } else { "off" }
    );

    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.border))
        .title(Line::from(title_spans))
        .title_top(Line::from(Span::styled(right_meta, Style::new().fg(t.label))).right_aligned());

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mut lines: Vec<Line<'_>> = Vec::with_capacity(state.drives.len() + 1);

    // Line 1: Global run summary
    lines.push(Line::from(vec![
        Span::styled(tr("Total: "), Style::new().fg(t.label)),
        Span::styled(
            trf!(
                "{0}/{1} folders",
                state.total_folders_done(),
                state.total_folders_planned()
            ),
            Style::new().fg(t.title).add_modifier(Modifier::BOLD),
        ),
        Span::styled(tr("  │  Saved: "), Style::new().fg(t.label)),
        Span::styled(
            format_bytes(state.total_saved_bytes()),
            Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
        ),
        Span::styled(tr("  │  Files: "), Style::new().fg(t.label)),
        Span::styled(state.total_files().to_string(), Style::new().fg(t.text)),
        Span::styled(tr("  │  Errors: "), Style::new().fg(t.label)),
        Span::styled(
            state.total_errors().to_string(),
            if state.total_errors() > 0 {
                Style::new().fg(t.warn).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(t.label)
            },
        ),
        Span::styled(tr("  │  Time: "), Style::new().fg(t.label)),
        Span::styled(
            format_duration(state.elapsed_secs()),
            Style::new().fg(t.text),
        ),
    ]));

    // Following lines: dense 1-line progress bar per drive
    let bar_width: usize = if inner.width >= 95 { 14 } else { 8 };
    for (idx, d) in state.drives.iter().enumerate() {
        let is_focused = idx == state.focused_drive && state.active_view == ActiveView::LiveBoxes;
        let ratio = d.progress_ratio();
        let (filled_bar, empty_bar) = render_split_bar(ratio, bar_width);
        let pct = (ratio * 100.0).round() as u16;

        let tag = status_short_tag(d.status);
        let tag_style = match d.status {
            DriveRunStatus::Running => Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
            DriveRunStatus::Completed => Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            DriveRunStatus::Cancelled => Style::new().fg(t.warn).add_modifier(Modifier::BOLD),
            DriveRunStatus::Pending | DriveRunStatus::Unavailable => Style::new().fg(t.label),
        };

        let detail = match (&d.current_folder, d.status) {
            (Some(name), _) => match d.subdir_progress_label() {
                Some(sub) => trf!("Folder: {0} ({1})", name, sub),
                None => trf!("Folder: {0}", name),
            },
            (None, DriveRunStatus::Completed) => tr("Done").to_owned(),
            (None, DriveRunStatus::Unavailable) => tr("Unavailable").to_owned(),
            (None, DriveRunStatus::Cancelled) => tr("Cancelled").to_owned(),
            (None, _) => tr("Waiting").to_owned(),
        };

        let prefix = if is_focused { "▸" } else { " " };
        let label_style = if is_focused {
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(t.title).add_modifier(Modifier::BOLD)
        };

        let mut spans = vec![
            Span::styled(
                format!("{prefix}[{}] {:<2} {:<8} ", idx + 1, d.label, d.algorithm),
                label_style,
            ),
            Span::styled(format!("{tag:<4} "), tag_style),
            Span::styled(filled_bar, tag_style),
            Span::styled(empty_bar, Style::new().fg(t.dim)),
            Span::styled(
                format!(
                    " {:>3}% ({:>2}/{:<2}) ",
                    pct, d.folders_done, d.folders_total
                ),
                Style::new().fg(t.text),
            ),
            Span::styled(
                format!("{:>10} ", format_bytes(d.total_saved_bytes())),
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            ),
        ];

        if inner.width >= 76 {
            spans.push(Span::styled(detail, Style::new().fg(t.label)));
        }

        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_summary_view(frame: &mut Frame<'_>, area: Rect, state: &AppState, t: Theme) {
    let drive_rows_height = (state.drives.len() as u16 + 4).min(area.height / 2 + 2);
    let [drives_area, top_area] = Layout::vertical([
        Constraint::Length(drive_rows_height.max(6)),
        Constraint::Fill(1),
    ])
    .areas(area);

    let header = Row::new(vec![
        tr("Drive"),
        tr("Algorithm"),
        tr("Folders"),
        tr("Files"),
        tr("Saved (cmd)"),
        tr("Free delta"),
        tr("Errors"),
        tr("Time"),
    ])
    .style(Style::new().fg(t.accent).add_modifier(Modifier::BOLD));

    let rows: Vec<Row<'_>> = state
        .drives
        .iter()
        .map(|d| {
            if d.status == DriveRunStatus::Unavailable {
                return Row::new(vec![
                    Cell::from(d.label.as_str()),
                    Cell::from(d.algorithm.as_str()),
                    Cell::from("-"),
                    Cell::from("-"),
                    Cell::from(tr("Unavailable")).style(Style::new().fg(t.label)),
                    Cell::from("-"),
                    Cell::from("-"),
                    Cell::from("-"),
                ]);
            }
            let (delta_str, duration_str) = match &d.final_report {
                Some(rep) => (
                    rep.volume_free_delta_bytes
                        .map_or_else(|| "-".to_owned(), format_signed_bytes),
                    format_duration(rep.duration_secs),
                ),
                None => (
                    tr("running").to_owned(),
                    format_duration(state.elapsed_secs()),
                ),
            };

            Row::new(vec![
                Cell::from(d.label.as_str())
                    .style(Style::new().fg(t.title).add_modifier(Modifier::BOLD)),
                Cell::from(d.algorithm.as_str()).style(Style::new().fg(t.text)),
                Cell::from(format!("{}/{}", d.folders_done, d.folders_total))
                    .style(Style::new().fg(t.text)),
                Cell::from(d.total_files().to_string()).style(Style::new().fg(t.text)),
                Cell::from(format_bytes(d.total_saved_bytes()))
                    .style(Style::new().fg(t.ok).add_modifier(Modifier::BOLD)),
                Cell::from(delta_str).style(Style::new().fg(t.text)),
                Cell::from(d.total_errors().to_string()).style(if d.total_errors() > 0 {
                    Style::new().fg(t.warn)
                } else {
                    Style::new().fg(t.label)
                }),
                Cell::from(duration_str).style(Style::new().fg(t.label)),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(8),
        Constraint::Length(10),
        Constraint::Length(10),
        Constraint::Length(10),
        Constraint::Length(14),
        Constraint::Length(14),
        Constraint::Length(7),
        Constraint::Fill(1),
    ];

    let table = Table::new(rows, widths).header(header).block(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(t.border))
            .title(Span::styled(
                tr(" Final report per drive "),
                Style::new().fg(t.ok).add_modifier(Modifier::BOLD),
            )),
    );
    frame.render_widget(table, drives_area);

    if let Some(final_rep) = &state.final_report {
        let top = final_rep.top_folders_by_savings(50);
        if top.is_empty() {
            let empty_block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(t.border))
                .title(Span::styled(
                    tr(" Top folders by savings "),
                    Style::new().fg(t.title).add_modifier(Modifier::BOLD),
                ));
            frame.render_widget(
                Paragraph::new(tr("No extra bytes were saved in this run (files were already compressed or gained nothing)."))
                    .style(Style::new().fg(t.label))
                    .wrap(Wrap { trim: true })
                    .block(empty_block),
                top_area,
            );
        } else {
            let f_header = Row::new(vec![
                "#",
                tr("Folder"),
                tr("Saved"),
                tr("Ratio"),
                tr("Files"),
                tr("Time"),
            ])
            .style(Style::new().fg(t.accent).add_modifier(Modifier::BOLD));

            let skip = state.report_scroll.min(top.len().saturating_sub(1));
            let f_rows: Vec<Row<'_>> = top
                .iter()
                .enumerate()
                .skip(skip)
                .map(|(i, f)| {
                    Row::new(vec![
                        Cell::from(format!("{}", i + 1)).style(Style::new().fg(t.label)),
                        Cell::from(f.path.display().to_string()).style(Style::new().fg(t.text)),
                        Cell::from(format_bytes(f.saved_bytes))
                            .style(Style::new().fg(t.ok).add_modifier(Modifier::BOLD)),
                        Cell::from(format!("{:.2}x", f.compression_ratio))
                            .style(Style::new().fg(t.text)),
                        Cell::from(f.files_compressed.to_string()).style(Style::new().fg(t.text)),
                        Cell::from(format_duration(f.duration_secs))
                            .style(Style::new().fg(t.label)),
                    ])
                })
                .collect();

            let f_widths = [
                Constraint::Length(4),
                Constraint::Fill(1),
                Constraint::Length(13),
                Constraint::Length(7),
                Constraint::Length(9),
                Constraint::Length(9),
            ];

            let f_table = Table::new(f_rows, f_widths).header(f_header).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(Style::new().fg(t.border))
                    .title(Span::styled(
                        trf!(" Top folders by space saved ({0}) ", top.len()),
                        Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
                    )),
            );
            frame.render_widget(f_table, top_area);
        }
    } else {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(t.border))
            .title(Span::styled(
                tr(" Top folders by space saved "),
                Style::new().fg(t.title).add_modifier(Modifier::BOLD),
            ));
        frame.render_widget(
            Paragraph::new(tr(
                "Waiting for the drives to finish to build the final ranking...",
            ))
            .style(Style::new().fg(t.label))
            .block(block),
            top_area,
        );
    }
}

fn render_help_popup(frame: &mut Frame<'_>, area: Rect, t: Theme) {
    let popup_area = area.centered(Constraint::Percentage(70), Constraint::Length(16));
    frame.render_widget(Clear, popup_area);

    let key = |k: &str| {
        Span::styled(
            format!("  {k:<22}"),
            Style::new().fg(t.title).add_modifier(Modifier::BOLD),
        )
    };
    let desc = |d: &str| Span::styled(d.to_owned(), Style::new().fg(t.text));

    let lines = vec![
        Line::from(vec![
            key("1..9 / Tab / ← →"),
            desc(tr("Switch the focused drive box")),
        ]),
        Line::from(vec![
            key(tr("↑/↓  or  k/j")),
            desc(tr("Scroll the focused box's log (pauses follow)")),
        ]),
        Line::from(vec![
            key("PgUp / PgDn / g / G"),
            desc(tr("Scroll a page / top or end of the log")),
        ]),
        Line::from(vec![
            key("f"),
            desc(tr("Resume automatic follow at the end of the log")),
        ]),
        Line::from(vec![
            key("z"),
            desc(tr("Zoom (maximize/restore the focused box)")),
        ]),
        Line::from(vec![
            key("r"),
            desc(tr("Switch between log boxes and report")),
        ]),
        Line::from(vec![
            key("t"),
            desc(tr(
                "Change color palette (default/nord/gruvbox/dracula/mono)",
            )),
        ]),
        Line::from(vec![
            key("m"),
            desc(tr("Turn mouse capture on/off (text selection)")),
        ]),
        Line::from(vec![key("s"), desc(tr("Save .txt report (when finished)"))]),
        Line::from(vec![
            key("?  /  Esc"),
            desc(tr("Help / close overlay or leave zoom")),
        ]),
        Line::from(vec![
            key("q  /  Ctrl+C"),
            desc(tr("Cancel safely (twice forces exit)")),
        ]),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(t.border_focus))
        .title(Span::styled(
            tr(" Shortcuts — compact-runner (Esc or ? to close) "),
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        ));

    frame.render_widget(Paragraph::new(lines).block(block), popup_area);
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &AppState, t: Theme) {
    let text = if state.show_help {
        tr(" [Esc/?] Close help ")
    } else if state.all_done {
        tr(
            " [r] Logs/Report  [s] Save .txt  [1-9/Tab] Box  [t] Theme  [m] Mouse  [?] Help  [q/Enter] Quit ",
        )
    } else if state.cancelling {
        tr(" Ending compact.exe processes... (press q or Ctrl+C again to exit immediately) ")
    } else {
        tr(
            " [1-9/Tab] Focus  [↑/↓] Scroll  [f] Follow  [z] Zoom  [r] Report  [t] Theme  [m] Mouse  [?] Help  [q] Cancel ",
        )
    };

    frame.render_widget(Paragraph::new(text).style(Style::new().fg(t.label)), area);
}

const fn status_short_tag(status: DriveRunStatus) -> &'static str {
    match status {
        DriveRunStatus::Pending => "WAIT",
        DriveRunStatus::Running => "RUN",
        DriveRunStatus::Completed => "DONE",
        DriveRunStatus::Unavailable => "OFF",
        DriveRunStatus::Cancelled => "STOP",
    }
}

fn render_split_bar(ratio: f64, width: usize) -> (String, String) {
    let filled = ((ratio.clamp(0.0, 1.0)) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    ("█".repeat(filled), "░".repeat(empty))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use ratatui::{Terminal, backend::TestBackend};

    use crate::config::Algorithm;
    use crate::discovery::{CompactMode, DrivePlan, FolderTask, RunMode};
    use crate::runner::{CompactLogKind, CompactLogLine, RunnerEvent};

    use super::*;

    use crate::tui::theme::DEFAULT as TEST_THEME;

    #[test]
    fn box_title_names_the_folder_algorithm_only_when_it_differs_from_the_drive() {
        let mut app = four_drive_state();
        let drive = &mut app.drives[0];
        assert_eq!(drive.algorithm, "XPRESS4K");
        drive.current_folder = Some("Modding".to_owned());
        drive.current_folder_algorithm = Some("LZX".to_owned());
        assert_eq!(folder_title_part(drive), " · Modding · LZX");
        drive.current_folder_algorithm = Some("XPRESS4K".to_owned());
        assert_eq!(folder_title_part(drive), " · Modding");
        drive.current_folder = None;
        assert_eq!(folder_title_part(drive), "");
    }

    fn four_drive_state() -> AppState {
        let plans = ["C", "D", "E", "F"]
            .into_iter()
            .enumerate()
            .map(|(i, letter)| {
                let alg = if i == 0 {
                    Algorithm::Xpress4k
                } else {
                    Algorithm::Lzx
                };
                DrivePlan {
                    label: format!("{letter}:"),
                    root_path: PathBuf::from(format!("{letter}:\\")),
                    mode: RunMode::Compress(alg),
                    available: true,
                    initial_space: None,
                    tasks: vec![FolderTask {
                        drive_label: format!("{letter}:"),
                        path: PathBuf::from(format!("{letter}:\\FolderA")),
                        name: "FolderA".to_owned(),
                        mode: CompactMode::StandardExe(alg),
                        force: false,
                        recursive: true,
                    }],
                    skipped_excluded: vec![],
                    skipped_reparse: vec![],
                    skipped_inaccessible: vec![],
                    warnings: vec![],
                }
            })
            .collect::<Vec<_>>();

        let mut app = AppState::new(&plans, true);
        app.apply_event(RunnerEvent::DriveStarted { drive_idx: 0 });
        app.apply_event(RunnerEvent::FolderStarted {
            drive_idx: 0,
            folder_name: "FolderA".to_owned(),
            path: r"C:\FolderA".to_owned(),
            command: r#"(cd "C:\FolderA") compact /C /S /A /I /EXE:XPRESS4K"#.to_owned(),
            algorithm: "XPRESS4K".to_owned(),
        });
        app.apply_event(RunnerEvent::FolderDirCount {
            drive_idx: 0,
            dirs_total: 10,
            counting_done: true,
        });
        app.apply_event(RunnerEvent::FolderProgress {
            drive_idx: 0,
            current_subdir: r"C:\FolderA\".to_owned(),
            last_file: "sample.bin".to_owned(),
            live_dirs_visited: 3,
            live_files: 1,
            live_saved_bytes: 524_288,
            live_errors: 0,
            log_lines: VecDeque::from([CompactLogLine {
                text: "sample.bin 1048576 : 524288 = 2,0 to 1 [OK]".to_owned(),
                kind: CompactLogKind::FileOk,
            }]),
        });
        app
    }

    fn buffer_to_string(backend: &TestBackend) -> String {
        let buf = backend.buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_wide_140x40_with_all_four_drive_boxes_and_status_below() {
        let mut app = four_drive_state();
        let backend = TestBackend::new(140, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();

        assert_eq!(app.drive_rects.len(), 4);
        let text = buffer_to_string(terminal.backend());
        assert!(text.contains("[1] C: XPRESS4K"));
        assert!(text.contains("[2] D: LZX"));
        assert!(text.contains("[3] E: LZX"));
        assert!(text.contains("[4] F: LZX"));
        assert!(text.contains("sample.bin 1048576 : 524288"));
        assert!(text.contains("3/10 · 7 left"));
        assert!(text.contains("Run status"));
    }

    #[test]
    fn follow_and_paused_titles_are_translated() {
        let draw = |lang| {
            crate::i18n::with_language(lang, || {
                let mut app = four_drive_state();
                app.drives[1].follow = false;
                app.drives[1].unseen_lines = 5;
                app.drives[2].follow = false;
                let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
                terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();
                buffer_to_string(terminal.backend())
            })
        };
        let en = draw(crate::i18n::Lang::En);
        assert!(
            en.contains("PAUSED ▾ 5 new") && en.contains(" PAUSED "),
            "{en}"
        );
        let pt = draw(crate::i18n::Lang::PtBr);
        assert!(
            pt.contains("PAUSADO ▾ 5 novas") && pt.contains(" PAUSADO "),
            "{pt}"
        );
        assert!(!pt.contains("PAUSED"), "{pt}");
    }

    #[test]
    fn finished_drive_box_leaves_grid_and_remaining_boxes_take_its_space() {
        let mut app = four_drive_state();
        for idx in 1..4 {
            app.apply_event(RunnerEvent::DriveStarted { drive_idx: idx });
        }
        app.drives[0].status = DriveRunStatus::Completed;
        let backend = TestBackend::new(140, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();

        let shown: Vec<usize> = app.drive_rects.iter().map(|(idx, _)| *idx).collect();
        assert_eq!(shown, vec![1, 2, 3]);
        // The last box (alone on the 2nd row) takes the full width.
        assert_eq!(app.drive_rects[2].1.width, 140);
        let text = buffer_to_string(terminal.backend());
        // The C: box (title "[1] C: XPRESS4K [DONE] ...") left the grid...
        assert!(!text.contains("XPRESS4K [DONE]"));
        assert!(text.contains("[2] D: LZX"));
        // ...but the run status panel still lists the finished drive.
        assert!(text.contains("[1] C: XPRESS4K DONE"));
    }

    #[test]
    fn renders_standard_80x24_cleanly() {
        let mut app = four_drive_state();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();

        let text = buffer_to_string(terminal.backend());
        assert!(text.contains("C: XPRESS4K"));
        assert!(text.contains("Run status"));
    }

    #[test]
    fn renders_narrow_60x20_single_pane_with_tabs() {
        let mut app = four_drive_state();
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();

        assert_eq!(app.drive_rects.len(), 1);
        let text = buffer_to_string(terminal.backend());
        assert!(text.contains("[1] C:"));
        assert!(text.contains("[2] D:"));
        assert!(text.contains("Run status"));
    }

    #[test]
    fn renders_too_small_40x10_without_panic() {
        let mut app = four_drive_state();
        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();

        let text = buffer_to_string(terminal.backend());
        assert!(text.contains("terminal too small"));
    }

    #[test]
    fn renders_help_popup_and_summary_view() {
        let mut app = four_drive_state();
        app.show_help = true;
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();
        let help_text = buffer_to_string(terminal.backend());
        assert!(help_text.contains("Shortcuts"));

        app.show_help = false;
        app.toggle_report_view();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();
        let report_text = buffer_to_string(terminal.backend());
        assert!(report_text.contains("Final report per drive"));
    }

    /// Documentation screenshot of the run screen (`scripts/screenshots.ps1`).
    #[test]
    #[ignore = "writes docs/images HTML (scripts/screenshots.ps1)"]
    fn documentation_screenshot_run_screen() {
        use crate::i18n::{Lang, with_language};
        with_language(Lang::En, || run_shot("run"));
        with_language(Lang::PtBr, || run_shot("run.pt-BR"));
    }

    /// Draws the screenshot fixture in the current language (state built after the switch).
    fn run_shot(name: &str) {
        let folders = [
            (
                r"C:\Program Files\Steam",
                "Steam",
                412,
                96,
                ["Steam", "Blender", "Krita"],
            ),
            (
                r"D:\Games\Open World",
                "Open World",
                1_870,
                640,
                ["Open World", "Racing", "Sim"],
            ),
            (
                r"E:\Projects\datasets",
                "datasets",
                2_310,
                1_480,
                ["datasets", "models", "src"],
            ),
            (
                r"F:\Archive\Photos 2019",
                "Photos 2019",
                905,
                211,
                ["Photos 2019", "Video", "Docs"],
            ),
        ];
        let plans: Vec<DrivePlan> = folders
            .iter()
            .enumerate()
            .map(|(i, (path, _, _, _, names))| {
                let alg = if i == 0 {
                    Algorithm::Xpress4k
                } else {
                    Algorithm::Lzx
                };
                let label = path[..2].to_owned();
                let parent = PathBuf::from(*path).parent().unwrap().to_path_buf();
                DrivePlan {
                    label: label.clone(),
                    root_path: PathBuf::from(format!("{label}\\")),
                    mode: RunMode::Compress(alg),
                    available: true,
                    initial_space: None,
                    tasks: names
                        .iter()
                        .map(|n| FolderTask {
                            drive_label: label.clone(),
                            path: parent.join(n),
                            name: (*n).to_owned(),
                            mode: CompactMode::StandardExe(alg),
                            force: false,
                            recursive: true,
                        })
                        .collect(),
                    skipped_excluded: vec![],
                    skipped_reparse: vec![],
                    skipped_inaccessible: vec![],
                    warnings: vec![],
                }
            })
            .collect();
        let mut app = AppState::new(&plans, true);
        for (i, (path, name, total, visited, _)) in folders.into_iter().enumerate() {
            let alg = if i == 0 { "XPRESS4K" } else { "LZX" };
            app.apply_event(RunnerEvent::DriveStarted { drive_idx: i });
            app.apply_event(RunnerEvent::FolderStarted {
                drive_idx: i,
                folder_name: name.to_owned(),
                path: path.to_owned(),
                command: format!(r#"(cd "{path}") compact /C /S /A /I /EXE:{alg}"#),
                algorithm: alg.to_owned(),
            });
            app.apply_event(RunnerEvent::FolderDirCount {
                drive_idx: i,
                dirs_total: total,
                counting_done: true,
            });
            let sub = format!(r"{path}\data\");
            let mut log = VecDeque::from([CompactLogLine {
                text: format!(" Compressing files in {sub}"),
                kind: CompactLogKind::DirHeader,
            }]);
            for n in 0..6_u64 {
                let size = 3_145_728 + n * 524_288;
                log.push_back(CompactLogLine {
                    text: format!("asset_{n:02}.pak {size} : {} = 2,{n} to 1 [OK]", size / 2),
                    kind: CompactLogKind::FileOk,
                });
            }
            app.apply_event(RunnerEvent::FolderProgress {
                drive_idx: i,
                current_subdir: sub,
                last_file: "asset_05.pak".to_owned(),
                live_dirs_visited: visited,
                live_files: visited * 37,
                live_saved_bytes: visited * 9_437_184,
                live_errors: 0,
                log_lines: log,
            });
        }
        let mut terminal = Terminal::new(TestBackend::new(150, 42)).unwrap();
        terminal.draw(|f| render(f, &mut app, TEST_THEME)).unwrap();
        crate::tui::shots::write_shot(name, terminal.backend().buffer());
    }
}
