//! Live `.maac` source viewer and unsaved/external diff panel.

use iced::widget::column;

use super::*;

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

        let tab_code = button(text("Live Code").size(11.5))
            .padding([3, 9])
            .style(move |t, s| {
                if tab == CodeTab::LiveCode {
                    accent_button_style(Color::from_rgb(0.24, 0.44, 0.74), t, s)
                } else {
                    studio_button_style(t, s)
                }
            })
            .on_press(Message::SelectCodeTab(CodeTab::LiveCode));

        let tab_diff = button(text(diff_badge).size(11.5))
            .padding([3, 9])
            .style(move |t, s| {
                if tab == CodeTab::UnsavedDiff {
                    accent_button_style(Color::from_rgb(0.76, 0.50, 0.14), t, s)
                } else if dirty {
                    accent_button_style(Color::from_rgb(0.45, 0.34, 0.14), t, s)
                } else {
                    studio_button_style(t, s)
                }
            })
            .on_press(Message::SelectCodeTab(CodeTab::UnsavedDiff));

        let tab_ext = button(text(ext_badge).size(11.5))
            .padding([3, 9])
            .style(move |t, s| {
                if tab == CodeTab::ExternalDiff {
                    accent_button_style(Color::from_rgb(0.14, 0.56, 0.58), t, s)
                } else if has_ext {
                    accent_button_style(Color::from_rgb(0.14, 0.38, 0.42), t, s)
                } else {
                    studio_button_style(t, s)
                }
            })
            .on_press(Message::SelectCodeTab(CodeTab::ExternalDiff));

        let mut header = row![tab_code, tab_diff, tab_ext]
            .spacing(6)
            .align_y(Alignment::Center);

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
                            .on_press_maybe((!self.editing).then_some(Message::RevertExternalEdit)),
                    )
                    .push(
                        button(text("Keep").size(11))
                            .padding([3, 8])
                            .style(studio_button_style)
                            .on_press(Message::DismissExternalChange),
                    );
            }
        } else if dirty {
            header = header
                .push(
                    button(text("Discard").size(11))
                        .padding([3, 8])
                        .style(studio_button_style)
                        .on_press_maybe((!self.editing).then_some(Message::DiscardUnsavedEdits)),
                )
                .push(
                    button(text("Save* (⌘S)").size(11))
                        .padding([3, 8])
                        .style(|t, s| accent_button_style(Color::from_rgb(0.84, 0.54, 0.16), t, s))
                        .on_press(Message::SaveToDisk),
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
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.105, 0.118, 0.150))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.10),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            });

        let body: Element<'a, Message> = match tab {
            CodeTab::LiveCode => {
                let src = proj
                    .bundle
                    .sources
                    .get(&proj.bundle.entry)
                    .map(String::as_str)
                    .unwrap_or("");
                let all_lines: Vec<&str> = src.lines().collect();
                let (start_idx, end_idx) = match (&self.cached_highlight, self.code_focused_only) {
                    (Some(hl), true) => {
                        let s = hl.start_line.saturating_sub(13).max(1);
                        let e = (hl.end_line + 14).min(all_lines.len().max(1));
                        (s - 1, e)
                    }
                    _ => (0, all_lines.len()),
                };

                let mut lines_col = Column::new().spacing(1).padding([6, 10]);
                if start_idx > 0 {
                    lines_col = lines_col.push(
                        text(format!(
                            "  … {} earlier lines hidden (click Focused to view Full File)",
                            start_idx
                        ))
                        .size(10.5)
                        .font(Font::MONOSPACE)
                        .color(Color::from_rgb(0.46, 0.52, 0.62)),
                    );
                }

                for (idx, line) in all_lines[start_idx..end_idx].iter().enumerate() {
                    let line_no = start_idx + idx + 1;
                    let is_hl = self
                        .cached_highlight
                        .as_ref()
                        .is_some_and(|hl| line_no >= hl.start_line && line_no <= hl.end_line);
                    let is_changed = self.cached_changed_lines.contains(&line_no);
                    let marker = if is_hl {
                        "▶"
                    } else if is_changed {
                        "+"
                    } else {
                        " "
                    };
                    let marker_color = if is_hl {
                        Color::from_rgb(0.45, 0.84, 1.0)
                    } else if is_changed {
                        Color::from_rgb(0.42, 0.88, 0.58)
                    } else {
                        Color::from_rgb(0.40, 0.46, 0.56)
                    };
                    let text_color = if line.trim_start().starts_with("//") {
                        Color::from_rgb(0.48, 0.56, 0.66)
                    } else if is_hl {
                        Color::WHITE
                    } else {
                        Color::from_rgb(0.84, 0.88, 0.94)
                    };

                    let line_row = row![
                        text(format!("{line_no:>4} {marker} "))
                            .size(11.5)
                            .font(Font::MONOSPACE)
                            .color(marker_color),
                        text(*line)
                            .size(11.5)
                            .font(Font::MONOSPACE)
                            .color(text_color),
                    ];

                    let styled: Element<'a, Message> = if is_hl {
                        container(line_row)
                            .width(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(
                                    0.22, 0.50, 0.86, 0.28,
                                ))),
                                ..Default::default()
                            })
                            .into()
                    } else if is_changed {
                        container(line_row)
                            .width(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(Background::Color(Color::from_rgba(
                                    0.14, 0.48, 0.26, 0.20,
                                ))),
                                ..Default::default()
                            })
                            .into()
                    } else {
                        line_row.into()
                    };
                    lines_col = lines_col.push(styled);
                }

                if end_idx < all_lines.len() {
                    lines_col = lines_col.push(
                        text(format!(
                            "  … {} following lines hidden",
                            all_lines.len() - end_idx
                        ))
                        .size(10.5)
                        .font(Font::MONOSPACE)
                        .color(Color::from_rgb(0.46, 0.52, 0.62)),
                    );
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
                background: Some(Background::Color(Color::from_rgb(0.068, 0.076, 0.095))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.12),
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
