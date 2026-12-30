//! Live dependency-aware file watcher (`maac watch`) for continuous rebuilds,
//! batch SFX re-export, and mix telemetry feedback with zero extra crate
//! dependencies.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::analyze::{self, AnalysisReport, AnalyzeOptions, AnalyzeWavExport, SectionMode, Window};
use crate::bundle::{
    self, sha256_digest, SourceBundle, MAX_BUNDLE_ASSETS, MAX_BUNDLE_FILE_BYTES,
    MAX_BUNDLE_SOURCES, MAX_IMPORT_DEPTH,
};
use crate::bundle_fs;
use crate::compiler;
use crate::export::{self, FrameRange, WavFormat};
use crate::plan::{PlanLimits, PortRef};
use crate::sfx_export::{export_sfx_bundle, SfxExportOptions, SfxFormat};
use crate::syntax;

const MAX_HASH_WATCH_BYTES: u64 = 4 * 1024 * 1024;
const SETTLE_MIN_MS: u64 = 25;
const SETTLE_MAX_MS: u64 = 50;
const MAX_SETTLE_POLLS: usize = 6;
const STOP_SLEEP_SLICE_MS: u64 = 25;
/// Minimum age before a file's `(len, mtime)` metadata can be trusted to reuse
/// its cached SHA-256 digest on idle poll ticks. Staying strictly past
/// filesystem timestamp granularity ensures same-second edits are always
/// re-hashed and never missed.
const MTIME_SETTLE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum WatchTarget {
    /// Rebuild a single WAV or OGG file on every save (optionally single-pass
    /// analyzed when `analyze == true`).
    Audio {
        output: PathBuf,
        format: SfxFormat,
        loop_wrap: bool,
        window: Option<String>,
        preroll: Option<f64>,
    },
    /// Batch-export all regions/variations via `export-sfx` on every save.
    Sfx {
        output_dir: PathBuf,
        format: SfxFormat,
        regions: Vec<String>,
        variations: u32,
        seed_stride: u32,
        pitch_jitter_cents: f64,
        trim_silence: bool,
        silence_threshold_db: f64,
        pad_ms: f64,
        manifest: bool,
    },
    /// Validate (and optionally analyze) without writing audio outputs.
    CheckOnly {
        window: Option<String>,
        preroll: Option<f64>,
    },
}

#[derive(Clone, Debug)]
pub struct WatchOptions {
    pub entry: PathBuf,
    pub project_root: Option<PathBuf>,
    pub target: WatchTarget,
    pub analyze: bool,
    pub leads: Vec<PortRef>,
    pub interval_ms: u64,
    pub once: bool,
    pub max_rebuilds: Option<u64>,
    pub json: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct WatchFindingSummary {
    pub severity: &'static str,
    pub kind: &'static str,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct WatchCycleEvent {
    pub cycle: u64,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub watched_files: usize,
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clips: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrated_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub true_peak_dbtp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings_count: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<WatchFindingSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileStamp {
    path: PathBuf,
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
    digest: Option<String>,
}

#[derive(Clone, Debug)]
struct CachedDigest {
    len: u64,
    modified: SystemTime,
    digest: String,
}

#[derive(Default)]
struct WatchStampCache {
    entries: HashMap<PathBuf, CachedDigest>,
}

impl WatchStampCache {
    fn digest_for(
        &mut self,
        path: &Path,
        len: u64,
        modified: Option<SystemTime>,
        now: SystemTime,
    ) -> Option<String> {
        let settled = modified.filter(|&mtime| {
            now.duration_since(mtime)
                .is_ok_and(|age| age >= MTIME_SETTLE_WINDOW)
        });
        if let (Some(mtime), Some(cached)) = (settled, self.entries.get(path)) {
            if cached.len == len && cached.modified == mtime {
                return Some(cached.digest.clone());
            }
        }
        let digest = fs::read(path).ok().map(|bytes| sha256_digest(&bytes));
        match (settled, &digest) {
            (Some(mtime), Some(hash)) => {
                self.entries.insert(
                    path.to_path_buf(),
                    CachedDigest {
                        len,
                        modified: mtime,
                        digest: hash.clone(),
                    },
                );
            }
            _ => {
                self.entries.remove(path);
            }
        }
        digest
    }

    fn remove(&mut self, path: &Path) {
        self.entries.remove(path);
    }

    fn retain_paths(&mut self, watched_paths: &[PathBuf]) {
        let keep: BTreeSet<&Path> = watched_paths.iter().map(PathBuf::as_path).collect();
        self.entries.retain(|path, _| keep.contains(path.as_path()));
    }
}

fn fingerprint_files_with_cache(
    paths: &[PathBuf],
    cache: &mut WatchStampCache,
    now: SystemTime,
) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| match fs::metadata(path) {
            Ok(meta) => {
                let len = meta.len();
                if len <= MAX_HASH_WATCH_BYTES {
                    let digest = cache.digest_for(path, len, meta.modified().ok(), now);
                    FileStamp {
                        path: path.clone(),
                        exists: true,
                        len,
                        modified: None,
                        digest,
                    }
                } else {
                    cache.remove(path);
                    FileStamp {
                        path: path.clone(),
                        exists: true,
                        len,
                        modified: meta.modified().ok(),
                        digest: None,
                    }
                }
            }
            Err(_) => {
                cache.remove(path);
                FileStamp {
                    path: path.clone(),
                    exists: false,
                    len: 0,
                    modified: None,
                    digest: None,
                }
            }
        })
        .collect()
}

fn fingerprint_file_with_limit(path: &Path, max_hash_bytes: u64) -> FileStamp {
    match fs::metadata(path) {
        Ok(meta) => {
            let len = meta.len();
            if len <= max_hash_bytes {
                let digest = fs::read(path).ok().map(|bytes| sha256_digest(&bytes));
                FileStamp {
                    path: path.to_path_buf(),
                    exists: true,
                    len,
                    modified: None,
                    digest,
                }
            } else {
                FileStamp {
                    path: path.to_path_buf(),
                    exists: true,
                    len,
                    modified: meta.modified().ok(),
                    digest: None,
                }
            }
        }
        Err(_) => FileStamp {
            path: path.to_path_buf(),
            exists: false,
            len: 0,
            modified: None,
            digest: None,
        },
    }
}

fn fingerprint_files_with_limit(paths: &[PathBuf], max_hash_bytes: u64) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| fingerprint_file_with_limit(path, max_hash_bytes))
        .collect()
}

fn fingerprint_files(paths: &[PathBuf]) -> Vec<FileStamp> {
    fingerprint_files_with_limit(paths, MAX_HASH_WATCH_BYTES)
}

fn stamp_from_loaded_bytes(path: &Path, bytes: &[u8], max_hash_bytes: u64) -> FileStamp {
    let len = bytes.len() as u64;
    if len <= max_hash_bytes {
        FileStamp {
            path: path.to_path_buf(),
            exists: true,
            len,
            modified: None,
            digest: Some(sha256_digest(bytes)),
        }
    } else {
        let modified = fs::metadata(path)
            .ok()
            .and_then(|meta| meta.modified().ok());
        FileStamp {
            path: path.to_path_buf(),
            exists: true,
            len,
            modified,
            digest: None,
        }
    }
}

/// Build the exact `FileStamp` vector corresponding to the bytes `load_bundle`
/// actually read into memory, so edits saved mid-render or immediately after
/// `emit_event` are never swallowed, while matching `fingerprint_files` for
/// files larger than `MAX_HASH_WATCH_BYTES`.
fn fingerprint_from_bundle(
    watched_paths: &[PathBuf],
    root: &Path,
    bundle: &SourceBundle,
) -> Vec<FileStamp> {
    fingerprint_from_bundle_with_limit(watched_paths, root, bundle, MAX_HASH_WATCH_BYTES)
}

fn fingerprint_from_bundle_with_limit(
    watched_paths: &[PathBuf],
    root: &Path,
    bundle: &SourceBundle,
    max_hash_bytes: u64,
) -> Vec<FileStamp> {
    let canonical_root = canonicalize_best_effort(root);
    let mut loaded: BTreeMap<PathBuf, &[u8]> = BTreeMap::new();
    for (rel, text) in &bundle.sources {
        let p = canonical_root.join(rel);
        let key = canonicalize_best_effort(&p);
        loaded.insert(key, text.as_bytes());
    }
    for (rel, bytes) in &bundle.assets {
        let p = canonical_root.join(rel);
        let key = canonicalize_best_effort(&p);
        loaded.insert(key, bytes.as_slice());
    }
    watched_paths
        .iter()
        .map(|path| {
            if let Some(bytes) = loaded.get(path) {
                stamp_from_loaded_bytes(path, bytes, max_hash_bytes)
            } else {
                fingerprint_file_with_limit(path, max_hash_bytes)
            }
        })
        .collect()
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(path) {
        return resolved;
    }
    let mut tail = Vec::new();
    let mut probe = path;
    while let Some(name) = probe.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            break;
        };
        if !parent.as_os_str().is_empty() {
            if let Ok(resolved_parent) = fs::canonicalize(parent) {
                let mut out = resolved_parent;
                for part in tail.into_iter().rev() {
                    out.push(part);
                }
                return out;
            }
        }
        probe = parent;
    }
    path.to_path_buf()
}

fn collect_watched_paths(
    entry: &Path,
    project_root: Option<&Path>,
    bundle: Option<&SourceBundle>,
) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    let canonical_entry = canonicalize_best_effort(entry);
    let raw_root = project_root
        .map(Path::to_path_buf)
        .or_else(|| canonical_entry.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let root = canonicalize_best_effort(&raw_root);
    set.insert(canonical_entry);
    if let Some(bundle) = bundle {
        for rel in bundle.sources.keys().chain(bundle.assets.keys()) {
            let p = root.join(rel);
            set.insert(canonicalize_best_effort(&p));
        }
    }
    set.into_iter().collect()
}

fn resolve_contained_watch_path(canonical_root: &Path, logical_path: &str) -> Option<PathBuf> {
    let candidate = logical_path
        .split('/')
        .fold(canonical_root.to_path_buf(), |acc, part| acc.join(part));
    if let Ok(resolved) = fs::canonicalize(&candidate) {
        return resolved.starts_with(canonical_root).then_some(resolved);
    }
    // Target does not exist yet: canonicalize the deepest existing ancestor so
    // non-existent watch paths match canonical paths once created, while still
    // enforcing root containment.
    let mut tail = Vec::new();
    let mut probe = candidate.as_path();
    while let Some(name) = probe.file_name() {
        tail.push(name.to_os_string());
        let parent = probe.parent()?;
        if let Ok(resolved_parent) = fs::canonicalize(parent) {
            if !resolved_parent.starts_with(canonical_root) {
                return None;
            }
            let mut out = resolved_parent;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out.starts_with(canonical_root).then_some(out);
        }
        probe = parent;
    }
    None
}

fn read_bounded_watch_file(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds bounded watch scan limit",
        ));
    }
    Ok(bytes)
}

struct FallbackScan {
    paths: BTreeSet<PathBuf>,
    scanned_bytes: BTreeMap<PathBuf, Vec<u8>>,
}

/// Best-effort local dependency scanner used when `bundle_fs::load_bundle` fails
/// (for example due to a syntax error, stale/missing hash pin, or missing file
/// in an imported `.maac` library or asset).
fn scan_fallback_dependencies(canonical_entry: &Path, root: &Path) -> FallbackScan {
    let canonical_root = canonicalize_best_effort(root);
    let mut paths = BTreeSet::new();
    paths.insert(canonical_entry.to_path_buf());
    let mut scanned_bytes = BTreeMap::new();

    let Ok(entry_logical) =
        bundle_fs::logical_path_under_root(&canonical_root, canonical_entry, canonical_entry)
    else {
        return FallbackScan {
            paths,
            scanned_bytes,
        };
    };

    let mut queue = VecDeque::from([(entry_logical.clone(), 0usize)]);
    let mut visited_sources = BTreeSet::from([entry_logical]);
    let mut asset_count = 0usize;

    while let Some((logical_path, depth)) = queue.pop_front() {
        let Some(disk_path) = resolve_contained_watch_path(&canonical_root, &logical_path) else {
            continue;
        };
        paths.insert(disk_path.clone());

        let Ok(meta) = fs::metadata(&disk_path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_BUNDLE_FILE_BYTES as u64 {
            continue;
        }
        let Ok(bytes) = read_bounded_watch_file(&disk_path, MAX_BUNDLE_FILE_BYTES) else {
            continue;
        };
        let parsed = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|src| syntax::parse(src).ok());
        scanned_bytes.insert(disk_path, bytes);

        let Some(document) = parsed else {
            continue;
        };

        for object in document.objects.values() {
            match object.kind.as_str() {
                "import" => {
                    if object.field("builtin").is_some() {
                        continue;
                    }
                    let Some(raw_path) = object.field("path").and_then(|f| f.value.as_string())
                    else {
                        continue;
                    };
                    let Ok(target) = bundle::normalize_file_reference(&logical_path, raw_path)
                    else {
                        continue;
                    };
                    if let Some(target_disk) =
                        resolve_contained_watch_path(&canonical_root, &target)
                    {
                        paths.insert(target_disk);
                    }
                    if depth < MAX_IMPORT_DEPTH
                        && visited_sources.len() < MAX_BUNDLE_SOURCES
                        && visited_sources.insert(target.clone())
                    {
                        queue.push_back((target, depth + 1));
                    }
                }
                "sample" | "impulse" if object.field("asset").is_some() => {}
                "wavetable" | "sample" | "impulse" => {
                    if asset_count >= MAX_BUNDLE_ASSETS {
                        continue;
                    }
                    let Some(raw_path) = object.field("path").and_then(|f| f.value.as_string())
                    else {
                        continue;
                    };
                    let Ok(target) = bundle::normalize_file_reference(&logical_path, raw_path)
                    else {
                        continue;
                    };
                    if let Some(target_disk) =
                        resolve_contained_watch_path(&canonical_root, &target)
                    {
                        if paths.insert(target_disk) {
                            asset_count += 1;
                        }
                    }
                }
                "asset" => {
                    if object.field("builtin").is_some() || asset_count >= MAX_BUNDLE_ASSETS {
                        continue;
                    }
                    let Some(raw_path) = object.field("path").and_then(|f| f.value.as_string())
                    else {
                        continue;
                    };
                    let base = if document.objects.values().any(|o| o.kind == "library") {
                        logical_path.as_str()
                    } else {
                        "package.maac"
                    };
                    let Ok(target) = bundle::normalize_file_reference(base, raw_path) else {
                        continue;
                    };
                    if let Some(target_disk) =
                        resolve_contained_watch_path(&canonical_root, &target)
                    {
                        if paths.insert(target_disk) {
                            asset_count += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    FallbackScan {
        paths,
        scanned_bytes,
    }
}

fn entry_meter(bundle: &SourceBundle) -> Option<crate::music::MeterMap> {
    let source = bundle.sources.get(&bundle.entry)?;
    analyze::meter_of(&syntax::parse(source).ok()?)
}

fn summarize_report(
    report: &AnalysisReport,
) -> (Option<f64>, Option<f64>, usize, Vec<WatchFindingSummary>) {
    let out = report.sources.iter().find(|s| s.role == "output");
    let lufs = out.and_then(|s| s.whole.integrated_lufs);
    let tp = out.and_then(|s| s.whole.true_peak_dbtp);
    let count = report.findings.len();
    let top: Vec<WatchFindingSummary> = report
        .findings
        .iter()
        .filter(|f| f.severity != "info")
        .take(5)
        .map(|f| WatchFindingSummary {
            severity: f.severity,
            kind: f.kind,
            message: f.message.clone(),
        })
        .collect();
    (lufs, tp, count, top)
}

fn run_single_cycle(
    cycle: u64,
    options: &WatchOptions,
    limits: &PlanLimits,
    watched_paths: &mut Vec<PathBuf>,
) -> (WatchCycleEvent, Vec<FileStamp>) {
    let started = Instant::now();
    let input_str = options.entry.display().to_string();
    let pre_stamp = fingerprint_files(watched_paths);

    let make_err = |code: String, message: String, watched_files: usize| WatchCycleEvent {
        cycle,
        ok: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        watched_files,
        input: input_str.clone(),
        output: None,
        format: None,
        frames: None,
        clips: None,
        integrated_lufs: None,
        true_peak_dbtp: None,
        findings_count: None,
        findings: Vec::new(),
        error_code: Some(code),
        error_message: Some(message),
    };

    let canonical_entry = match fs::canonicalize(&options.entry) {
        Ok(p) => p,
        Err(err) => {
            return (
                make_err(
                    "E_IO".into(),
                    format!("cannot resolve {}: {err}", options.entry.display()),
                    watched_paths.len(),
                ),
                pre_stamp,
            );
        }
    };
    let root = match options
        .project_root
        .clone()
        .or_else(|| canonical_entry.parent().map(Path::to_path_buf))
    {
        Some(r) => r,
        None => {
            return (
                make_err(
                    "E_REFERENCE".into(),
                    "entry source has no parent directory".into(),
                    watched_paths.len(),
                ),
                pre_stamp,
            );
        }
    };
    let bundle = match bundle_fs::load_bundle(&canonical_entry, &root) {
        Ok(b) => b,
        Err(diags) => {
            let scan = scan_fallback_dependencies(&canonical_entry, &root);
            let mut merged: BTreeSet<PathBuf> = watched_paths
                .iter()
                .map(|p| canonicalize_best_effort(p))
                .collect();
            merged.insert(canonical_entry);
            merged.extend(scan.paths);
            *watched_paths = merged.into_iter().collect();

            let pre_by_path: BTreeMap<PathBuf, FileStamp> = pre_stamp
                .into_iter()
                .map(|mut stamp| {
                    let key = canonicalize_best_effort(&stamp.path);
                    stamp.path = key.clone();
                    (key, stamp)
                })
                .collect();
            let err_stamp: Vec<FileStamp> = watched_paths
                .iter()
                .map(|path| {
                    if let Some(stamp) = pre_by_path.get(path) {
                        stamp.clone()
                    } else if let Some(bytes) = scan.scanned_bytes.get(path) {
                        stamp_from_loaded_bytes(path, bytes, MAX_HASH_WATCH_BYTES)
                    } else {
                        fingerprint_file_with_limit(path, MAX_HASH_WATCH_BYTES)
                    }
                })
                .collect();

            let (code, msg) = diags
                .first()
                .map(|d| (d.code.as_str().to_owned(), d.message.clone()))
                .unwrap_or_else(|| ("E_SYNTAX".into(), "failed to load bundle".into()));
            return (make_err(code, msg, watched_paths.len()), err_stamp);
        }
    };

    *watched_paths = collect_watched_paths(
        &options.entry,
        options.project_root.as_deref(),
        Some(&bundle),
    );
    let built_stamp = fingerprint_from_bundle(watched_paths, &root, &bundle);
    let watched_files = watched_paths.len();
    let ev = run_watch_target(
        cycle,
        started,
        input_str,
        watched_files,
        &bundle,
        options,
        limits,
    );
    (ev, built_stamp)
}

fn run_watch_target(
    cycle: u64,
    started: Instant,
    input_str: String,
    watched_files: usize,
    bundle: &SourceBundle,
    options: &WatchOptions,
    limits: &PlanLimits,
) -> WatchCycleEvent {
    let make_err = |code: String, message: String, wf: usize| WatchCycleEvent {
        cycle,
        ok: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        watched_files: wf,
        input: input_str.clone(),
        output: None,
        format: None,
        frames: None,
        clips: None,
        integrated_lufs: None,
        true_peak_dbtp: None,
        findings_count: None,
        findings: Vec::new(),
        error_code: Some(code),
        error_message: Some(message),
    };

    match &options.target {
        WatchTarget::Sfx {
            output_dir,
            format,
            regions,
            variations,
            seed_stride,
            pitch_jitter_cents,
            trim_silence,
            silence_threshold_db,
            pad_ms,
            manifest,
        } => {
            let fallback_stem = options
                .entry
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sfx")
                .to_owned();
            let sfx_opts = SfxExportOptions {
                output_dir: output_dir.clone(),
                format: *format,
                regions: regions.clone(),
                variations: *variations,
                seed_stride: *seed_stride,
                pitch_jitter_cents: *pitch_jitter_cents,
                trim_silence: *trim_silence,
                silence_threshold_db: *silence_threshold_db,
                pad_ms: *pad_ms,
                manifest: *manifest,
                force: true,
                fallback_stem,
            };
            match export_sfx_bundle(bundle, &sfx_opts, limits) {
                Ok(report) => {
                    let frames: u64 = report.clips.iter().map(|c| c.frames).sum();
                    WatchCycleEvent {
                        cycle,
                        ok: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        watched_files,
                        input: input_str,
                        output: Some(output_dir.display().to_string()),
                        format: Some(format.as_str().into()),
                        frames: Some(frames),
                        clips: Some(report.clips.len()),
                        integrated_lufs: None,
                        true_peak_dbtp: None,
                        findings_count: None,
                        findings: Vec::new(),
                        error_code: None,
                        error_message: None,
                    }
                }
                Err(err) => make_err(err.code, err.message, watched_files),
            }
        }
        WatchTarget::Audio {
            output,
            format,
            loop_wrap,
            window,
            preroll,
        } => {
            let plan = match compiler::compile_bundle_artifact_with_limits(bundle, limits) {
                Ok(p) => p,
                Err(diags) => {
                    let (code, msg) = diags
                        .first()
                        .map(|d| (d.code.as_str().to_owned(), d.message.clone()))
                        .unwrap_or_else(|| ("E_SYNTAX".into(), "compilation failed".into()));
                    return make_err(code, msg, watched_files);
                }
            };
            if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
                if let Err(err) = fs::create_dir_all(parent) {
                    return make_err(
                        "E_IO".into(),
                        format!("cannot create {}: {err}", parent.display()),
                        watched_files,
                    );
                }
            }
            if options.analyze {
                if *loop_wrap && window.is_some() {
                    return make_err(
                        "E_USAGE".into(),
                        "--loop-wrap cannot be combined with --window".into(),
                        watched_files,
                    );
                }
                let parsed_window = match window.as_deref().map(Window::parse).transpose() {
                    Ok(w) => w,
                    Err(e) => return make_err(e.code, e.message, watched_files),
                };
                let analyze_opts = AnalyzeOptions {
                    sections: SectionMode::Auto,
                    window: parsed_window,
                    preroll_seconds: *preroll,
                    sources: Vec::new(),
                    images: None,
                    force: true,
                    notes: false,
                    leads: options.leads.clone(),
                };
                let meter = entry_meter(bundle);
                let report_res = match format {
                    SfxFormat::Float32 => analyze::analyze_artifact_with_wav(
                        &plan,
                        meter.as_ref(),
                        &analyze_opts,
                        &AnalyzeWavExport {
                            path: output.clone(),
                            format: WavFormat::Float32,
                            force: true,
                            loop_wrap: *loop_wrap,
                        },
                        limits,
                    ),
                    SfxFormat::Pcm16 => analyze::analyze_artifact_with_wav(
                        &plan,
                        meter.as_ref(),
                        &analyze_opts,
                        &AnalyzeWavExport {
                            path: output.clone(),
                            format: WavFormat::Pcm16,
                            force: true,
                            loop_wrap: *loop_wrap,
                        },
                        limits,
                    ),
                    SfxFormat::Ogg => analyze::analyze_artifact_with_ogg(
                        &plan,
                        meter.as_ref(),
                        &analyze_opts,
                        output,
                        true,
                        *loop_wrap,
                        limits,
                    ),
                };
                match report_res {
                    Ok(report) => {
                        let (lufs, tp, f_count, top) = summarize_report(&report);
                        let out_frames = report
                            .wav
                            .as_ref()
                            .map(|w| w.frames)
                            .unwrap_or(report.frames);
                        WatchCycleEvent {
                            cycle,
                            ok: true,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            watched_files,
                            input: input_str,
                            output: Some(output.display().to_string()),
                            format: Some(format.as_str().into()),
                            frames: Some(out_frames),
                            clips: None,
                            integrated_lufs: lufs,
                            true_peak_dbtp: tp,
                            findings_count: Some(f_count),
                            findings: top,
                            error_code: None,
                            error_message: None,
                        }
                    }
                    Err(e) => make_err(e.code, e.message, watched_files),
                }
            } else {
                let resolved_range = if let Some(win_str) = window {
                    if *loop_wrap {
                        return make_err(
                            "E_USAGE".into(),
                            "--loop-wrap cannot be combined with --window".into(),
                            watched_files,
                        );
                    }
                    let parsed = match Window::parse(win_str) {
                        Ok(w) => w,
                        Err(e) => return make_err(e.code, e.message, watched_files),
                    };
                    let meter = entry_meter(bundle);
                    let (start, end) = match analyze::resolve_window_frames(
                        &plan,
                        meter.as_ref(),
                        &parsed,
                        limits,
                    ) {
                        Ok(pair) => pair,
                        Err(e) => return make_err(e.code, e.message, watched_files),
                    };
                    let mut r = FrameRange::new(start, end);
                    if let Some(secs) = *preroll {
                        if !secs.is_finite() || secs < 0.0 {
                            return make_err(
                                "E_USAGE".into(),
                                "--preroll must be a nonnegative number of seconds".into(),
                                watched_files,
                            );
                        }
                        if secs > 0.0 {
                            let pre = ((secs * f64::from(plan.output().sample_rate_hz)).round()
                                as u64)
                                .max(1);
                            r = r.with_preroll(pre);
                        }
                    }
                    Some(r)
                } else {
                    if preroll.is_some() {
                        return make_err(
                            "E_USAGE".into(),
                            "--preroll requires --window".into(),
                            watched_files,
                        );
                    }
                    None
                };

                let frames_res = match format {
                    SfxFormat::Float32 | SfxFormat::Pcm16 => {
                        let wf = if *format == SfxFormat::Float32 {
                            WavFormat::Float32
                        } else {
                            WavFormat::Pcm16
                        };
                        let res = if let Some(r) = resolved_range {
                            export::render_wav_to_path_artifact_range_with_limits(
                                &plan, output, wf, true, r, limits,
                            )
                        } else if *loop_wrap {
                            export::render_wav_to_path_artifact_loop_wrapped_with_limits(
                                &plan, output, wf, true, limits,
                            )
                        } else {
                            export::render_wav_to_path_artifact_with_limits(
                                &plan, output, wf, true, limits,
                            )
                        };
                        res.map(|s| s.frames)
                    }
                    SfxFormat::Ogg => export::render_ogg_to_path_artifact_with_limits(
                        &plan,
                        output,
                        true,
                        *loop_wrap,
                        resolved_range,
                        limits,
                    ),
                };
                match frames_res {
                    Ok(frames) => WatchCycleEvent {
                        cycle,
                        ok: true,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        watched_files,
                        input: input_str,
                        output: Some(output.display().to_string()),
                        format: Some(format.as_str().into()),
                        frames: Some(frames),
                        clips: None,
                        integrated_lufs: None,
                        true_peak_dbtp: None,
                        findings_count: None,
                        findings: Vec::new(),
                        error_code: None,
                        error_message: None,
                    },
                    Err(e) => make_err(e.code().to_owned(), e.to_string(), watched_files),
                }
            }
        }
        WatchTarget::CheckOnly { window, preroll } => {
            let plan = match compiler::compile_bundle_artifact_with_limits(bundle, limits) {
                Ok(p) => p,
                Err(diags) => {
                    let (code, msg) = diags
                        .first()
                        .map(|d| (d.code.as_str().to_owned(), d.message.clone()))
                        .unwrap_or_else(|| ("E_SYNTAX".into(), "compilation failed".into()));
                    return make_err(code, msg, watched_files);
                }
            };
            if options.analyze {
                let parsed_window = match window.as_deref().map(Window::parse).transpose() {
                    Ok(w) => w,
                    Err(e) => return make_err(e.code, e.message, watched_files),
                };
                if parsed_window.is_none() && preroll.is_some() {
                    return make_err(
                        "E_USAGE".into(),
                        "--preroll requires --window".into(),
                        watched_files,
                    );
                }
                let analyze_opts = AnalyzeOptions {
                    sections: SectionMode::Auto,
                    window: parsed_window,
                    preroll_seconds: *preroll,
                    sources: Vec::new(),
                    images: None,
                    force: true,
                    notes: false,
                    leads: options.leads.clone(),
                };
                let meter = entry_meter(bundle);
                match analyze::analyze_artifact(&plan, meter.as_ref(), &analyze_opts, limits) {
                    Ok(report) => {
                        let (lufs, tp, f_count, top) = summarize_report(&report);
                        WatchCycleEvent {
                            cycle,
                            ok: true,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            watched_files,
                            input: input_str,
                            output: None,
                            format: None,
                            frames: Some(report.frames),
                            clips: None,
                            integrated_lufs: lufs,
                            true_peak_dbtp: tp,
                            findings_count: Some(f_count),
                            findings: top,
                            error_code: None,
                            error_message: None,
                        }
                    }
                    Err(e) => make_err(e.code, e.message, watched_files),
                }
            } else {
                if window.is_some() || preroll.is_some() {
                    return make_err(
                        "E_USAGE".into(),
                        "--window requires --output or --analyze".into(),
                        watched_files,
                    );
                }
                WatchCycleEvent {
                    cycle,
                    ok: true,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    watched_files,
                    input: input_str,
                    output: None,
                    format: None,
                    frames: Some(plan.output().total_frames),
                    clips: None,
                    integrated_lufs: None,
                    true_peak_dbtp: None,
                    findings_count: None,
                    findings: Vec::new(),
                    error_code: None,
                    error_message: None,
                }
            }
        }
    }
}

pub fn format_watch_event_human(ev: &WatchCycleEvent) -> String {
    if !ev.ok {
        return format!(
            "[watch #{}] FAIL ({}ms) {}: {}",
            ev.cycle,
            ev.elapsed_ms,
            ev.error_code.as_deref().unwrap_or("E_ERROR"),
            ev.error_message.as_deref().unwrap_or("unknown error")
        );
    }
    let mut line = format!("[watch #{}] ok ({}ms)", ev.cycle, ev.elapsed_ms);
    if let Some(out) = &ev.output {
        line.push_str(&format!(" -> {out}"));
    }
    if let Some(clips) = ev.clips {
        line.push_str(&format!(
            " ({clips} clip{}, {})",
            if clips == 1 { "" } else { "s" },
            ev.format.as_deref().unwrap_or("audio")
        ));
    } else if let Some(frames) = ev.frames {
        match &ev.format {
            Some(fmt) => line.push_str(&format!(" ({frames}f, {fmt})")),
            None => line.push_str(&format!(" ({frames}f)")),
        }
    }
    if let Some(lufs) = ev.integrated_lufs {
        line.push_str(&format!(" | {lufs:.1} LUFS"));
    }
    if let Some(tp) = ev.true_peak_dbtp {
        line.push_str(&format!(" | {tp:.1} dBTP"));
    }
    if let Some(n) = ev.findings_count {
        line.push_str(&format!(" | {n} finding{}", if n == 1 { "" } else { "s" }));
    }
    for f in &ev.findings {
        line.push_str(&format!("\n  [{}] {}: {}", f.severity, f.kind, f.message));
    }
    line
}

#[cfg(unix)]
mod stop_signal {
    use std::sync::atomic::{AtomicBool, Ordering};

    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_stop_signal(_sig: libc::c_int) {
        STOP_REQUESTED.store(true, Ordering::SeqCst);
    }

    pub struct StopGuard {
        prev_int: Option<libc::sigaction>,
        prev_term: Option<libc::sigaction>,
    }

    impl StopGuard {
        pub fn install() -> Self {
            STOP_REQUESTED.store(false, Ordering::SeqCst);
            let prev_int = install_handler(libc::SIGINT);
            let prev_term = install_handler(libc::SIGTERM);
            Self {
                prev_int,
                prev_term,
            }
        }
    }

    impl Drop for StopGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.prev_int.take() {
                unsafe {
                    libc::sigaction(libc::SIGINT, &prev, std::ptr::null_mut());
                }
            }
            if let Some(prev) = self.prev_term.take() {
                unsafe {
                    libc::sigaction(libc::SIGTERM, &prev, std::ptr::null_mut());
                }
            }
            STOP_REQUESTED.store(false, Ordering::SeqCst);
        }
    }

    fn install_handler(signum: libc::c_int) -> Option<libc::sigaction> {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle_stop_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = libc::SA_RESTART;
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signum, &action, &mut prev) == 0 {
                Some(prev)
            } else {
                None
            }
        }
    }

    pub fn requested() -> bool {
        STOP_REQUESTED.load(Ordering::SeqCst)
    }
}

#[cfg(not(unix))]
mod stop_signal {
    pub struct StopGuard;

    impl StopGuard {
        pub fn install() -> Self {
            Self
        }
    }

    pub fn requested() -> bool {
        false
    }
}

fn sleep_interruptible(duration: Duration) -> bool {
    if stop_signal::requested() {
        return false;
    }
    let deadline = Instant::now() + duration;
    let slice = Duration::from_millis(STOP_SLEEP_SLICE_MS);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return !stop_signal::requested();
        }
        thread::sleep((deadline - now).min(slice));
        if stop_signal::requested() {
            return false;
        }
    }
}

fn has_transient_empty_or_missing(previous: &[FileStamp], current: &[FileStamp]) -> bool {
    previous
        .iter()
        .zip(current.iter())
        .any(|(old, new)| old.exists && old.len > 0 && (!new.exists || new.len == 0))
}

/// Wait briefly after a change is detected so non-atomic (truncate-then-write
/// or multi-chunk) editor saves settle before rebuilding. Returns `None` if a
/// stop signal arrives while waiting.
fn wait_for_stable_stamp(
    watched_paths: &[PathBuf],
    previous_stamp: &[FileStamp],
    initial_change: Vec<FileStamp>,
    settle: Duration,
) -> Option<Vec<FileStamp>> {
    let mut candidate = initial_change;
    let mut used_empty_grace = false;
    for _ in 0..MAX_SETTLE_POLLS {
        if !sleep_interruptible(settle) {
            return None;
        }
        let current = fingerprint_files(watched_paths);
        if current == candidate {
            if !used_empty_grace && has_transient_empty_or_missing(previous_stamp, &current) {
                used_empty_grace = true;
                continue;
            }
            return Some(current);
        }
        candidate = current;
    }
    Some(candidate)
}

/// Run the watch loop, printing either human status lines or NDJSON per cycle.
/// Returns process exit code (`0` on clean exit, `1` if `--once` failed).
pub fn run_watch_loop(options: &WatchOptions, limits: &PlanLimits) -> i32 {
    let _stop_guard = stop_signal::StopGuard::install();
    let poll = Duration::from_millis(options.interval_ms.clamp(50, 10_000));
    let settle =
        Duration::from_millis((poll.as_millis() as u64 / 2).clamp(SETTLE_MIN_MS, SETTLE_MAX_MS));
    let mut watched_paths =
        collect_watched_paths(&options.entry, options.project_root.as_deref(), None);

    if !options.json && !options.once {
        eprintln!(
            "watching {} (poll {}ms, Ctrl-C to stop)...",
            options.entry.display(),
            poll.as_millis()
        );
    }

    let mut cycle = 1u64;
    let (first, mut last_stamp) = run_single_cycle(cycle, options, limits, &mut watched_paths);
    emit_event(&first, options.json);
    if options.once {
        return if first.ok { 0 } else { 1 };
    }
    if stop_signal::requested() {
        return 0;
    }
    if options.max_rebuilds.is_some_and(|max| cycle >= max) {
        return if first.ok { 0 } else { 1 };
    }

    let mut stamp_cache = WatchStampCache::default();
    loop {
        if !sleep_interruptible(poll) {
            return 0;
        }
        let next_stamp =
            fingerprint_files_with_cache(&watched_paths, &mut stamp_cache, SystemTime::now());
        if next_stamp == last_stamp {
            continue;
        }
        let Some(settled_stamp) =
            wait_for_stable_stamp(&watched_paths, &last_stamp, next_stamp, settle)
        else {
            return 0;
        };
        if settled_stamp == last_stamp {
            continue;
        }
        cycle += 1;
        let (ev, stamp) = run_single_cycle(cycle, options, limits, &mut watched_paths);
        last_stamp = stamp;
        stamp_cache.retain_paths(&watched_paths);
        emit_event(&ev, options.json);
        if stop_signal::requested() {
            return 0;
        }
        if options.max_rebuilds.is_some_and(|max| cycle >= max) {
            return if ev.ok { 0 } else { 1 };
        }
    }
}

fn emit_event(ev: &WatchCycleEvent, json: bool) {
    use std::io::Write;
    if json {
        println!(
            "{}",
            serde_json::to_string(ev).expect("watch cycle event is serializable")
        );
    } else {
        println!("{}", format_watch_event_human(ev));
    }
    let _ = std::io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn minimal_score(pitch: &str) -> String {
        format!(
            r#"maac 1;
project w {{ score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}
tempo c {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
node k {{ type = "core.sine/1"; }}
pattern p {{ length = 1q; note n1 {{ at = 0q; dur = 1q; pitch = {pitch}; velocity = 8/10; }} }}
track t {{ target = &k:events; }}
place pl {{ pattern = &p; track = &t; at = 0q; }}
"#
        )
    }

    #[test]
    fn asset_over_4mib_matches_bundle_stamp_without_spurious_rebuild() {
        let dir = tempdir().unwrap();
        let entry = dir.path().join("main.maac");
        let big_asset = dir.path().join("big.pcm");

        let source = minimal_score("C4");
        let big_bytes = vec![0x2Au8; (MAX_HASH_WATCH_BYTES as usize) + 64];
        fs::write(&entry, &source).unwrap();
        fs::write(&big_asset, &big_bytes).unwrap();

        let mut bundle = SourceBundle::new("main.maac", source.clone());
        bundle.assets.insert("big.pcm".into(), big_bytes.clone());

        let watched_paths = collect_watched_paths(&entry, Some(dir.path()), Some(&bundle));
        assert_eq!(watched_paths.len(), 2);

        let built_stamp = fingerprint_from_bundle(&watched_paths, dir.path(), &bundle);
        let poll_stamp = fingerprint_files(&watched_paths);

        // Large asset must use (len, modified) with digest = None on both paths,
        // while small source files keep exact SHA-256 digests with modified = None.
        let big_canonical = fs::canonicalize(&big_asset).unwrap();
        let entry_canonical = fs::canonicalize(&entry).unwrap();
        let big_built = built_stamp
            .iter()
            .find(|s| s.path == big_canonical)
            .unwrap();
        assert_eq!(big_built.len, MAX_HASH_WATCH_BYTES + 64);
        assert!(big_built.digest.is_none());
        assert!(big_built.modified.is_some());

        let entry_built = built_stamp
            .iter()
            .find(|s| s.path == entry_canonical)
            .unwrap();
        assert!(entry_built.digest.is_some());
        assert!(entry_built.modified.is_none());

        // Unmodified >4 MiB asset must NOT cause a rebuild on subsequent polls.
        assert_eq!(
            poll_stamp, built_stamp,
            "unmodified asset > 4 MiB must produce identical stamps between bundle and poll"
        );

        // Actually modifying the >4 MiB asset MUST still trigger a rebuild.
        let mut larger = big_bytes;
        larger.push(0x99);
        fs::write(&big_asset, &larger).unwrap();
        let after_edit = fingerprint_files(&watched_paths);
        assert_ne!(after_edit, built_stamp);
    }

    #[test]
    fn mid_render_same_second_edit_is_not_swallowed_by_bundle_snapshot() {
        let dir = tempdir().unwrap();
        let entry = dir.path().join("live.maac");

        let v1 = minimal_score("C4");
        let v2 = minimal_score("G4");
        assert_eq!(
            v1.len(),
            v2.len(),
            "test requires equal-length edits within the same second"
        );
        fs::write(&entry, &v1).unwrap();

        let bundle = SourceBundle::new("live.maac", v1);
        let watched_paths = collect_watched_paths(&entry, Some(dir.path()), Some(&bundle));

        // Simulate user saving v2 on disk while cycle 1 is still rendering v1.
        fs::write(&entry, &v2).unwrap();

        let built_stamp = fingerprint_from_bundle(&watched_paths, dir.path(), &bundle);
        let next_poll = fingerprint_files(&watched_paths);
        assert_ne!(
            next_poll, built_stamp,
            "mid-render same-second edit must differ from the built bundle snapshot"
        );
    }

    #[test]
    fn initial_error_in_transitive_import_watches_all_imports_and_recovers() {
        let dir = tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir_all(&shared).unwrap();

        let leaf_path = shared.join("leaf.maac");
        let mid_path = shared.join("mid.maac");
        let entry_path = dir.path().join("main.maac");

        let leaf_good = r#"maac 1;
library leaf { version = "1.0.0"; }
pattern mel { length = 1q; note n1 { at = 0q; dur = 1q; pitch = E4; velocity = 8/10; } }
"#;
        let leaf_hash = sha256_digest(leaf_good.as_bytes());
        let mid_src = format!(
            r#"maac 1;
library mid {{ version = "1.0.0"; }}
import leaf {{ path = "leaf.maac"; hash = "{leaf_hash}"; }}
pattern p {{ length = 1q; note n1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 8/10; }} }}
"#
        );
        let mid_hash = sha256_digest(mid_src.as_bytes());
        let entry_src = format!(
            r#"maac 1;
project w {{ score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}
tempo c {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
import mid {{ path = "shared/mid.maac"; hash = "{mid_hash}"; }}
node k {{ type = "core.sine/1"; }}
track t {{ target = &k:events; }}
place pl {{ pattern = &mid.p; track = &t; at = 0q; }}
"#
        );

        // Start with broken syntax in the transitive leaf import.
        fs::write(&leaf_path, "maac 1;\nlibrary leaf { version = ; }\n").unwrap();
        fs::write(&mid_path, &mid_src).unwrap();
        fs::write(&entry_path, &entry_src).unwrap();

        let opts = WatchOptions {
            entry: entry_path.clone(),
            project_root: Some(dir.path().to_path_buf()),
            target: WatchTarget::CheckOnly {
                window: None,
                preroll: None,
            },
            analyze: false,
            leads: Vec::new(),
            interval_ms: 50,
            once: false,
            max_rebuilds: None,
            json: true,
        };
        let limits = PlanLimits::default();
        let mut watched_paths =
            collect_watched_paths(&opts.entry, opts.project_root.as_deref(), None);

        // Cycle 1 fails, but fallback scanner must register main, mid, and leaf.
        let (ev1, stamp1) = run_single_cycle(1, &opts, &limits, &mut watched_paths);
        assert!(!ev1.ok);
        assert_eq!(ev1.watched_files, 3);
        assert!(watched_paths.contains(&fs::canonicalize(&leaf_path).unwrap()));
        assert!(watched_paths.contains(&fs::canonicalize(&mid_path).unwrap()));

        // Untouched files after failed cycle must not trigger spurious rebuilds.
        assert_eq!(fingerprint_files(&watched_paths), stamp1);

        // Fixing ONLY leaf.maac must trigger a change and succeed on cycle 2.
        fs::write(&leaf_path, leaf_good).unwrap();
        assert_ne!(fingerprint_files(&watched_paths), stamp1);

        let (ev2, stamp2) = run_single_cycle(2, &opts, &limits, &mut watched_paths);
        assert!(ev2.ok, "cycle 2 should pass after fixing leaf: {:?}", ev2);
        assert_eq!(ev2.watched_files, 3);
        assert_eq!(fingerprint_files(&watched_paths), stamp2);

        // Introducing a syntax error into main.maac on cycle 3 must still preserve
        // previously discovered imports in watched_paths.
        fs::write(&entry_path, "maac 1;\nproject broken { score = [0q, ; }\n").unwrap();
        let (ev3, stamp3) = run_single_cycle(3, &opts, &limits, &mut watched_paths);
        assert!(!ev3.ok);
        assert_eq!(ev3.watched_files, 3);
        assert!(watched_paths.contains(&fs::canonicalize(&leaf_path).unwrap()));
        assert_eq!(fingerprint_files(&watched_paths), stamp3);
    }

    #[test]
    fn initial_missing_import_is_watched_and_triggers_when_created() {
        let dir = tempdir().unwrap();
        let lib_path = dir.path().join("lib.maac");
        let entry_path = dir.path().join("main.maac");

        let lib_good = r#"maac 1;
library lib { version = "1.0.0"; }
pattern p { length = 1q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
"#;
        let lib_hash = sha256_digest(lib_good.as_bytes());
        let entry_src = format!(
            r#"maac 1;
project w {{ score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}
tempo c {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
import lib {{ path = "lib.maac"; hash = "{lib_hash}"; }}
node k {{ type = "core.sine/1"; }}
track t {{ target = &k:events; }}
place pl {{ pattern = &lib.p; track = &t; at = 0q; }}
"#
        );
        fs::write(&entry_path, &entry_src).unwrap();

        let opts = WatchOptions {
            entry: entry_path.clone(),
            project_root: Some(dir.path().to_path_buf()),
            target: WatchTarget::CheckOnly {
                window: None,
                preroll: None,
            },
            analyze: false,
            leads: Vec::new(),
            interval_ms: 50,
            once: false,
            max_rebuilds: None,
            json: true,
        };
        let limits = PlanLimits::default();
        let mut watched_paths =
            collect_watched_paths(&opts.entry, opts.project_root.as_deref(), None);

        let (ev1, stamp1) = run_single_cycle(1, &opts, &limits, &mut watched_paths);
        assert!(!ev1.ok);
        assert_eq!(ev1.watched_files, 2);
        assert_eq!(fingerprint_files(&watched_paths), stamp1);

        // Creating lib.maac triggers change detection and succeeds on cycle 2.
        fs::write(&lib_path, lib_good).unwrap();
        assert_ne!(fingerprint_files(&watched_paths), stamp1);
        let (ev2, _) = run_single_cycle(2, &opts, &limits, &mut watched_paths);
        assert!(ev2.ok, "cycle 2 should succeed once lib.maac is created");
    }

    #[test]
    fn fallback_scanner_ignores_imports_escaping_project_root() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).unwrap();
        let outside = dir.path().join("outside.maac");
        fs::write(&outside, "maac 1;\nlibrary out { version = \"1.0.0\"; }\n").unwrap();

        let entry = project.join("main.maac");
        fs::write(
            &entry,
            r#"maac 1;
import esc { path = "../outside.maac"; hash = "sha256:0000000000000000000000000000000000000000000000000000000000000000"; }
"#,
        )
        .unwrap();

        let canonical_entry = fs::canonicalize(&entry).unwrap();
        let scan = scan_fallback_dependencies(&canonical_entry, &project);
        assert_eq!(scan.paths.len(), 1);
        assert!(scan.paths.contains(&canonical_entry));
    }

    #[test]
    fn settle_waits_out_truncate_then_write_non_atomic_save() {
        let dir = tempdir().unwrap();
        let entry = dir.path().join("live.maac");
        let v1 = minimal_score("C4");
        let v2 = minimal_score("G4");
        fs::write(&entry, &v1).unwrap();

        let watched_paths = vec![fs::canonicalize(&entry).unwrap()];
        let prev_stamp = fingerprint_files(&watched_paths);

        // Truncate file to 0 bytes to simulate a non-atomic save start.
        fs::File::create(&entry).unwrap();
        let truncated_stamp = fingerprint_files(&watched_paths);
        assert_ne!(truncated_stamp, prev_stamp);
        assert_eq!(truncated_stamp[0].len, 0);

        // Finish writing v2 on a background thread shortly after the settle wait begins.
        let writer_path = entry.clone();
        let writer_v2 = v2.clone();
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            fs::write(&writer_path, &writer_v2).unwrap();
        });

        let settled = wait_for_stable_stamp(
            &watched_paths,
            &prev_stamp,
            truncated_stamp,
            Duration::from_millis(25),
        )
        .expect("settle should complete without stop signal");
        handle.join().unwrap();

        assert_eq!(settled[0].len, v2.len() as u64);
        assert_eq!(
            settled[0].digest.as_deref(),
            Some(sha256_digest(v2.as_bytes()).as_str())
        );
    }

    #[test]
    fn stamp_cache_reuses_settled_digests_and_always_hashes_recent_edits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.maac");
        fs::write(&file, b"maac 1; // v1").unwrap();
        let mtime = fs::metadata(&file).unwrap().modified().unwrap();
        let paths = vec![file.clone()];
        let mut cache = WatchStampCache::default();

        // Within the 2s settle window, cache must NOT retain the digest so
        // same-second same-length edits are always re-hashed and detected.
        let recent_now = mtime + Duration::from_millis(500);
        let s1 = fingerprint_files_with_cache(&paths, &mut cache, recent_now);
        assert!(cache.entries.is_empty());

        fs::write(&file, b"maac 1; // v2").unwrap();
        // Force identical mtime to simulate coarse 1-second FS granularity.
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let s2 = fingerprint_files_with_cache(&paths, &mut cache, recent_now);
        assert_ne!(s1[0].digest, s2[0].digest);
        assert!(cache.entries.is_empty());

        // Once strictly past the settle window (>= 2s), the first poll caches
        // the digest and subsequent idle polls reuse it without re-reading.
        let settled_now = mtime + Duration::from_secs(5);
        let s3 = fingerprint_files_with_cache(&paths, &mut cache, settled_now);
        assert_eq!(s3, s2);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(
            cache.entries.get(&file).unwrap().digest.as_str(),
            s3[0].digest.as_deref().unwrap()
        );

        // If mtime advances on a later edit, the cache immediately misses and re-hashes.
        fs::write(&file, b"maac 1; // v3").unwrap();
        let later_mtime = mtime + Duration::from_secs(6);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later_mtime)
            .unwrap();
        let s4 = fingerprint_files_with_cache(
            &paths,
            &mut cache,
            later_mtime + Duration::from_millis(100),
        );
        assert_ne!(s4[0].digest, s3[0].digest);
        assert_eq!(s4[0].digest, Some(sha256_digest(b"maac 1; // v3")));
    }
}
