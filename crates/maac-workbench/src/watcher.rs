//! Project directory watcher for live collaboration with external editors and AI agents.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const BROAD_HOME_SUBDIRS: &[&str] = &[
    "Desktop",
    "Downloads",
    "Documents",
    "Music",
    "Movies",
    "Pictures",
    "Public",
    "Library",
];

fn normalize_watch_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            return canon_parent.join(name);
        }
    }
    path.to_path_buf()
}

/// True if `path` is a `<song>.maac-artic.json` articulation sidecar file.
pub fn is_articulation_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".maac-artic.json"))
}

/// True if `path` has a MaaC source, audio asset, or articulation sidecar filename.
pub fn is_relevant_watched_file(path: &Path) -> bool {
    if is_articulation_sidecar(path) {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("maac")
                || ext.eq_ignore_ascii_case("wav")
                || ext.eq_ignore_ascii_case("pcm")
        })
}

/// True when `dir` is a broad user/system directory (`$HOME`, `~/Desktop`,
/// `~/Downloads`, `/`, temp root, etc.) that must never be watched recursively.
pub fn is_broad_directory(dir: &Path) -> bool {
    let norm = normalize_watch_path(dir);
    let matches_candidate = |candidate: &Path| {
        let cand_norm = normalize_watch_path(candidate);
        dir == candidate || norm == candidate || dir == cand_norm || norm == cand_norm
    };

    if dir.parent().is_none() || norm.parent().is_none() {
        return true;
    }

    let tmp = std::env::temp_dir();
    if matches_candidate(&tmp) {
        return true;
    }

    for sys_root in [
        "/tmp",
        "/private/tmp",
        "/var",
        "/private/var",
        "/Users",
        "/home",
    ] {
        if matches_candidate(Path::new(sys_root)) {
            return true;
        }
    }

    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        if matches_candidate(&home) {
            return true;
        }
        for sub in BROAD_HOME_SUBDIRS {
            if matches_candidate(&home.join(sub)) {
                return true;
            }
        }
    }

    false
}

/// Choose whether `project_root` should be watched recursively or non-recursively.
///
/// Broad user directories (`~/Desktop`, `~/Downloads`, `$HOME`, etc.) and standalone
/// folders without a project marker (`maac.toml` / `.git`) or subdirectory imports
/// default to `RecursiveMode::NonRecursive`.
pub fn watch_mode_for_root(project_root: &Path, watched_files: &[PathBuf]) -> RecursiveMode {
    if is_broad_directory(project_root) {
        return RecursiveMode::NonRecursive;
    }
    if project_root.join("maac.toml").is_file() || project_root.join(".git").exists() {
        return RecursiveMode::Recursive;
    }
    let norm_root = normalize_watch_path(project_root);
    let has_subdir_import = watched_files.iter().any(|p| {
        let norm_p = normalize_watch_path(p);
        norm_p
            .parent()
            .is_some_and(|parent| parent != norm_root && parent.starts_with(&norm_root))
    });
    if has_subdir_import {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    }
}

/// Build a normalized set of allowed paths for scoped file-watcher filtering.
pub fn build_allowed_file_set(watched_files: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut set = BTreeSet::new();
    for p in watched_files {
        set.insert(p.clone());
        set.insert(normalize_watch_path(p));
    }
    set
}

/// True if `event_path` matches an explicitly watched file in `allowed_files`.
pub fn event_matches_scoped(event_path: &Path, allowed_files: &BTreeSet<PathBuf>) -> bool {
    allowed_files.contains(event_path) || allowed_files.contains(&normalize_watch_path(event_path))
}

pub struct ProjectWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<Instant>,
}

impl ProjectWatcher {
    pub fn watch(project_root: &Path) -> Result<Self, String> {
        let mode = watch_mode_for_root(project_root, &[]);
        let norm_root = normalize_watch_path(project_root);
        let non_recursive = mode == RecursiveMode::NonRecursive;

        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            let relevant_kind = matches!(
                event.kind,
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
            );
            if !relevant_kind {
                return;
            }
            let touches_source = event.paths.iter().any(|path| {
                if !is_relevant_watched_file(path) {
                    return false;
                }
                if non_recursive {
                    let norm_parent = path.parent().map(normalize_watch_path);
                    norm_parent.as_deref() == Some(norm_root.as_path())
                } else {
                    true
                }
            });
            if touches_source {
                let _ = tx.send(Instant::now());
            }
        })
        .map_err(|err| format!("cannot start file watcher: {err}"))?;

        watcher
            .watch(project_root, mode)
            .map_err(|err| format!("cannot watch {}: {err}", project_root.display()))?;

        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// Watch only the exact local files belonging to a compiled score (the entry
    /// `.maac`, its imported local `.maac`/asset files, and its `.maac-artic.json`
    /// sidecar). Each unique parent directory is watched non-recursively so opening
    /// a standalone `.maac` inside `~/Desktop` or `~/Downloads` never watches the
    /// whole tree and ignores unrelated `.wav`/`.pcm`/`.maac` writes.
    pub fn watch_scoped(project_root: &Path, watched_files: &[PathBuf]) -> Result<Self, String> {
        if watched_files.is_empty() {
            return Self::watch(project_root);
        }

        let allowed = build_allowed_file_set(watched_files);
        let mut dirs_to_watch: BTreeSet<PathBuf> = BTreeSet::new();
        for file in watched_files {
            if let Some(parent) = file.parent() {
                let norm_parent = normalize_watch_path(parent);
                if norm_parent.is_dir() {
                    dirs_to_watch.insert(norm_parent);
                }
            }
        }
        if dirs_to_watch.is_empty() && project_root.is_dir() {
            dirs_to_watch.insert(normalize_watch_path(project_root));
        }

        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            let relevant_kind = matches!(
                event.kind,
                EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
            );
            if !relevant_kind {
                return;
            }
            if event
                .paths
                .iter()
                .any(|path| event_matches_scoped(path, &allowed))
            {
                let _ = tx.send(Instant::now());
            }
        })
        .map_err(|err| format!("cannot start file watcher: {err}"))?;

        for dir in &dirs_to_watch {
            watcher
                .watch(dir, RecursiveMode::NonRecursive)
                .map_err(|err| format!("cannot watch {}: {err}", dir.display()))?;
        }

        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// Drain all queued filesystem notifications and return the latest event
    /// timestamp, if any arrived since the last poll.
    pub fn poll_latest(&self) -> Option<Instant> {
        let mut latest = None;
        while let Ok(at) = self.rx.try_recv() {
            latest = Some(at);
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait_for_event(watcher: &ProjectWatcher, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if watcher.poll_latest().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        watcher.poll_latest().is_some()
    }

    #[test]
    fn recognizes_articulation_sidecar_and_relevant_extensions() {
        assert!(is_relevant_watched_file(Path::new("/tmp/song.maac")));
        assert!(is_relevant_watched_file(Path::new("/tmp/kick.wav")));
        assert!(is_relevant_watched_file(Path::new("/tmp/snare.PCM")));
        assert!(is_relevant_watched_file(Path::new(
            "/tmp/song.maac-artic.json"
        )));
        assert!(is_relevant_watched_file(Path::new(
            "/tmp/SONG.MAAC-ARTIC.JSON"
        )));
        assert!(!is_relevant_watched_file(Path::new("/tmp/package.json")));
        assert!(!is_relevant_watched_file(Path::new("/tmp/notes.txt")));
    }

    #[test]
    fn avoids_recursive_watch_on_broad_dirs_and_unmarked_standalone_dirs() {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            assert!(is_broad_directory(&home));
            assert!(is_broad_directory(&home.join("Desktop")));
            assert!(is_broad_directory(&home.join("Downloads")));
            assert_eq!(
                watch_mode_for_root(&home.join("Desktop"), &[]),
                RecursiveMode::NonRecursive
            );
            assert!(!is_broad_directory(
                &home.join("Desktop").join("dedicated_maac_project_99999")
            ));
        }
        assert!(is_broad_directory(&std::env::temp_dir()));

        let root = std::env::temp_dir().join("maac_watcher_mode_test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("parts")).unwrap();
        let entry = root.join("song.maac");
        let imported = root.join("parts").join("strings.maac");
        std::fs::write(&entry, "maac 1;").unwrap();
        std::fs::write(&imported, "maac 1;").unwrap();

        // Standalone folder with no marker and no subdir imports -> NonRecursive.
        assert_eq!(
            watch_mode_for_root(&root, std::slice::from_ref(&entry)),
            RecursiveMode::NonRecursive
        );
        // Folder with subdir import -> Recursive.
        assert_eq!(
            watch_mode_for_root(&root, &[entry.clone(), imported]),
            RecursiveMode::Recursive
        );
        // Folder with maac.toml marker -> Recursive even with empty watched_files.
        std::fs::write(root.join("maac.toml"), "").unwrap();
        assert_eq!(watch_mode_for_root(&root, &[]), RecursiveMode::Recursive);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scoped_watcher_fires_for_sidecar_and_ignores_unrelated_files_and_subdirs() {
        let root = std::env::temp_dir().join("maac_scoped_watcher_live_test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("unrelated_subdir")).unwrap();
        std::fs::create_dir_all(root.join("parts")).unwrap();

        let entry = root.join("demo.maac");
        let imported = root.join("parts").join("harmony.maac");
        let sidecar = root.join("demo.maac-artic.json");
        std::fs::write(&entry, "maac 1;").unwrap();
        std::fs::write(&imported, "maac 1;").unwrap();

        let watcher = ProjectWatcher::watch_scoped(
            &root,
            &[entry.clone(), imported.clone(), sidecar.clone()],
        )
        .expect("start scoped watcher");
        // Drain any initial OS watcher settle events.
        std::thread::sleep(Duration::from_millis(150));
        let _ = watcher.poll_latest();

        // 1. Unrelated .wav / .pcm / .maac in same dir or nested subdir must NOT trigger!
        std::fs::write(root.join("unrelated.wav"), b"RIFF").unwrap();
        std::fs::write(root.join("other.maac"), "maac 1;").unwrap();
        std::fs::write(
            root.join("unrelated_subdir").join("bounce.pcm"),
            b"\x00\x00",
        )
        .unwrap();
        assert!(
            !wait_for_event(&watcher, Duration::from_millis(350)),
            "unrelated files in parent dir or subdirs must not trigger scoped watcher"
        );

        // 2. Creating/editing the .maac-artic.json sidecar MUST trigger!
        std::fs::write(&sidecar, r#"{"maps":[],"tracks":{}}"#).unwrap();
        assert!(
            wait_for_event(&watcher, Duration::from_secs(2)),
            ".maac-artic.json sidecar edit must trigger scoped watcher"
        );
        let _ = watcher.poll_latest();

        // 3. Editing an imported local .maac in a subdirectory MUST trigger!
        std::fs::write(&imported, "maac 1;\n// updated").unwrap();
        assert!(
            wait_for_event(&watcher, Duration::from_secs(2)),
            "imported module edit must trigger scoped watcher"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
