use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar,
        ScrollbarOrientation, ScrollbarState, StatefulWidget, Widget, Wrap,
    },
};

use crate::fs::{EntryKind, FileSystem, format_size, join_rel_path};
use crate::picker::{FilePicker, ListRow, SelectionMode};

const ACCENT_SINGLE: Color = Color::Cyan;
const ACCENT_MULTI: Color = Color::Magenta;
const COLOR_DIR: Color = Color::LightBlue;
const COLOR_SELECTED_BG: Color = Color::Rgb(24, 54, 68);
const COLOR_MULTI_BG: Color = Color::Rgb(58, 28, 66);
const COLOR_CHECK: Color = Color::LightGreen;
const COLOR_WARN: Color = Color::Yellow;
const COLOR_ERR: Color = Color::LightRed;
const COLOR_DIM: Color = Color::DarkGray;
const COLOR_BADGE_FG: Color = Color::Black;

/// Stateful-free Ratatui `Widget` wrapper that renders a [`FilePicker`].
pub struct FilePickerWidget<'a, F: FileSystem> {
    picker: &'a FilePicker<F>,
    title: &'a str,
}

impl<'a, F: FileSystem> FilePickerWidget<'a, F> {
    pub fn new(picker: &'a FilePicker<F>) -> Self {
        Self {
            picker,
            title: " TRUEOSFS · FilePicker ",
        }
    }

    pub fn title(mut self, title: &'a str) -> Self {
        self.title = title;
        self
    }

    fn mode_accent(&self) -> Color {
        if self.picker.mode().is_multi() {
            ACCENT_MULTI
        } else {
            ACCENT_SINGLE
        }
    }

    fn render_top_bar(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let accent = self.mode_accent();
        let disk_label = self
            .picker
            .active_disk()
            .map(|d| d.display_title())
            .unwrap_or_else(|| "NO DISC".into());
        let dropdown_arrow = if self.picker.is_disk_dropdown_open() {
            "▴"
        } else {
            "▾"
        };

        let mut spans: Vec<Span<'_>> = vec![
            Span::styled(
                format!(" {dropdown_arrow} {disk_label} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(if self.picker.is_disk_dropdown_open() {
                        COLOR_WARN
                    } else {
                        accent
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ];

        // Breadcrumb trail: root ▸ apps ▸ common
        let path = self.picker.current_path();
        if path.is_empty() {
            spans.push(Span::styled(
                "root",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled("root", Style::default().fg(COLOR_DIM)));
            let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            for (i, seg) in segs.iter().enumerate() {
                spans.push(Span::styled(" ▸ ", Style::default().fg(COLOR_DIM)));
                let is_last = i + 1 == segs.len();
                let style = if is_last {
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Gray)
                };
                spans.push(Span::styled(*seg, style));
            }
        }

        // Right-aligned mode pill when space allows.
        let mode_text = format!(" {} {} ", if self.picker.mode().is_multi() { "☑" } else { "◉" }, self.picker.mode().label());
        let mode_width = mode_text.chars().count() as u16 + 1;
        if area.width > mode_width + 20 {
            let [left, right] =
                Layout::horizontal([Constraint::Min(10), Constraint::Length(mode_width)])
                    .areas(area);
            Paragraph::new(Line::from(spans))
                .block(
                    Block::default()
                        .borders(Borders::BOTTOM)
                        .border_style(Style::default().fg(COLOR_DIM)),
                )
                .render(left, buf);
            Paragraph::new(Line::from(vec![Span::styled(
                mode_text,
                Style::default()
                    .fg(COLOR_BADGE_FG)
                    .bg(accent)
                    .add_modifier(Modifier::BOLD),
            )]))
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(COLOR_DIM)),
            )
            .render(right, buf);
        } else {
            Paragraph::new(Line::from(spans)).render(area, buf);
        }
    }

    fn render_list(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let accent = self.mode_accent();
        let mode = self.picker.mode();
        let is_multi = mode.is_multi();

        let header_title = if self.picker.is_filtering() {
            format!(" Filter: {}_ ", self.picker.filter())
        } else if !self.picker.filter().is_empty() {
            format!(" Filtered: \"{}\" ", self.picker.filter())
        } else {
            format!(" {} · {} items ", self.title.trim(), self.picker.visible_rows().len())
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(if self.picker.is_filtering() {
                COLOR_WARN
            } else {
                accent
            }))
            .title(Span::styled(
                header_title,
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ));

        let inner = block.inner(area);
        block.render(area, buf);
        if inner.is_empty() {
            return;
        }

        if let Some(err) = self.picker.error()
            && self.picker.visible_rows().is_empty()
        {
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "Unable to list directory",
                    Style::default().fg(COLOR_ERR).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(err, Style::default().fg(Color::Gray))),
                Line::from(""),
                Line::from(Span::styled(
                    "Press d to switch disc or r to retry.",
                    Style::default().fg(COLOR_WARN),
                )),
            ])
            .wrap(Wrap { trim: false })
            .render(inner, buf);
            return;
        }

        if self.picker.visible_rows().is_empty() {
            Paragraph::new(Span::styled(
                "(empty folder — press Backspace/h or select .. to go up)",
                Style::default().fg(COLOR_DIM),
            ))
            .wrap(Wrap { trim: false })
            .render(inner, buf);
            return;
        }

        let max_name_width = inner.width.saturating_sub(18) as usize;
        let items: Vec<ListItem<'_>> = self
            .picker
            .visible_rows()
            .iter()
            .map(|row| match row {
                ListRow::ParentDir { target } => {
                    let hint = if target.is_empty() {
                        "root".to_owned()
                    } else {
                        format!("/{target}")
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled("   ↑  ", Style::default().fg(COLOR_WARN).add_modifier(Modifier::BOLD)),
                        Span::styled("..", Style::default().fg(COLOR_WARN).add_modifier(Modifier::BOLD)),
                        Span::styled(
                            format!("  (back to {hint})"),
                            Style::default().fg(COLOR_DIM),
                        ),
                    ]))
                }
                ListRow::Entry(entry) => {
                    let rel = join_rel_path(self.picker.current_path(), &entry.name);
                    let full = self.picker.full_path(&rel);
                    let selected = self.picker.is_selected(&full);
                    let allowed = mode.allows(entry.kind);

                    // Visually distinct toggle indicator for MULTI vs SINGLE.
                    let marker_span = if is_multi {
                        if selected {
                            Span::styled(
                                "☑ ",
                                Style::default()
                                    .fg(COLOR_CHECK)
                                    .add_modifier(Modifier::BOLD),
                            )
                        } else if allowed {
                            Span::styled("☐ ", Style::default().fg(ACCENT_MULTI))
                        } else {
                            Span::styled("· ", Style::default().fg(COLOR_DIM))
                        }
                    } else if selected {
                        Span::styled(
                            "◉ ",
                            Style::default()
                                .fg(COLOR_CHECK)
                                .add_modifier(Modifier::BOLD),
                        )
                    } else if allowed {
                        Span::styled("○ ", Style::default().fg(ACCENT_SINGLE))
                    } else {
                        Span::styled("· ", Style::default().fg(COLOR_DIM))
                    };

                    let (icon, name_style, meta_text) = match entry.kind {
                        EntryKind::Dir => (
                            "▸ ",
                            Style::default()
                                .fg(if allowed { COLOR_DIR } else { Color::Gray })
                                .add_modifier(Modifier::BOLD),
                            "DIR".to_owned(),
                        ),
                        EntryKind::File => (
                            "◆ ",
                            Style::default().fg(if allowed { Color::White } else { COLOR_DIM }),
                            entry
                                .size
                                .map(format_size)
                                .unwrap_or_else(|| "FILE".into()),
                        ),
                    };

                    let mut name = entry.name.clone();
                    if entry.is_dir() {
                        name.push('/');
                    }
                    let display_name = truncate_ascii_safe(&name, max_name_width.max(8));

                    let mut line_spans = vec![
                        Span::raw(" "),
                        marker_span,
                        Span::styled(icon, name_style),
                        Span::styled(display_name, name_style),
                    ];
                    if inner.width >= 32 {
                        line_spans.push(Span::styled(
                            format!("  {meta_text}"),
                            Style::default().fg(if selected {
                                COLOR_CHECK
                            } else {
                                COLOR_DIM
                            }),
                        ));
                    }
                    if selected {
                        let bg = if is_multi {
                            COLOR_MULTI_BG
                        } else {
                            COLOR_SELECTED_BG
                        };
                        ListItem::new(Line::from(line_spans)).style(Style::default().bg(bg))
                    } else {
                        ListItem::new(Line::from(line_spans))
                    }
                }
            })
            .collect();

        let mut state = ListState::default().with_selected(Some(self.picker.cursor()));
        let highlight_bg = if is_multi {
            Color::Rgb(84, 38, 96)
        } else {
            Color::Rgb(28, 72, 92)
        };
        StatefulWidget::render(
            List::new(items)
                .highlight_symbol("❯")
                .highlight_style(
                    Style::default()
                        .bg(highlight_bg)
                        .add_modifier(Modifier::BOLD),
                ),
            inner,
            buf,
            &mut state,
        );

        // Scrollbar when entries exceed viewport height.
        let total = self.picker.visible_rows().len();
        if total > inner.height as usize && inner.width > 4 {
            let mut sb_state = ScrollbarState::new(total).position(self.picker.cursor());
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"))
                .thumb_style(Style::default().fg(accent))
                .track_style(Style::default().fg(COLOR_DIM))
                .render(inner, buf, &mut sb_state);
        }
    }

    fn render_inspector(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let accent = self.mode_accent();
        let summary = self.picker.selection_summary();

        let [badge_area, api_area, item_area, modes_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(if area.height >= 16 { 5 } else { 0 }),
            Constraint::Length(if area.height >= 20 { 5 } else { 0 }),
        ])
        .areas(area);

        // 1. Live selection hint badge
        let (badge_bg, badge_fg) = if summary.is_empty() {
            (Color::DarkGray, Color::White)
        } else if self.picker.mode().is_multi() {
            (ACCENT_MULTI, Color::Black)
        } else {
            (COLOR_CHECK, Color::Black)
        };
        let badge_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(badge_bg))
            .title(Span::styled(" Selection Hint ", Style::default().fg(COLOR_DIM)));
        Paragraph::new(Line::from(vec![Span::styled(
            format!(" {} ", summary.badge()),
            Style::default()
                .fg(badge_fg)
                .bg(badge_bg)
                .add_modifier(Modifier::BOLD),
        )]))
        .block(badge_block)
        .render(badge_area, buf);

        // 2. Live API snapshot: has_selection() / selected_paths()
        let mut api_lines = vec![Line::from(vec![
            Span::styled("has_selection(): ", Style::default().fg(COLOR_DIM)),
            Span::styled(
                if self.picker.has_selection() {
                    "true"
                } else {
                    "false"
                },
                Style::default()
                    .fg(if self.picker.has_selection() {
                        COLOR_CHECK
                    } else {
                        COLOR_WARN
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ])];
        let paths = self.picker.selected_paths();
        if paths.is_empty() {
            api_lines.push(Line::from(Span::styled(
                "selected_paths(): []",
                Style::default().fg(COLOR_DIM),
            )));
            api_lines.push(Line::from(Span::styled(
                "Tip: press Space to mark an item",
                Style::default().fg(Color::Gray),
            )));
        } else {
            api_lines.push(Line::from(Span::styled(
                "selected_paths():",
                Style::default().fg(COLOR_DIM),
            )));
            for p in paths.iter().take(6) {
                api_lines.push(Line::from(Span::styled(
                    format!(" • {p}"),
                    Style::default().fg(Color::White),
                )));
            }
            if paths.len() > 6 {
                api_lines.push(Line::from(Span::styled(
                    format!("   … +{} more", paths.len() - 6),
                    Style::default().fg(COLOR_DIM),
                )));
            }
        }
        Paragraph::new(api_lines)
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(COLOR_DIM))
                    .title(Span::styled(" Live API ", Style::default().fg(accent))),
            )
            .render(api_area, buf);

        // 3. Highlighted entry inspector
        if !item_area.is_empty() {
            let lines = match self.picker.highlighted_row() {
                Some(ListRow::ParentDir { target }) => vec![
                    Line::from(Span::styled(
                        "↑ Parent directory",
                        Style::default().fg(COLOR_WARN).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        format!("Target: {}", if target.is_empty() { "root" } else { target.as_str() }),
                        Style::default().fg(Color::Gray),
                    )),
                    Line::from(Span::styled(
                        "Enter / Backspace / h to go up",
                        Style::default().fg(COLOR_DIM),
                    )),
                ],
                Some(ListRow::Entry(entry)) => {
                    let allowed = self.picker.mode().allows(entry.kind);
                    let kind_label = if entry.is_dir() { "Folder" } else { "File" };
                    let type_extra = entry
                        .content_type
                        .as_deref()
                        .unwrap_or(if entry.is_dir() { "directory" } else { "unknown" });
                    let size_extra = entry
                        .size
                        .map(format_size)
                        .unwrap_or_else(|| "—".into());
                    vec![
                        Line::from(vec![
                            Span::styled(
                                format!("{} ", entry.name),
                                Style::default()
                                    .fg(if entry.is_dir() { COLOR_DIR } else { Color::White })
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("[{kind_label}]"),
                                Style::default().fg(COLOR_DIM),
                            ),
                        ]),
                        Line::from(Span::styled(
                            format!("Size: {size_extra} · Type: {type_extra}"),
                            Style::default().fg(Color::Gray),
                        )),
                        Line::from(Span::styled(
                            if allowed {
                                "Allowed in current mode (Space toggles)"
                            } else {
                                "Not selectable in this mode (m cycles)"
                            },
                            Style::default().fg(if allowed { COLOR_CHECK } else { COLOR_WARN }),
                        )),
                    ]
                }
                None => vec![Line::from(Span::styled("No item focused", Style::default().fg(COLOR_DIM)))],
            };
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(COLOR_DIM))
                        .title(Span::styled(" Focused ", Style::default().fg(Color::Gray))),
                )
                .render(item_area, buf);
        }

        // 4. Compact mode matrix (single vs multi)
        if !modes_area.is_empty() {
            let active = self.picker.mode();
            let row1: Vec<Span<'_>> = [
                SelectionMode::SingleFile,
                SelectionMode::SingleFolder,
                SelectionMode::SingleAny,
            ]
            .into_iter()
            .flat_map(|m| mode_chip(m, m == active))
            .collect();
            let row2: Vec<Span<'_>> = [
                SelectionMode::MultiFile,
                SelectionMode::MultiFolder,
                SelectionMode::MultiAny,
            ]
            .into_iter()
            .flat_map(|m| mode_chip(m, m == active))
            .collect();
            Paragraph::new(vec![
                Line::from(row1),
                Line::from(row2),
                Line::from(Span::styled(
                    format!("m cycles mode · d discs ({} found)", self.picker.disks().len()),
                    Style::default().fg(COLOR_DIM),
                )),
            ])
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(COLOR_DIM))
                    .title(Span::styled(" Modes (m) ", Style::default().fg(Color::Gray))),
            )
            .render(modes_area, buf);
        }
    }

    fn render_disk_dropdown(&self, root_area: Rect, buf: &mut Buffer) {
        if !self.picker.is_disk_dropdown_open() || root_area.height < 5 || root_area.width < 20 {
            return;
        }
        let disks = self.picker.disks();
        let height = (disks.len() as u16 + 2).clamp(3, root_area.height.saturating_sub(2));
        let width = root_area.width.clamp(20, 50).min(root_area.width);
        let popup = Rect::new(root_area.x, root_area.y.saturating_add(1), width, height);

        Clear.render(popup, buf);
        let items: Vec<ListItem<'_>> = disks
            .iter()
            .enumerate()
            .map(|(idx, disk)| {
                let is_active = idx == self.picker.active_disk_index();
                let prefix = if is_active { "◉ " } else { "○ " };
                let style = if is_active {
                    Style::default()
                        .fg(COLOR_CHECK)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(prefix, style),
                    Span::styled(disk.display_detail(), style),
                ]))
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(self.picker.disk_cursor()));
        StatefulWidget::render(
            List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(COLOR_WARN))
                        .title(Span::styled(
                            " TrueOSFS Discs ",
                            Style::default().fg(COLOR_WARN).add_modifier(Modifier::BOLD),
                        )),
                )
                .highlight_symbol("▸ ")
                .highlight_style(
                    Style::default()
                        .bg(Color::Rgb(66, 56, 22))
                        .add_modifier(Modifier::BOLD),
                ),
            popup,
            buf,
            &mut state,
        );
    }

    fn render_status_strip(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let accent = self.mode_accent();
        let hints = if self.picker.is_disk_dropdown_open() {
            "↑/↓ disc  Enter select  Esc/d close"
        } else if self.picker.is_filtering() {
            "Type filter  Backspace erase  Enter apply  Esc clear"
        } else {
            "↑/↓/j/k move  Enter open  Space mark  ←/h/Bksp up  d discs  m mode  / filter  c clear  r refresh"
        };
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {} ", self.picker.status_message()),
                Style::default().fg(accent),
            ),
            Span::styled("  │  ", Style::default().fg(COLOR_DIM)),
            Span::styled(hints, Style::default().fg(Color::Gray)),
        ]))
        .render(area, buf);
    }
}

impl<F: FileSystem> Widget for FilePickerWidget<'_, F> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width < 12 || area.height < 4 {
            if !area.is_empty() {
                Paragraph::new("FilePicker")
                    .style(Style::default().fg(self.mode_accent()))
                    .render(area, buf);
            }
            return;
        }

        let [top, main, bottom] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);

        self.render_top_bar(top, buf);

        if main.width >= 62 {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
                    .areas(main);
            self.render_list(left, buf);
            self.render_inspector(right, buf);
        } else {
            self.render_list(main, buf);
        }

        self.render_status_strip(bottom, buf);
        self.render_disk_dropdown(area, buf);
    }
}

fn mode_chip(mode: SelectionMode, active: bool) -> Vec<Span<'static>> {
    let text = match mode {
        SelectionMode::SingleFile => "S:File",
        SelectionMode::SingleFolder => "S:Dir",
        SelectionMode::SingleAny => "S:Any",
        SelectionMode::MultiFile => "M:File",
        SelectionMode::MultiFolder => "M:Dir",
        SelectionMode::MultiAny => "M:Any",
    };
    let bg = if active {
        if mode.is_multi() {
            ACCENT_MULTI
        } else {
            ACCENT_SINGLE
        }
    } else {
        Color::Reset
    };
    let fg = if active { Color::Black } else { COLOR_DIM };
    vec![
        Span::styled(
            format!(" {text} "),
            Style::default()
                .fg(fg)
                .bg(bg)
                .add_modifier(if active { Modifier::BOLD } else { Modifier::empty() }),
        ),
        Span::raw(" "),
    ]
}

fn truncate_ascii_safe(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_owned();
    }
    if max_chars <= 1 {
        return "…".into();
    }
    let mut out: String = input.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{DEFAULT_PATH, MockFs};
    use crate::picker::{PickerAction, PickerKey};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn defaults_to_apps_common_and_tracks_single_vs_multi() {
        let mut picker = FilePicker::new(MockFs::sample_trueos(), SelectionMode::SingleFile);
        assert_eq!(picker.current_path(), DEFAULT_PATH);
        assert!(!picker.has_selection());
        assert_eq!(picker.selected_path(), None);

        // Move to first file and select it.
        let file_pos = picker
            .visible_rows()
            .iter()
            .position(|r| matches!(r, ListRow::Entry(e) if e.is_file()))
            .unwrap();
        for _ in 0..file_pos {
            picker.handle_key(PickerKey::Down);
        }
        picker.handle_key(PickerKey::ToggleMark);
        assert!(picker.has_selection());
        assert_eq!(picker.selected_paths().len(), 1);
        assert_eq!(picker.selection_summary().badge(), "FILE SELECTED");

        // Switch to multi-any, select a second item.
        picker.set_mode(SelectionMode::MultiAny);
        picker.handle_key(PickerKey::Down);
        picker.handle_key(PickerKey::ToggleMark);
        assert_eq!(picker.selected_paths().len(), 2);
        assert_eq!(picker.selection_summary().badge(), "2 FILES SELECTED");
    }

    #[test]
    fn navigates_up_and_switches_disks() {
        let mut picker = FilePicker::new(MockFs::sample_trueos(), SelectionMode::MultiAny);
        assert_eq!(picker.current_path(), "apps/common");
        picker.navigate_up();
        assert_eq!(picker.current_path(), "apps");
        picker.navigate_up();
        assert_eq!(picker.current_path(), "");

        // Open disc dropdown and switch to disc1 (SCRATCH).
        picker.handle_key(PickerKey::ToggleDisks);
        assert!(picker.is_disk_dropdown_open());
        picker.handle_key(PickerKey::Down);
        let action = picker.handle_key(PickerKey::Enter);
        assert_eq!(action, PickerAction::Changed);
        assert!(!picker.is_disk_dropdown_open());
        assert_eq!(picker.active_disk().unwrap().id, "trueosfs:disc1");
        assert_eq!(picker.current_path(), "apps/common");
    }

    #[test]
    fn renders_cleanly_at_tiny_and_normal_sizes() {
        let mut picker = FilePicker::new(MockFs::sample_trueos(), SelectionMode::MultiAny);
        for (w, h) in [(1, 1), (10, 3), (20, 5), (40, 12), (80, 24), (120, 40)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| frame.render_widget(FilePickerWidget::new(&picker), frame.area()))
                .unwrap();
        }
        picker.toggle_disk_dropdown();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(FilePickerWidget::new(&picker), frame.area()))
            .unwrap();
    }
}
