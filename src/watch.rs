//! Live dependency-aware file watcher (`maac watch`) for continuous rebuilds,
//! batch SFX re-export, and mix telemetry feedback with zero extra crate
//! dependencies.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::analyze::{self, AnalysisReport, AnalyzeOptions, AnalyzeWavExport, SectionMode, Window};
use crate::bundle::{sha256_digest, SourceBundle};
use crate::bundle_fs;
use crate::compiler;
use crate::export::{self, FrameRange, WavFormat};
use crate::plan::{PlanLimits, PortRef};
use crate::sfx_export::{export_sfx_bundle, SfxExportOptions, SfxFormat};
use crate::syntax;

const MAX_HASH_WATCH_BYTES: u64 = 4 * 1024 * 1024;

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
    CheckOnly,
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

fn fingerprint_files(paths: &[PathBuf]) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| match fs::metadata(path) {
            Ok(meta) => {
                let len = meta.len();
                if len <= MAX_HASH_WATCH_BYTES {
                    let digest = fs::read(path).ok().map(|bytes| sha256_digest(&bytes));
                    FileStamp {
                        path: path.clone(),
                        exists: true,
                        len,
                        modified: None,
                        digest,
                    }
                } else {
                    FileStamp {
                        path: path.clone(),
                        exists: true,
                        len,
                        modified: meta.modified().ok(),
                        digest: None,
                    }
                }
            }
            Err(_) => FileStamp {
                path: path.clone(),
                exists: false,
                len: 0,
                modified: None,
                digest: None,
            },
        })
        .collect()
}

/// Build the exact `FileStamp` vector corresponding to the bytes `load_bundle`
/// actually read into memory, so edits saved mid-render or immediately after
/// `emit_event` are never swallowed.
fn fingerprint_from_bundle(
    watched_paths: &[PathBuf],
    root: &Path,
    bundle: &SourceBundle,
) -> Vec<FileStamp> {
    let mut loaded: std::collections::BTreeMap<PathBuf, (u64, String)> =
        std::collections::BTreeMap::new();
    for (rel, text) in &bundle.sources {
        let p = root.join(rel);
        let key = fs::canonicalize(&p).unwrap_or(p);
        loaded.insert(key, (text.len() as u64, sha256_digest(text.as_bytes())));
    }
    for (rel, bytes) in &bundle.assets {
        let p = root.join(rel);
        let key = fs::canonicalize(&p).unwrap_or(p);
        loaded.insert(key, (bytes.len() as u64, sha256_digest(bytes)));
    }
    watched_paths
        .iter()
        .map(|path| {
            if let Some((len, digest)) = loaded.get(path) {
                FileStamp {
                    path: path.clone(),
                    exists: true,
                    len: *len,
                    modified: None,
                    digest: Some(digest.clone()),
                }
            } else {
                fingerprint_files(std::slice::from_ref(path))
                    .into_iter()
                    .next()
                    .unwrap()
            }
        })
        .collect()
}

fn collect_watched_paths(
    entry: &Path,
    project_root: Option<&Path>,
    bundle: Option<&SourceBundle>,
) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    let canonical_entry = fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    let root = project_root
        .map(Path::to_path_buf)
        .or_else(|| canonical_entry.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    set.insert(canonical_entry);
    if let Some(bundle) = bundle {
        for rel in bundle.sources.keys().chain(bundle.assets.keys()) {
            let p = root.join(rel);
            set.insert(fs::canonicalize(&p).unwrap_or(p));
        }
    }
    set.into_iter().collect()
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
            let (code, msg) = diags
                .first()
                .map(|d| (d.code.as_str().to_owned(), d.message.clone()))
                .unwrap_or_else(|| ("E_SYNTAX".into(), "failed to load bundle".into()));
            return (make_err(code, msg, watched_paths.len()), pre_stamp);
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
        WatchTarget::CheckOnly => {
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
                let analyze_opts = AnalyzeOptions {
                    sections: SectionMode::Auto,
                    window: None,
                    preroll_seconds: None,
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

/// Run the watch loop, printing either human status lines or NDJSON per cycle.
/// Returns process exit code (`0` on clean exit, `1` if `--once` failed).
pub fn run_watch_loop(options: &WatchOptions, limits: &PlanLimits) -> i32 {
    let poll = Duration::from_millis(options.interval_ms.clamp(50, 10_000));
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
    if options.max_rebuilds.is_some_and(|max| cycle >= max) {
        return if first.ok { 0 } else { 1 };
    }

    loop {
        thread::sleep(poll);
        let next_stamp = fingerprint_files(&watched_paths);
        if next_stamp == last_stamp {
            continue;
        }
        cycle += 1;
        let (ev, stamp) = run_single_cycle(cycle, options, limits, &mut watched_paths);
        last_stamp = stamp;
        emit_event(&ev, options.json);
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
