//! Shared dark-studio button and track-chip styles for MaaC Studio.

use iced::widget::button;
use iced::{Background, Border, Color, Theme};

pub(super) fn studio_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_color) = match status {
        button::Status::Active => (
            Color::from_rgb(0.145, 0.165, 0.210),
            Color::from_rgb(0.235, 0.270, 0.340),
            Color::from_rgb(0.86, 0.90, 0.95),
        ),
        button::Status::Hovered => (
            Color::from_rgb(0.200, 0.228, 0.290),
            Color::from_rgb(0.340, 0.390, 0.490),
            Color::WHITE,
        ),
        button::Status::Pressed => (
            Color::from_rgb(0.120, 0.138, 0.178),
            Color::from_rgb(0.280, 0.320, 0.400),
            Color::from_rgb(0.82, 0.86, 0.92),
        ),
        button::Status::Disabled => (
            Color::from_rgb(0.105, 0.118, 0.148),
            Color::from_rgb(0.165, 0.185, 0.230),
            Color::from_rgb(0.45, 0.49, 0.56),
        ),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border,
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

pub(super) fn accent_button_style(
    base: Color,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let bg = match status {
        button::Status::Active => base,
        button::Status::Hovered => Color::from_rgb(
            (base.r + 0.08).min(1.0),
            (base.g + 0.08).min(1.0),
            (base.b + 0.08).min(1.0),
        ),
        button::Status::Pressed => Color::from_rgb(
            (base.r * 0.85).max(0.0),
            (base.g * 0.85).max(0.0),
            (base.b * 0.85).max(0.0),
        ),
        button::Status::Disabled => Color::from_rgb(0.15, 0.17, 0.21),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: Color::WHITE,
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.16),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

pub(super) fn track_chip_style(
    color: Color,
    visible: bool,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered);
    let bg = if visible {
        Color::from_rgba(color.r, color.g, color.b, if hovered { 0.22 } else { 0.13 })
    } else if hovered {
        Color::from_rgb(0.15, 0.17, 0.21)
    } else {
        Color::from_rgb(0.10, 0.115, 0.145)
    };
    let border = if visible {
        Color::from_rgba(color.r, color.g, color.b, 0.65)
    } else {
        Color::from_rgb(0.22, 0.25, 0.30)
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: if visible {
            color
        } else {
            Color::from_rgb(0.45, 0.49, 0.56)
        },
        border: Border {
            color: border,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}
