//! Built-in starter `.maac` templates embedded directly in the `maac` binary
//! so `maac init` works immediately after `cargo install maac` or `install.sh`
//! without cloning the repository.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::export::{self, ExportError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TemplateKind {
    GameBgm,
    GameStems,
    SfxPack,
    Hello,
    Christmas,
}

#[derive(Clone, Debug, Serialize)]
pub struct TemplateInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub profile: &'static str,
    pub next_command_hint: &'static str,
}

pub const ALL_TEMPLATE_KINDS: [TemplateKind; 5] = [
    TemplateKind::GameBgm,
    TemplateKind::GameStems,
    TemplateKind::SfxPack,
    TemplateKind::Hello,
    TemplateKind::Christmas,
];

impl TemplateKind {
    pub const fn id(self) -> &'static str {
        match self {
            Self::GameBgm => "game-bgm",
            Self::GameStems => "game-stems",
            Self::SfxPack => "sfx-pack",
            Self::Hello => "hello",
            Self::Christmas => "christmas",
        }
    }

    pub const fn info(self) -> TemplateInfo {
        match self {
            Self::GameBgm => TemplateInfo {
                id: "game-bgm",
                title: "Adventure Town BGM (Starlight Harbor)",
                description: "8-bar orchestral adventure BGM with shared harmony timeline and named sections; ready for --loop-wrap --format ogg and surgical git diffs.",
                profile: "song",
                next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o bgm.ogg",
            },
            Self::GameStems => TemplateInfo {
                id: "game-stems",
                title: "Vertical-Remixing Game Stems (Explore / Combat / Lead / Kick)",
                description: "Sample-locked layered game BGM declaring `layers` delivery targets for zero-bleed seamless looping stems.",
                profile: "song",
                next_command_hint: "maac deliver <FILE> --delivery layers --loop-wrap --profile song --output-dir out/",
            },
            Self::SfxPack => TemplateInfo {
                id: "sfx-pack",
                title: "Game SFX Pack (UI Click, Coin, Jump, Impact)",
                description: "4 custom-synthesized game sound effects with named regions for batch slicing, silence trimming, and seeded variations.",
                profile: "song",
                next_command_hint: "maac export-sfx <FILE> -o out/sfx/ --format ogg --trim-silence --variations 3 --pitch-jitter-cents 35 --manifest --profile song",
            },
            Self::Hello => TemplateInfo {
                id: "hello",
                title: "Minimal Piano & Drums Starter",
                description: "Compact 4-bar studio piano and drum groove compiling in under a second with default limits.",
                profile: "default",
                next_command_hint: "maac build <FILE> -o hello.wav",
            },
            Self::Christmas => TemplateInfo {
                id: "christmas",
                title: "Seasonal Variation Example (Starlight Harbor + Sleigh Bells)",
                description: "Demonstrates non-destructive additive layering (celesta, chimes, sleigh bells) over the shared harmony timeline.",
                profile: "song",
                next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o christmas.ogg",
            },
        }
    }

    pub const fn source(self) -> &'static str {
        match self {
            Self::GameBgm => include_str!("../skills/maac-audio/examples/game-bgm-base.maac"),
            Self::GameStems => include_str!("../skills/maac-audio/examples/game-bgm-stems.maac"),
            Self::SfxPack => include_str!("../skills/maac-audio/examples/game-sfx-pack.maac"),
            Self::Hello => include_str!("../examples/hello.maac"),
            Self::Christmas => {
                include_str!("../skills/maac-audio/examples/game-bgm-christmas.maac")
            }
        }
    }
}

pub fn all_templates() -> Vec<TemplateInfo> {
    ALL_TEMPLATE_KINDS.iter().map(|k| k.info()).collect()
}

/// Resolve the destination `.maac` path for `maac init`:
/// - `None` -> `./main.maac`
/// - Path ending in `.maac` -> that file path directly
/// - Any other path (directory name) -> `<DIR>/main.maac`
pub fn resolve_scaffold_path(output: Option<&Path>) -> PathBuf {
    match output {
        None => PathBuf::from("main.maac"),
        Some(path) => {
            let is_maac_file = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("maac"));
            if is_maac_file {
                path.to_path_buf()
            } else {
                path.join("main.maac")
            }
        }
    }
}

/// Atomically write a built-in template `.maac` file, creating parent
/// directories if needed and refusing overwrite unless `force` is true.
pub fn scaffold_template(
    kind: TemplateKind,
    output: Option<&Path>,
    force: bool,
) -> Result<(PathBuf, TemplateInfo, usize), ExportError> {
    let dest = resolve_scaffold_path(output);
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(ExportError::from)?;
    }
    let src = kind.source();
    export::atomic_write(&dest, src.as_bytes(), force)?;
    Ok((dest, kind.info(), src.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::SourceBundle;
    use crate::compiler::compile_bundle_artifact_with_limits;
    use crate::plan::PlanLimits;
    use std::collections::BTreeMap;

    #[test]
    fn all_embedded_templates_compile_cleanly() {
        for kind in ALL_TEMPLATE_KINDS {
            let mut sources = BTreeMap::new();
            sources.insert("main.maac".into(), kind.source().to_owned());
            let bundle = SourceBundle {
                entry: "main.maac".into(),
                sources,
                assets: BTreeMap::new(),
            };
            let limits = if kind == TemplateKind::Hello {
                PlanLimits::default()
            } else {
                PlanLimits::song()
            };
            let plan = compile_bundle_artifact_with_limits(&bundle, &limits)
                .unwrap_or_else(|e| panic!("template `{}` failed to compile: {e:?}", kind.id()));
            assert!(
                plan.output().total_frames > 0,
                "template `{}` produced zero frames",
                kind.id()
            );
        }
    }
}
