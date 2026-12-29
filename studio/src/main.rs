mod app;
mod code_view;
mod collab;
mod midi;
mod midi_file;
mod preview;
mod recent;
mod sampler_import;
mod timeline;
mod updater;
mod watcher;

pub(crate) use maac_studio::{
    analysis, audio, audio_clips, automation, editor, harmony, mixer, plugins, project, routing,
    takes,
};

#[cfg(target_os = "macos")]
use std::borrow::Cow;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
use iced::Font;
use iced::{window, Size};

const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

fn main() -> iced::Result {
    let initial_path = std::env::args_os().nth(1).map(PathBuf::from);
    let icon = window::icon::from_rgba(APP_ICON_RGBA.to_vec(), 64, 64).ok();
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut app = iced::application(
        move || app::StudioApp::new(initial_path.clone()),
        app::StudioApp::update,
        app::StudioApp::view,
    )
    .title(app::StudioApp::title)
    .subscription(app::StudioApp::subscription)
    .theme(app::StudioApp::theme)
    .window(window::Settings {
        size: Size::new(1360.0, 840.0),
        icon,
        ..window::Settings::default()
    });

    // Register macOS's built-in Korean/CJK sans-serif font so Hangul review pins,
    // AI chat prompts, and replies render crisply alongside Latin UI text.
    #[cfg(target_os = "macos")]
    {
        if let Ok(bytes) = std::fs::read("/System/Library/Fonts/AppleSDGothicNeo.ttc") {
            app = app
                .font(Cow::Owned(bytes))
                .default_font(Font::with_name("Apple SD Gothic Neo"));
        } else if let Ok(bytes) =
            std::fs::read("/System/Library/Fonts/Supplemental/AppleGothic.ttf")
        {
            app = app
                .font(Cow::Owned(bytes))
                .default_font(Font::with_name("AppleGothic"));
        }
    }

    app.run()
}
