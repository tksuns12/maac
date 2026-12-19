//! Live `.maac` source viewer and unsaved/external diff panel.

use std::fmt::Write as _;

use iced::widget::column;

use super::*;

const MAX_LINES_PER_BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CodeBlockKind {
    Plain,
    Comment,
    Highlighted,
    Changed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CodeBlock {
    pub(super) kind: CodeBlockKind,
    pub(super) text: String,
}

/// Pre-formatted, style-coalesced representation of the live `.maac` source
/// built inside `refresh_code_cache()` so 60 Hz `view()` frames borrow static
/// `&str` blocks with zero `format!()` allocations and ~60x fewer widgets.
#[derive(Clone, Debug, Default)]
pub(super) struct CachedCodeView {
    source_ptr: usize,
    source_len: usize,
    pub(super) leading_hidden_note: Option<String>,
    pub(super) trailing_hidden_note: Option<String>,
    pub(super) blocks: Vec<CodeBlock>,
}

/// Safely compute the `[start_idx, end_idx)` 0-based slice range for `LiveCode`,
/// clamping cleanly for empty files or highlight ranges pointing past EOF.
pub(super) fn code_view_window(
    total_lines: usize,
    highlight: Option<&SourceHighlight>,
    focused_only: bool,
) -> (usize, usize) {
    match (highlight, focused_only) {
        (Some(hl), true) => {
            let s = hl.start_line.saturating_sub(13).max(1);
            let e = hl.end_line.saturating_add(14).min(total_lines);
            let start_idx = s.saturating_sub(1).min(e);
            (start_idx, e)
        }
        _ => (0, total_lines),
    }
}

#[cfg(test)]
pub(super) use code_view_window as focused_line_window;

impl CachedCodeView {
    pub(super) fn build(
        src: &str,
        highlight: Option<&SourceHighlight>,
        changed_lines: &HashSet<usize>,
        focused_only: bool,
    ) -> Self {
        let all_lines: Vec<&str> = src.lines().collect();
        let total_lines = all_lines.len();
        let (start_idx, end_idx) = code_view_window(total_lines, highlight, focused_only);

        let leading_hidden_note = (start_idx > 0).then(|| {
            format!(
                "  … {} earlier lines hidden (click Focused to view Full File)",
                start_idx
            )
        });
        let trailing_hidden_note = (end_idx < total_lines)
            .then(|| format!("  … {} following lines hidden", total_lines - end_idx));

        let mut blocks: Vec<CodeBlock> = Vec::new();
        let mut cur_kind: Option<CodeBlockKind> = None;
        let mut cur_buf = String::new();
        let mut cur_lines = 0usize;

        for (idx, line) in all_lines[start_idx..end_idx].iter().enumerate() {
            let line_no = start_idx + idx + 1;
            let is_hl =
                highlight.is_some_and(|hl| line_no >= hl.start_line && line_no <= hl.end_line);
            let is_changed = changed_lines.contains(&line_no);
            let kind = if is_hl {
                CodeBlockKind::Highlighted
            } else if is_changed {
                CodeBlockKind::Changed
            } else if line.trim_start().starts_with("//") {
                CodeBlockKind::Comment
            } else {
                CodeBlockKind::Plain
            };
            let marker = if is_hl {
                '▶'
            } else if is_changed {
                '+'
            } else {
                ' '
            };

            if cur_kind != Some(kind) || cur_lines >= MAX_LINES_PER_BLOCK {
                if let Some(prev_kind) = cur_kind.take() {
                    blocks.push(CodeBlock {
                        kind: prev_kind,
                        text: std::mem::take(&mut cur_buf),
                    });
                }
                cur_kind = Some(kind);
                cur_lines = 0;
            } else {
                cur_buf.push('\n');
            }
            let _ = write!(&mut cur_buf, "{line_no:>4} {marker} {line}");
            cur_lines += 1;
        }
        if let Some(prev_kind) = cur_kind {
            blocks.push(CodeBlock {
                kind: prev_kind,
                text: cur_buf,
            });
        }

        Self {
            source_ptr: src.as_ptr() as usize,
            source_len: src.len(),
            leading_hidden_note,
            trailing_hidden_note,
            blocks,
        }
    }

    fn matches_source(&self, src: &str) -> bool {
        self.source_ptr == src.as_ptr() as usize && self.source_len == src.len()
    }
}

fn render_code_block<'a>(kind: CodeBlockKind, content: &'a str) -> Element<'a, Message> {
    match kind {
        CodeBlockKind::Highlighted => container(
            text(content)
                .size(11.5)
                .font(Font::MONOSPACE)
                .color(Color::WHITE),
        )
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.22, 0.50, 0.86, 0.28))),
            ..Default::default()
        })
        .into(),
        CodeBlockKind::Changed => container(
            text(content)
                .size(11.5)
                .font(Font::MONOSPACE)
                .color(Color::from_rgb(0.84, 0.96, 0.88)),
        )
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.14, 0.48, 0.26, 0.20))),
            ..Default::default()
        })
        .into(),
        CodeBlockKind::Comment => text(content)
            .size(11.5)
            .font(Font::MONOSPACE)
            .color(Color::from_rgb(0.48, 0.56, 0.66))
            .into(),
        CodeBlockKind::Plain => text(content)
            .size(11.5)
            .font(Font::MONOSPACE)
            .color(Color::from_rgb(0.84, 0.88, 0.94))
            .into(),
    }
}
impl StudioApp {
    pub(super) fn view_code_panel<'a>(&'a self, proj: &'a ProjectData) -> Element<'a, Message> {
        let dirty = self.is_dirty();
        let tab = self.code_tab;
        let diff_badge = if !self.cached_unsaved_diff.is_empty() {
            format!(
                "Unsaved Diff (+{}/-{})",
                self.cached_unsaved_diff.added, self.cached_unsaved_diff.removed
            )
        } else {
            "Unsaved Diff".into()
        };
        let ext_badge = match &self.external_change {
            Some(ext) => format!("AI / External (+{}/-{})", ext.diff.added, ext.diff.removed),
            None => "AI / External".into(),
        };
        let has_ext = self.external_change.is_some();

        let tab_code = button(text("Live Code").size(11))
            .padding([3, 9])
            .style(move |t, s| tab_button_style(tab == CodeTab::LiveCode, ACCENT_BLUE, t, s))
            .on_press(Message::SelectCodeTab(CodeTab::LiveCode));

        let tab_diff = button(text(diff_badge).size(11))
            .padding([3, 9])
            .style(move |t, s| {
                tab_button_style(tab == CodeTab::UnsavedDiff || dirty, ACCENT_AMBER, t, s)
            })
            .on_press(Message::SelectCodeTab(CodeTab::UnsavedDiff));

        let tab_ext = button(text(ext_badge).size(11))
            .padding([3, 9])
            .style(move |t, s| {
                tab_button_style(tab == CodeTab::ExternalDiff || has_ext, ACCENT_CYAN, t, s)
            })
            .on_press(Message::SelectCodeTab(CodeTab::ExternalDiff));

        let tabs_tray = container(
            row![tab_code, tab_diff, tab_ext]
                .spacing(2)
                .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let mut header = row![tabs_tray].spacing(6).align_y(Alignment::Center);

        if tab == CodeTab::LiveCode {
            if let Some(hl) = &self.cached_highlight {
                let loc = if hl.start_line == hl.end_line {
                    format!("Line {} · {}", hl.start_line, hl.label)
                } else {
                    format!("Lines {}–{} · {}", hl.start_line, hl.end_line, hl.label)
                };
                header = header
                    .push(Space::new().width(8))
                    .push(text(loc).size(11).color(Color::from_rgb(0.54, 0.80, 0.98)));
                let focused = self.code_focused_only;
                header = header.push(Space::new().width(6)).push(
                    button(text(if focused { "Focused" } else { "Full File" }).size(10.5))
                        .padding([2, 7])
                        .style(studio_button_style)
                        .on_press(Message::ToggleCodeFocused),
                );
            }
        }

        header = header.push(space::horizontal());

        if tab == CodeTab::ExternalDiff {
            if self.external_change.is_some() {
                header = header
                    .push(
                        button(text("Revert AI Edit").size(11))
                            .padding([3, 8])
                            .style(|t, s| {
                                accent_button_style(Color::from_rgb(0.72, 0.24, 0.28), t, s)
                            })
                            .on_press_maybe(
                                (!self.editing && !self.agent_running)
                                    .then_some(Message::RevertExternalEdit),
                            ),
                    )
                    .push(
                        button(text("Keep").size(11))
                            .padding([3, 8])
                            .style(studio_button_style)
                            .on_press(Message::DismissExternalChange),
                    );
            } else if self.pending_external_reload {
                header = header.push(
                    button(text("Reload from Disk").size(11))
                        .padding([3, 8])
                        .style(|t, s| accent_button_style(ACCENT_AMBER, t, s))
                        .on_press_maybe(
                            (!self.compiling && !self.agent_running)
                                .then_some(Message::RecompileNow),
                        ),
                );
            }
        } else if dirty {
            header = header
                .push(
                    button(text("Discard").size(11))
                        .padding([3, 8])
                        .style(studio_button_style)
                        .on_press_maybe(
                            (!self.editing && !self.agent_running)
                                .then_some(Message::DiscardUnsavedEdits),
                        ),
                )
                .push(
                    button(text("Save* (⌘S)").size(11))
                        .padding([3, 8])
                        .style(|t, s| accent_button_style(Color::from_rgb(0.84, 0.54, 0.16), t, s))
                        .on_press_maybe((!self.agent_running).then_some(Message::SaveToDisk)),
                );
        }

        header = header.push(
            button(text("×").size(11))
                .padding([2, 7])
                .style(studio_button_style)
                .on_press(Message::ToggleCodePanel),
        );

        let header_bar = container(header.padding([5, 10]))
            .width(Length::Fill)
            .style(chrome_bar_style);

        let body: Element<'a, Message> = match tab {
            CodeTab::LiveCode => {
                let src = proj
                    .bundle
                    .sources
                    .get(&proj.bundle.entry)
                    .map(String::as_str)
                    .unwrap_or("");
                let mut lines_col = Column::new().spacing(1).padding([6, 10]);

                if self.cached_code_view.matches_source(src) {
                    if let Some(note) = &self.cached_code_view.leading_hidden_note {
                        lines_col = lines_col.push(
                            text(note.as_str())
                                .size(10.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.46, 0.52, 0.62)),
                        );
                    }
                    for block in &self.cached_code_view.blocks {
                        lines_col = lines_col.push(render_code_block(block.kind, block.text.as_str()));
                    }
                    if let Some(note) = &self.cached_code_view.trailing_hidden_note {
                        lines_col = lines_col.push(
                            text(note.as_str())
                                .size(10.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.46, 0.52, 0.62)),
                        );
                    }
                } else {
                    let fallback = CachedCodeView::build(
                        src,
                        self.cached_highlight.as_ref(),
                        &self.cached_changed_lines,
                        self.code_focused_only,
                    );
                    if let Some(note) = fallback.leading_hidden_note {
                        lines_col = lines_col.push(
                            text(note)
                                .size(10.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.46, 0.52, 0.62)),
                        );
                    }
                    for block in fallback.blocks {
                        let content = block.text;
                        let elem: Element<'a, Message> = match block.kind {
                            CodeBlockKind::Highlighted => container(
                                text(content)
                                    .size(11.5)
                                    .font(Font::MONOSPACE)
                                    .color(Color::WHITE),
                            )
                            .width(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(
                                    0.22, 0.50, 0.86, 0.28,
                                ))),
                                ..Default::default()
                            })
                            .into(),
                            CodeBlockKind::Changed => container(
                                text(content)
                                    .size(11.5)
                                    .font(Font::MONOSPACE)
                                    .color(Color::from_rgb(0.84, 0.96, 0.88)),
                            )
                            .width(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(
                                    0.14, 0.48, 0.26, 0.20,
                                ))),
                                ..Default::default()
                            })
                            .into(),
                            CodeBlockKind::Comment => text(content)
                                .size(11.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.48, 0.56, 0.66))
                                .into(),
                            CodeBlockKind::Plain => text(content)
                                .size(11.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.84, 0.88, 0.94))
                                .into(),
                        };
                        lines_col = lines_col.push(elem);
                    }
                    if let Some(note) = fallback.trailing_hidden_note {
                        lines_col = lines_col.push(
                            text(note)
                                .size(10.5)
                                .font(Font::MONOSPACE)
                                .color(Color::from_rgb(0.46, 0.52, 0.62)),
                        );
                    }
                }

                scrollable(lines_col)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
            CodeTab::UnsavedDiff => self.view_diff_summary(
                &self.cached_unsaved_diff,
                "Working buffer matches disk — edit notes or mixer sliders to preview exact .maac changes here.",
            ),
            CodeTab::ExternalDiff => match &self.external_change {
                Some(ext) => self.view_diff_summary(
                    &ext.diff,
                    "External reload matched previous content.",
                ),
                None if self.pending_external_reload => container(
                    text("External disk change detected while you have unsaved Studio edits. Save (⌘S) to overwrite disk or click Reload from Disk to discard unsaved edits and load the disk version.")
                        .size(11.5)
                        .color(ACCENT_AMBER),
                )
                .padding(14)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
                None => container(
                    text("No external / AI file edits detected yet. With Watch enabled, edits saved by an AI agent or external editor appear here.")
                        .size(11.5)
                        .color(Color::from_rgb(0.54, 0.60, 0.70)),
                )
                .padding(14)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            },
        };

        container(column![header_bar, body].height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(BG_DEEP)),
                border: Border {
                    color: BORDER_HAIRLINE,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn view_diff_summary<'a>(
        &'a self,
        diff: &'a DiffSummary,
        empty_msg: &'static str,
    ) -> Element<'a, Message> {
        if diff.is_empty() {
            return container(
                text(empty_msg)
                    .size(11.5)
                    .color(Color::from_rgb(0.54, 0.60, 0.70)),
            )
            .padding(14)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        let mut col = Column::new().spacing(2).padding([6, 10]);
        for hunk in &diff.hunks {
            col = col.push(
                text(&hunk.header)
                    .size(11)
                    .font(Font::MONOSPACE)
                    .color(Color::from_rgb(0.52, 0.76, 0.96)),
            );
            for line in &hunk.lines {
                let old_s = line
                    .old_line
                    .map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
                let new_s = line
                    .new_line
                    .map_or_else(|| "    ".into(), |n| format!("{n:>4}"));
                let (prefix, fg, bg) = match line.kind {
                    DiffLineKind::Context => {
                        (" ", Color::from_rgb(0.72, 0.78, 0.86), Color::TRANSPARENT)
                    }
                    DiffLineKind::Added => (
                        "+",
                        Color::from_rgb(0.62, 0.96, 0.72),
                        Color::from_rgba(0.14, 0.48, 0.24, 0.26),
                    ),
                    DiffLineKind::Removed => (
                        "-",
                        Color::from_rgb(0.98, 0.62, 0.64),
                        Color::from_rgba(0.58, 0.16, 0.18, 0.28),
                    ),
                };
                let r = row![
                    text(format!("{old_s} {new_s} {prefix} "))
                        .size(11.5)
                        .font(Font::MONOSPACE)
                        .color(fg),
                    text(&line.text).size(11.5).font(Font::MONOSPACE).color(fg),
                ];
                col = col.push(
                    container(r)
                        .width(Length::Fill)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(bg)),
                            ..Default::default()
                        }),
                );
            }
            col = col.push(Space::new().height(6));
        }

        scrollable(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_view_window_clamps_safely_for_empty_and_shrunk_files() {
        let hl_past_eof = SourceHighlight {
            start_line: 200,
            end_line: 210,
            label: "note".into(),
        };
        // Empty file never panics or produces out-of-bounds indices.
        assert_eq!(code_view_window(0, Some(&hl_past_eof), true), (0, 0));
        assert_eq!(code_view_window(0, None, false), (0, 0));

        // Shrunk 5-line file with highlight pointing at lines 200..210 clamps cleanly to [0, 5).
        let (s, e) = code_view_window(5, Some(&hl_past_eof), true);
        assert!(s <= e && e <= 5, "got invalid window ({s}, {e})");

        // Focused window on large file shows surrounding context only.
        let hl_mid = SourceHighlight {
            start_line: 100,
            end_line: 104,
            label: "pattern".into(),
        };
        assert_eq!(code_view_window(500, Some(&hl_mid), true), (86, 118));
        assert_eq!(code_view_window(500, Some(&hl_mid), false), (0, 500));
    }

    #[test]
    fn cached_code_view_coalesces_large_files_into_compact_blocks() {
        let mut src = String::new();
        for i in 1..=300 {
            src.push_str(&format!("note n{i} = C4;\n"));
        }
        let hl = SourceHighlight {
            start_line: 150,
            end_line: 152,
            label: "n150".into(),
        };
        let changed = HashSet::from([155usize]);

        let full = CachedCodeView::build(&src, Some(&hl), &changed, false);
        assert!(full.leading_hidden_note.is_none());
        assert!(full.trailing_hidden_note.is_none());
        // 300 lines coalesced into ~8 blocks instead of 300 separate rows!
        assert!(
            full.blocks.len() < 15,
            "expected compact coalesced blocks, got {}",
            full.blocks.len()
        );
        assert!(full
            .blocks
            .iter()
            .any(|b| b.kind == CodeBlockKind::Highlighted && b.text.contains("150 ▶")));
        assert!(full
            .blocks
            .iter()
            .any(|b| b.kind == CodeBlockKind::Changed && b.text.contains("155 +")));

        // Focused mode hides lines before and after the context window.
        let focused = CachedCodeView::build(&src, Some(&hl), &changed, true);
        assert!(focused.leading_hidden_note.is_some());
        assert!(focused.trailing_hidden_note.is_some());
    }
}
