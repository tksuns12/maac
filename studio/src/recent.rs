//! Persistent Recent Projects list and drag-and-drop file classification.
//!
//! Stores up to [`MAX_RECENT_PROJECTS`] recently opened `.maac` files in the
//! user's OS-standard application config directory (`recent.json`), with zero
//! external dependencies beyond `serde` / `serde_json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_RECENT_PROJECTS: usize = 12;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecentProject {
    pub path: PathBuf,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DroppedFileKind {
    MaacScore,
    MidiFile,
    WavAudio,
    SamplerBank,
    Unsupported,
}

/// Classify a file dropped onto the Studio window by its extension.
pub fn classify_dropped_file(path: &Path) -> DroppedFileKind {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return DroppedFileKind::Unsupported;
    };
    if ext.eq_ignore_ascii_case("maac") {
        DroppedFileKind::MaacScore
    } else if ext.eq_ignore_ascii_case("mid") || ext.eq_ignore_ascii_case("midi") {
        DroppedFileKind::MidiFile
    } else if ext.eq_ignore_ascii_case("wav") {
        DroppedFileKind::WavAudio
    } else if ext.eq_ignore_ascii_case("sf2") || ext.eq_ignore_ascii_case("sfz") {
        DroppedFileKind::SamplerBank
    } else {
        DroppedFileKind::Unsupported
    }
}

/// Human-readable label shown in the drag-hover overlay banner.
pub fn drop_action_label(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    match classify_dropped_file(path) {
        DroppedFileKind::MaacScore => format!("Drop to open MaaC score: {name}"),
        DroppedFileKind::MidiFile => format!("Drop to import MIDI file: {name}"),
        DroppedFileKind::WavAudio => format!("Drop to import WAV audio clip at playhead: {name}"),
        DroppedFileKind::SamplerBank => format!("Drop to import SF2/SFZ sampler: {name}"),
        DroppedFileKind::Unsupported => {
            format!("Unsupported file: {name} (drop .maac, .mid, .wav, .sf2, or .sfz)")
        }
    }
}

/// OS-standard config path for MaaC Studio's `recent.json`.
pub fn recent_projects_file_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Application Support")
                .join("maac-studio")
                .join("recent.json")
        })
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(|a| PathBuf::from(a).join("maac-studio").join("recent.json"))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|u| PathBuf::from(u).join(".maac-studio").join("recent.json"))
            })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(|x| PathBuf::from(x).join("maac-studio").join("recent.json"))
            .or_else(|| {
                std::env::var_os("HOME").map(|h| {
                    PathBuf::from(h)
                        .join(".config")
                        .join("maac-studio")
                        .join("recent.json")
                })
            })
    }
}

pub fn load_recent_projects() -> Vec<RecentProject> {
    let Some(file_path) = recent_projects_file_path() else {
        return Vec::new();
    };
    load_recent_projects_from(&file_path)
}

pub fn load_recent_projects_from(file_path: &Path) -> Vec<RecentProject> {
    let Ok(raw) = std::fs::read_to_string(file_path) else {
        return Vec::new();
    };
    let mut parsed: Vec<RecentProject> = serde_json::from_str(&raw).unwrap_or_default();
    parsed.truncate(MAX_RECENT_PROJECTS);
    parsed
}

pub fn save_recent_projects(entries: &[RecentProject]) {
    let Some(file_path) = recent_projects_file_path() else {
        return;
    };
    let _ = save_recent_projects_to(&file_path, entries);
}

pub fn save_recent_projects_to(file_path: &Path, entries: &[RecentProject]) -> Result<(), String> {
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| format!("failed to serialize recent projects: {e}"))?;
    std::fs::write(file_path, json)
        .map_err(|e| format!("failed to write {}: {e}", file_path.display()))
}

/// Insert or promote `path` to the front of `entries` (deduplicated, capped at
/// [`MAX_RECENT_PROJECTS`]).
pub fn push_recent_project(entries: &mut Vec<RecentProject>, path: PathBuf) {
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    let title = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| canonical.display().to_string());
    entries.retain(|e| e.path != canonical);
    entries.insert(
        0,
        RecentProject {
            path: canonical,
            title,
        },
    );
    entries.truncate(MAX_RECENT_PROJECTS);
}

/// Record a project into `entries` and persist it to the OS config file.
pub fn record_recent_project(entries: &mut Vec<RecentProject>, path: PathBuf) {
    push_recent_project(entries, path);
    save_recent_projects(entries);
}

/// Remove a specific path from `entries` and persist.
pub fn remove_recent_project(entries: &mut Vec<RecentProject>, path: &Path) {
    entries.retain(|e| e.path != path);
    save_recent_projects(entries);
}

/// Clear all entries and persist.
pub fn clear_recent_projects(entries: &mut Vec<RecentProject>) {
    entries.clear();
    save_recent_projects(entries);
}

/// Shorten a file path for compact UI display by replacing the home directory
/// prefix with `~`.
pub fn display_short_parent(path: &Path) -> String {
    let dir = path.parent().unwrap_or(path);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(home_os) = home {
        let home_path = PathBuf::from(home_os);
        if let Ok(rel) = dir.strip_prefix(&home_path) {
            if rel.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rel.display());
        }
    }
    dir.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_projects_dedup_promote_cap_and_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("maac-studio-recent-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let store = dir.join("recent.json");

        let mut list = Vec::new();
        for i in 0..15 {
            push_recent_project(&mut list, dir.join(format!("song_{i:02}.maac")));
        }
        assert_eq!(list.len(), MAX_RECENT_PROJECTS);
        assert_eq!(list[0].title, "song_14.maac");

        // Promoting an existing item moves it to index 0 without growing length.
        let promoted = list[5].path.clone();
        let promoted_title = list[5].title.clone();
        push_recent_project(&mut list, promoted.clone());
        assert_eq!(list.len(), MAX_RECENT_PROJECTS);
        assert_eq!(list[0].path, promoted);
        assert_eq!(list[0].title, promoted_title);

        save_recent_projects_to(&store, &list).expect("save recent projects");
        let reloaded = load_recent_projects_from(&store);
        assert_eq!(reloaded, list);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_dropped_files_handles_supported_and_unsupported_extensions() {
        assert_eq!(
            classify_dropped_file(Path::new("examples/hello.maac")),
            DroppedFileKind::MaacScore
        );
        assert_eq!(
            classify_dropped_file(Path::new("SONG.MAAC")),
            DroppedFileKind::MaacScore
        );
        assert_eq!(
            classify_dropped_file(Path::new("sketch.mid")),
            DroppedFileKind::MidiFile
        );
        assert_eq!(
            classify_dropped_file(Path::new("sketch.MIDI")),
            DroppedFileKind::MidiFile
        );
        assert_eq!(
            classify_dropped_file(Path::new("vocal.wav")),
            DroppedFileKind::WavAudio
        );
        assert_eq!(
            classify_dropped_file(Path::new("piano.sf2")),
            DroppedFileKind::SamplerBank
        );
        assert_eq!(
            classify_dropped_file(Path::new("strings.SFZ")),
            DroppedFileKind::SamplerBank
        );
        assert_eq!(
            classify_dropped_file(Path::new("notes.txt")),
            DroppedFileKind::Unsupported
        );
        assert_eq!(
            classify_dropped_file(Path::new("README")),
            DroppedFileKind::Unsupported
        );
    }
}
