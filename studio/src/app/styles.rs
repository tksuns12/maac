//! Unified Obsidian Studio design tokens, button/card styles, and stereo LED peak meter.

use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry};
use iced::widget::{button, container};
use iced::{Background, Border, Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

// ── Surface Elevation Layers ──────────────────────────────────────────────────

/// Recessed matte-black display / timeline trough (`#0b0c10`).
pub(super) const BG_DEEP: Color = Color::from_rgb(0.043, 0.047, 0.063);
/// Main workspace / piano roll dark canvas (`#101218`).
pub(super) const BG_CANVAS: Color = Color::from_rgb(0.063, 0.071, 0.094);
/// Right sidebar / code panel surface (`#13151c`).
pub(super) const BG_PANEL: Color = Color::from_rgb(0.075, 0.082, 0.110);
/// Top transport bar, sub-bar, and footer chrome (`#171a22`).
pub(super) const BG_CHROME: Color = Color::from_rgb(0.090, 0.102, 0.133);
/// Elevated card / tray surface (`#1b1f29`).
pub(super) const BG_CARD: Color = Color::from_rgb(0.106, 0.122, 0.161);
/// Subtle recessed control fill (`#212633`).
pub(super) const BG_CONTROL: Color = Color::from_rgb(0.129, 0.149, 0.200);
/// Hover elevation fill (`#293040`).
pub(super) const BG_HOVER: Color = Color::from_rgb(0.161, 0.188, 0.251);

// ── Text & Hairline Tokens ────────────────────────────────────────────────────

pub(super) const TEXT_PRIMARY: Color = Color::from_rgb(0.93, 0.94, 0.97);
pub(super) const TEXT_SECONDARY: Color = Color::from_rgb(0.68, 0.72, 0.80);
pub(super) const TEXT_MUTED: Color = Color::from_rgb(0.48, 0.52, 0.61);
pub(super) const BORDER_HAIRLINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.065);
pub(super) const BORDER_CONTROL: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.105);

// ── Restrained Studio Accent Tokens ───────────────────────────────────────────

pub(super) const ACCENT_BLUE: Color = Color::from_rgb(0.24, 0.52, 0.96);
pub(super) const ACCENT_GREEN: Color = Color::from_rgb(0.14, 0.72, 0.50);
pub(super) const ACCENT_AMBER: Color = Color::from_rgb(0.88, 0.62, 0.18);
pub(super) const ACCENT_RED: Color = Color::from_rgb(0.86, 0.26, 0.30);
pub(super) const ACCENT_CYAN: Color = Color::from_rgb(0.18, 0.72, 0.82);
pub(super) const ACCENT_VIOLET: Color = Color::from_rgb(0.54, 0.44, 0.90);

// ── Container & Card Styles ───────────────────────────────────────────────────

pub(super) fn chrome_bar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CHROME)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub(super) fn sub_bar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Recessed dark pill tray that groups related toolbar controls cleanly.
pub(super) fn segment_tray_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_DEEP)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

/// Matte-black recessed DAW transport LCD display capsule.
pub(super) fn lcd_display_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_DEEP)),
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.09),
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

/// Modern flat dark card with subtle optional accent edge tint.
pub(super) fn card_style(accent: Option<Color>, _theme: &Theme) -> container::Style {
    let border_col = match accent {
        Some(c) => Color::from_rgba(c.r, c.g, c.b, 0.24),
        None => BORDER_HAIRLINE,
    };
    container::Style {
        background: Some(Background::Color(BG_CARD)),
        border: Border {
            color: border_col,
            width: 1.0,
            radius: 7.0.into(),
        },
        ..Default::default()
    }
}

// ── Button Styles ─────────────────────────────────────────────────────────────

/// Standard understated studio control button.
pub(super) fn studio_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_color) = match status {
        button::Status::Active => (BG_CONTROL, BORDER_CONTROL, TEXT_PRIMARY),
        button::Status::Hovered => (
            BG_HOVER,
            Color::from_rgba(1.0, 1.0, 1.0, 0.20),
            Color::WHITE,
        ),
        button::Status::Pressed => (BG_DEEP, BORDER_CONTROL, TEXT_SECONDARY),
        button::Status::Disabled => (BG_PANEL, BORDER_HAIRLINE, TEXT_MUTED),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border,
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

/// Borderless flat toolbar button: invisible at rest, subtle tinted pill when active.
/// Eliminates visual box-border clutter in dense DAW toolbars.
pub(super) fn ghost_button_style(
    active: bool,
    accent: Option<Color>,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let tint = accent.unwrap_or(ACCENT_BLUE);
    let (bg, border, text_color) = if active {
        let alpha = match status {
            button::Status::Hovered => 0.30,
            button::Status::Pressed => 0.18,
            _ => 0.22,
        };
        (
            Color::from_rgba(tint.r, tint.g, tint.b, alpha),
            Color::from_rgba(tint.r, tint.g, tint.b, 0.42),
            Color::from_rgb(
                (tint.r * 0.45 + 0.55).min(1.0),
                (tint.g * 0.45 + 0.55).min(1.0),
                (tint.b * 0.45 + 0.55).min(1.0),
            ),
        )
    } else {
        match status {
            button::Status::Hovered => (BG_HOVER, Color::TRANSPARENT, Color::WHITE),
            button::Status::Pressed => (BG_CONTROL, Color::TRANSPARENT, TEXT_PRIMARY),
            button::Status::Disabled => (Color::TRANSPARENT, Color::TRANSPARENT, TEXT_MUTED),
            button::Status::Active => (Color::TRANSPARENT, Color::TRANSPARENT, TEXT_SECONDARY),
        }
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border,
            width: if active { 1.0 } else { 0.0 },
            radius: 4.5.into(),
        },
        ..Default::default()
    }
}

/// Solid accent button for primary actions (Play, Record, Save*, Delete).
pub(super) fn accent_button_style(
    base: Color,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let bg = match status {
        button::Status::Active => base,
        button::Status::Hovered => Color::from_rgb(
            (base.r + 0.07).min(1.0),
            (base.g + 0.07).min(1.0),
            (base.b + 0.07).min(1.0),
        ),
        button::Status::Pressed => Color::from_rgb(
            (base.r * 0.84).max(0.0),
            (base.g * 0.84).max(0.0),
            (base.b * 0.84).max(0.0),
        ),
        button::Status::Disabled => BG_CONTROL,
    };
    let text_color = if matches!(status, button::Status::Disabled) {
        TEXT_MUTED
    } else {
        Color::WHITE
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.14),
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

/// Segmented sidebar tab pill.
pub(super) fn tab_button_style(
    active: bool,
    accent: Color,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let (bg, border, text_color) = if active {
        (
            Color::from_rgba(accent.r, accent.g, accent.b, 0.22),
            Color::from_rgba(accent.r, accent.g, accent.b, 0.45),
            Color::WHITE,
        )
    } else {
        match status {
            button::Status::Hovered => (BG_CONTROL, Color::TRANSPARENT, TEXT_PRIMARY),
            _ => (Color::TRANSPARENT, Color::TRANSPARENT, TEXT_MUTED),
        }
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border,
            width: if active { 1.0 } else { 0.0 },
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

/// Clean colored-dot track visibility pill.
pub(super) fn track_chip_style(
    color: Color,
    visible: bool,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered);
    let bg = if visible {
        Color::from_rgba(color.r, color.g, color.b, if hovered { 0.20 } else { 0.12 })
    } else if hovered {
        BG_HOVER
    } else {
        Color::TRANSPARENT
    };
    let border = if visible {
        Color::from_rgba(color.r, color.g, color.b, 0.36)
    } else {
        BORDER_HAIRLINE
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: if visible {
            Color::from_rgb(
                (color.r * 0.65 + 0.35).min(1.0),
                (color.g * 0.65 + 0.35).min(1.0),
                (color.b * 0.65 + 0.35).min(1.0),
            )
        } else {
            TEXT_MUTED
        },
        border: Border {
            color: border,
            width: 1.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    }
}

// ── Stereo LED Peak Meter Canvas Widget ───────────────────────────────────────

/// Dual-channel horizontal segmented LED peak meter (replaces raw `"L 0% R 0%"` text).
pub(super) fn stereo_meter_view<'a, M: 'a>(left: f32, right: f32) -> Element<'a, M> {
    iced::widget::canvas(StereoMeter {
        left: left.clamp(0.0, 1.0),
        right: right.clamp(0.0, 1.0),
    })
    .width(Length::Fixed(64.0))
    .height(Length::Fixed(18.0))
    .into()
}

struct StereoMeter {
    left: f32,
    right: f32,
}

impl<M> canvas::Program<M> for StereoMeter {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;

        // Recessed dark meter housing
        frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), BG_DEEP);

        const SEGMENTS: usize = 12;
        let pad_x = 3.0;
        let pad_y = 3.0;
        let gap_y = 2.0;
        let bar_h = ((h - pad_y * 2.0 - gap_y) * 0.5).max(3.0);
        let seg_gap = 1.5;
        let avail_w = (w - pad_x * 2.0).max(12.0);
        let seg_w = ((avail_w - seg_gap * (SEGMENTS as f32 - 1.0)) / SEGMENTS as f32).max(2.0);

        for (ch, level) in [self.left, self.right].into_iter().enumerate() {
            let y = pad_y + ch as f32 * (bar_h + gap_y);
            // Gentle perceptual curve so quiet signals register cleanly
            let lit = ((level.powf(0.65) * SEGMENTS as f32).round() as usize).min(SEGMENTS);
            for i in 0..SEGMENTS {
                let x = pad_x + i as f32 * (seg_w + seg_gap);
                let active = i < lit;
                let col = if i >= 10 {
                    if active {
                        ACCENT_RED
                    } else {
                        Color::from_rgba(0.86, 0.26, 0.30, 0.14)
                    }
                } else if i >= 7 {
                    if active {
                        ACCENT_AMBER
                    } else {
                        Color::from_rgba(0.88, 0.62, 0.18, 0.14)
                    }
                } else if active {
                    ACCENT_GREEN
                } else {
                    Color::from_rgba(0.14, 0.72, 0.50, 0.14)
                };
                frame.fill_rectangle(Point::new(x, y), Size::new(seg_w, bar_h), col);
            }
        }

        vec![frame.into_geometry()]
    }
}

// ── 3-Band Spectral Balance Mini-Bar Canvas Widget ────────────────────────────

/// Horizontal 3-band spectral energy balance bar (Low / Mid / High %) for the AI telemetry header.
pub(super) fn spectral_balance_view<'a, M: 'a>(low: f32, mid: f32, high: f32) -> Element<'a, M> {
    iced::widget::canvas(SpectralBalance { low, mid, high })
        .width(Length::Fill)
        .height(Length::Fixed(8.0))
        .into()
}

struct SpectralBalance {
    low: f32,
    mid: f32,
    high: f32,
}

impl<M> canvas::Program<M> for SpectralBalance {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;

        frame.fill_rectangle(Point::ORIGIN, Size::new(w, h), BG_DEEP);

        let sum = (self.low.max(0.0) + self.mid.max(0.0) + self.high.max(0.0)).max(1.0);
        let gap = 2.0;
        let usable = (w - gap * 2.0).max(3.0);
        let w_low = (self.low.max(0.0) / sum) * usable;
        let w_mid = (self.mid.max(0.0) / sum) * usable;
        let w_high = (usable - w_low - w_mid).max(0.0);

        let mut x = 0.0;
        if w_low > 0.5 {
            frame.fill_rectangle(
                Point::new(x, 1.0),
                Size::new(w_low, (h - 2.0).max(2.0)),
                Color::from_rgb(0.92, 0.54, 0.28), // warm low end
            );
        }
        x += w_low + gap;
        if w_mid > 0.5 {
            frame.fill_rectangle(
                Point::new(x, 1.0),
                Size::new(w_mid, (h - 2.0).max(2.0)),
                ACCENT_CYAN, // clear midrange
            );
        }
        x += w_mid + gap;
        if w_high > 0.5 {
            frame.fill_rectangle(
                Point::new(x, 1.0),
                Size::new(w_high, (h - 2.0).max(2.0)),
                ACCENT_VIOLET, // air & highs
            );
        }

        vec![frame.into_geometry()]
    }
}
