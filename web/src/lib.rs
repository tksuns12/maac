//! Zero-dependency `wasm32-unknown-unknown` C-ABI bridge for the MaaC browser
//! playground. Exposes single-pass compile + render + `maac analyze`, in-memory
//! WAV / Ogg Vorbis / MIDI export, `.mid` -> `.maac` import, and per-region SFX
//! auditioning & download without requiring `wasm-bindgen` or Node.js.

use std::alloc::{alloc as std_alloc, dealloc as std_dealloc, Layout};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use maac::analyze::{self, AnalyzeOptions, Finding, SectionMode};
use maac::bundle::sha256_digest;
use maac::export::{self, WavFormat};
use maac::library::LibrarySet;
use maac::midi_export::{self, MidiExportOptions};
use maac::midi_import;
use maac::plan::{EventKind, PlanLimits};
use maac::sampler_import::{
    sanitize_maac_ident, sf2, ImportedInstrument, ImportedSample, ImportedZone,
};
use maac::sfx_export::{self, SfxClipReport, SfxFormat};
use maac::stdlib;
use maac::templates::ALL_TEMPLATE_KINDS;
use maac::{compiler, dsp, syntax, Diagnostics, PlanArtifact, SourceBundle};
use serde::Serialize;

/// Browser-safe render duration ceiling for 32-bit WASM linear memory
/// (180 s @ 48 kHz stereo = ~138 MB `f64` PCM + ~69 MB packed `f32`),
/// rejecting huge scores cleanly with `E_RESOURCE_LIMIT` before OOM-trapping.
pub const WASM_MAX_DURATION_SECONDS: u32 = 180;

pub fn wasm_plan_limits() -> PlanLimits {
    PlanLimits {
        max_duration_seconds: WASM_MAX_DURATION_SECONDS,
        ..PlanLimits::song()
    }
}

fn clear_last_result() {
    LAST_RESULT.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.shrink_to_fit();
    });
}

fn clear_cached_render() {
    CACHED_RENDER.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

struct CachedRender {
    source_hash: u64,
    loop_wrap: bool,
    sample_rate_hz: u32,
    channels: u8,
    pcm_f64: Rc<Vec<f64>>,
}

thread_local! {
    static LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static CACHED_RENDER: RefCell<Option<CachedRender>> = const { RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn js_panic(ptr: *const u8, len: usize);
    fn js_progress(done: u32, total: u32, phase: u32, bar_cur: u32, bar_total: u32);
}

const PROGRESS_PHASE_COMPILE: u32 = 0;
const PROGRESS_PHASE_RENDER: u32 = 1;
const PROGRESS_PHASE_FINALIZE: u32 = 2;

fn score_bar_count(plan: &PlanArtifact, meter: Option<&maac::music::MeterMap>) -> u32 {
    let Some(meter) = meter else {
        return 0;
    };
    let output = plan.output();
    let Ok(start) = meter.q_to_bar(&output.score_start_q) else {
        return 0;
    };
    let Ok(end) = meter.q_to_bar(&output.score_end_q) else {
        return 0;
    };
    let span = end.bar.saturating_sub(start.bar);
    let bars = if end.unit.numer() > end.unit.denom() {
        span.saturating_add(1)
    } else {
        span
    };
    u32::try_from(bars.max(0)).unwrap_or(0)
}

fn bar_index_for_frame(done: u64, score_frames: u64, total_bars: u32) -> u32 {
    if total_bars == 0 || score_frames == 0 {
        return 0;
    }
    if done >= score_frames {
        return total_bars.saturating_add(1);
    }
    let idx = done
        .saturating_mul(u64::from(total_bars))
        .checked_div(score_frames)
        .unwrap_or(0)
        .min(u64::from(total_bars - 1));
    (idx as u32) + 1
}

fn emit_progress(done: u64, total: u64, phase: u32, bar_cur: u32, bar_total: u32) {
    #[cfg(target_arch = "wasm32")]
    {
        let (d, t) = if total > u64::from(u32::MAX) {
            let shift = (64 - total.leading_zeros()).saturating_sub(32);
            ((done >> shift) as u32, (total >> shift) as u32)
        } else {
            (done.min(total) as u32, total as u32)
        };
        unsafe { js_progress(d, t, phase, bar_cur, bar_total) };
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (done, total, phase, bar_cur, bar_total);
    }
}

#[no_mangle]
pub extern "C" fn init_panic_hook() {
    #[cfg(target_arch = "wasm32")]
    std::panic::set_hook(Box::new(|info| {
        let msg = info.to_string();
        let bytes = msg.as_bytes();
        unsafe { js_panic(bytes.as_ptr(), bytes.len()) };
    }));
}

#[derive(Clone, Debug, Serialize)]
pub struct PlaygroundError {
    pub ok: bool,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TemplateEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub profile: &'static str,
    pub next_command_hint: &'static str,
    pub source: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct RegionMeta {
    pub id: String,
    pub start_frame: u64,
    pub end_frame: u64,
    pub start_seconds: f64,
    pub end_seconds: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceSummary {
    pub port: String,
    pub role: &'static str,
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AnalysisSummary {
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub crest_db: Option<f64>,
    pub clipped_samples: u64,
    pub stereo_correlation: Option<f64>,
    pub band_centers_hz: Vec<f64>,
    pub bands_db: Vec<Option<f64>>,
    pub findings: Vec<Finding>,
    pub sources: Vec<SourceSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RenderMeta {
    pub ok: bool,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub frames: u64,
    pub score_frames: u64,
    pub total_frames: u64,
    pub seconds: f64,
    pub loop_wrapped: bool,
    pub notes: usize,
    pub hits: usize,
    pub regions: Vec<RegionMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis: Option<AnalysisSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MidiImportPayload {
    pub ok: bool,
    pub source: String,
    pub track_count: usize,
    pub note_count: usize,
    pub bpm: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    pub tracks: Vec<midi_import::ImportedMidiTrackSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SfxClipPayload {
    pub ok: bool,
    pub clip: SfxClipReport,
}

#[derive(Clone, Debug, Serialize)]
pub struct SfxBankClipMeta {
    pub clip: SfxClipReport,
    pub pcm_offset: usize,
    pub pcm_len: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct SfxBankPayload {
    pub ok: bool,
    pub clips: Vec<SfxBankClipMeta>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Sf2PresetListPayload {
    pub ok: bool,
    pub presets: Vec<sf2::Sf2PresetInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct InstrumentNodesPayload {
    pub ok: bool,
    pub nodes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MidiScheduleTrack {
    pub node: String,
    pub channel: u8,
    pub is_drum: bool,
    /// `[time_seconds, status, data1, data2]` sorted chronologically.
    pub events: Vec<[f64; 4]>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MidiSchedulePayload {
    pub ok: bool,
    pub sample_rate_hz: u32,
    pub loop_seconds: f64,
    pub tracks: Vec<MidiScheduleTrack>,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn hash_source(src: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    src.hash(&mut hasher);
    hasher.finish()
}

fn line_col_of(source: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(source.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for (idx, ch) in source.char_indices() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

fn error_from_diagnostics(source: &str, diags: &Diagnostics) -> PlaygroundError {
    if let Some(first) = diags.first() {
        let (line, col) = first
            .span
            .map(|span| line_col_of(source, span.start))
            .map_or((None, None), |(l, c)| (Some(l), Some(c)));
        PlaygroundError {
            ok: false,
            code: first.code.as_str().to_owned(),
            message: first.message.clone(),
            line,
            col,
        }
    } else {
        PlaygroundError {
            ok: false,
            code: "E_COMPILE".into(),
            message: "compilation failed".into(),
            line: None,
            col: None,
        }
    }
}

fn simple_error(code: impl Into<String>, message: impl Into<String>) -> PlaygroundError {
    PlaygroundError {
        ok: false,
        code: code.into(),
        message: message.into(),
        line: None,
        col: None,
    }
}

fn compile_source(
    source: &str,
) -> Result<(SourceBundle, PlanArtifact, PlanLimits), PlaygroundError> {
    let limits = wasm_plan_limits();
    let bundle = SourceBundle::new("playground.maac", source);
    let plan = compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
        .map_err(|diags| error_from_diagnostics(source, &diags))?;
    Ok((bundle, plan, limits))
}

fn render_pcm_for_plan(
    plan: &PlanArtifact,
    loop_wrap: bool,
    limits: &PlanLimits,
) -> Result<Vec<f64>, PlaygroundError> {
    let total_frames = plan.output().total_frames;
    render_pcm_for_plan_with_progress(plan, loop_wrap, limits, total_frames, 0)
}

fn render_pcm_for_plan_with_progress(
    plan: &PlanArtifact,
    loop_wrap: bool,
    limits: &PlanLimits,
    score_frames: u64,
    total_bars: u32,
) -> Result<Vec<f64>, PlaygroundError> {
    let output = plan.output();
    let ch = usize::from(output.channels);
    let total_frames = output.total_frames;
    let mut engine = dsp::DspEngine::new_artifact_with_limits(plan, limits)
        .map_err(|err| simple_error(err.code(), err.to_string()))?;

    emit_progress(
        0,
        total_frames,
        PROGRESS_PHASE_RENDER,
        bar_index_for_frame(0, score_frames, total_bars),
        total_bars,
    );

    if loop_wrap {
        let loop_frames = export::score_loop_frames_artifact(plan, limits)
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
        let loop_usize = usize::try_from(loop_frames)
            .map_err(|_| simple_error("E_RANGE", "loop frame count overflow"))?;
        let total_samples = loop_usize
            .checked_mul(ch)
            .ok_or_else(|| simple_error("E_RANGE", "loop buffer size overflow"))?;
        let mut folded = vec![0.0_f64; total_samples];
        let mut frame_idx = 0u64;
        engine
            .render(|frame| {
                let target = (frame_idx % loop_frames) as usize;
                let base = target * ch;
                for (c, &s) in frame.iter().enumerate() {
                    folded[base + c] += s;
                }
                frame_idx += 1;
                if (frame_idx & 4095) == 0 {
                    emit_progress(
                        frame_idx.min(total_frames),
                        total_frames,
                        PROGRESS_PHASE_RENDER,
                        bar_index_for_frame(frame_idx, score_frames, total_bars),
                        total_bars,
                    );
                }
                Ok(())
            })
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_RENDER,
            bar_index_for_frame(total_frames, score_frames, total_bars),
            total_bars,
        );
        Ok(folded)
    } else {
        let cap = usize::try_from(total_frames)
            .ok()
            .and_then(|f| f.checked_mul(ch))
            .ok_or_else(|| simple_error("E_RANGE", "render buffer size overflow"))?;
        let mut buf = Vec::with_capacity(cap);
        let mut frame_idx = 0u64;
        engine
            .render(|frame| {
                buf.extend_from_slice(frame);
                frame_idx += 1;
                if (frame_idx & 4095) == 0 {
                    emit_progress(
                        frame_idx.min(total_frames),
                        total_frames,
                        PROGRESS_PHASE_RENDER,
                        bar_index_for_frame(frame_idx, score_frames, total_bars),
                        total_bars,
                    );
                }
                Ok(())
            })
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_RENDER,
            bar_index_for_frame(total_frames, score_frames, total_bars),
            total_bars,
        );
        Ok(buf)
    }
}

fn pack_meta_and_pcm(meta_json: &[u8], pcm_f64: &[f64]) -> Vec<u8> {
    // Pad metadata with trailing JSON whitespace so `4 + meta_len` is always 4-byte aligned,
    // enabling direct aligned Float32Array reads on the JS side while staying valid JSON.
    let pad = (4 - (meta_json.len() & 3)) & 3;
    let padded_meta_len = meta_json.len() + pad;
    let meta_len = padded_meta_len as u32;
    let mut out = Vec::with_capacity(4 + padded_meta_len + pcm_f64.len() * 4);
    out.extend_from_slice(&meta_len.to_le_bytes());
    out.extend_from_slice(meta_json);
    out.resize(4 + padded_meta_len, b' ');
    for &sample in pcm_f64 {
        let f = if sample.is_finite() {
            sample as f32
        } else {
            0.0_f32
        };
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

const TOWN_LOOP_BASE: &str = r#"maac 1;

// "Harbor Morning" — Fast 4-bar (8.0s) seamless indie game town loop at 120 BPM (D major).
// Edit any note, chord, or tempo below and press Cmd/Ctrl + Enter to re-render locally!

project harbor_morning {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio { builtin = "std/studio/1.2.0"; }

instrument town_lead {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &lp:out;
    node amp  { type = "synth.adsr/1"; params = { attack = 12ms; decay = 260ms; sustain = 0.45; release = 220ms; }; }
    node tri  { type = "synth.triangle/1"; params = { ratio = 1; level = 0.72; }; }
    node over { type = "synth.sine/1";     params = { ratio = 2; level = 0.18; }; }
    node sum  { type = "synth.mix/1";      config = { channels = 1; }; }
    node lp   { type = "synth.onepole/1";  config = { channels = 1; clamp = true; }; params = { cutoff = 2600Hz; }; }
    connect c1 { from = &tri:out;  to = &sum:in; }
    connect c2 { from = &over:out; to = &sum:in; }
    connect c3 { from = &sum:out;  to = &lp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.42; }; }
    node pan { type = "synth.pan/1";  params = { pan = 1/6; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

node piano  { instrument = &studio.piano; config = { voices = 12; }; }
node bass   { instrument = &studio.bass;  config = { voices = 4; }; }
node drums  { instrument = &studio.drums; }
node lead   { instrument = &town_lead;    config = { voices = 6; }; }

node p_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.82; }; }
node b_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.72; }; }
node d_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.65; }; }
node mix    { type = "core.sum/1";  config = { channels = 2; }; }
node room   { type = "fx.reverb/1"; config = { channels = 2; }; params = { decay = 1.6s; mix = 0.15; }; }
node master { type = "fx.limiter/1"; config = { channels = 2; }; params = { gain = 0dB; ceiling = -1.2dB; release = 100ms; }; }

connect c_p1 { from = &piano:out;  to = &p_gain:in; }
connect c_p2 { from = &p_gain:out; to = &mix:in; }
connect c_b1 { from = &bass:out;   to = &b_gain:in; }
connect c_b2 { from = &b_gain:out; to = &mix:in; }
connect c_d1 { from = &drums:out;  to = &d_gain:in; }
connect c_d2 { from = &d_gain:out; to = &mix:in; }
connect c_l  { from = &lead:out;   to = &mix:in; }
connect c_r  { from = &mix:out;    to = &room:in; }
connect c_m  { from = &room:out;   to = &master:in; }

pattern harmony {
  length = 16q;
  chord d1 { at = 0q;  dur = 2q; pitches = [D3, F#3, A3, C#4]; velocity = 0.52; }
  chord d2 { at = 2q;  dur = 2q; pitches = [D3, F#3, A3, C#4]; velocity = 0.44; }
  chord b1 { at = 4q;  dur = 2q; pitches = [B2, D3, F#3, A3];  velocity = 0.50; }
  chord b2 { at = 6q;  dur = 2q; pitches = [B2, D3, F#3, A3];  velocity = 0.43; }
  chord g1 { at = 8q;  dur = 2q; pitches = [G2, B2, D3, F#3];  velocity = 0.52; }
  chord g2 { at = 10q; dur = 2q; pitches = [G2, B2, D3, F#3];  velocity = 0.44; }
  chord a1 { at = 12q; dur = 2q; pitches = [A2, D3, E3, G3];   velocity = 0.50; }
  chord a2 { at = 14q; dur = 2q; pitches = [A2, C#3, E3, G3];  velocity = 0.48; }
}

pattern bassline {
  length = 16q;
  note n1 { at = 0q;  dur = 2q; pitch = D2; velocity = 0.65; }
  note n2 { at = 2q;  dur = 2q; pitch = A1; velocity = 0.56; }
  note n3 { at = 4q;  dur = 2q; pitch = B1; velocity = 0.62; }
  note n4 { at = 6q;  dur = 2q; pitch = F#2; velocity = 0.54; }
  note n5 { at = 8q;  dur = 2q; pitch = G1; velocity = 0.66; }
  note n6 { at = 10q; dur = 2q; pitch = D2; velocity = 0.56; }
  note n7 { at = 12q; dur = 2q; pitch = A1; velocity = 0.64; }
  note n8 { at = 14q; dur = 2q; pitch = E2; velocity = 0.58; }
}

pattern melody {
  length = 16q;
  note m1  { at = 0q;    dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m2  { at = 1q;    dur = 1/2q; pitch = A4;  velocity = 0.76; }
  note m3  { at = 3/2q;  dur = 1q;   pitch = B4;  velocity = 0.78; }
  note m4  { at = 5/2q;  dur = 3/2q; pitch = A4;  velocity = 0.70; }
  note m5  { at = 4q;    dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m6  { at = 5q;    dur = 1/2q; pitch = E4;  velocity = 0.68; }
  note m7  { at = 11/2q; dur = 5/2q; pitch = D4;  velocity = 0.74; }
  note m8  { at = 8q;    dur = 1q;   pitch = B4;  velocity = 0.76; }
  note m9  { at = 9q;    dur = 1/2q; pitch = D5;  velocity = 0.80; }
  note m10 { at = 19/2q; dur = 1q;   pitch = C#5; velocity = 0.76; }
  note m11 { at = 21/2q; dur = 3/2q; pitch = A4;  velocity = 0.72; }
  note m12 { at = 12q;   dur = 1q;   pitch = G4;  velocity = 0.70; }
  note m13 { at = 13q;   dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m14 { at = 14q;   dur = 2q;   pitch = E4;  velocity = 0.74; }
}

pattern groove {
  length = 4q;
  hit k1 { at = 0q;    key = "kick";  velocity = 0.68; }
  hit h1 { at = 1/2q;  key = "hat";   velocity = 0.34; }
  hit s1 { at = 1q;    key = "snare"; velocity = 0.56; }
  hit h2 { at = 3/2q;  key = "hat";   velocity = 0.32; }
  hit k2 { at = 2q;    key = "kick";  velocity = 0.62; }
  hit k3 { at = 5/2q;  key = "kick";  velocity = 0.48; }
  hit s2 { at = 3q;    key = "snare"; velocity = 0.58; }
  hit h3 { at = 7/2q;  key = "hat";   velocity = 0.36; }
}

track t_piano { target = &piano:events; }
track t_bass  { target = &bass:events; }
track t_lead  { target = &lead:events; }
track t_drums { target = &drums:events; }

place p_harm  { pattern = &harmony;  track = &t_piano; at = 0q; count = 1; }
place p_bass  { pattern = &bassline; track = &t_bass;  at = 0q; count = 1; }
place p_lead  { pattern = &melody;   track = &t_lead;  at = 0q; count = 1; }
place p_drums { pattern = &groove;   track = &t_drums; at = 0q; count = 4; }
"#;

const TOWN_LOOP_HOLIDAY: &str = r#"maac 1;

// "Harbor Morning (Holiday Diff)" — Same 4-bar town loop + additive celesta & sleigh bells!
// Zero regeneration, zero drift: the base melody, harmony, bass, and drums stay byte-identical.

project harbor_morning_holiday {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio { builtin = "std/studio/1.2.0"; }

instrument town_lead {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &lp:out;
    node amp  { type = "synth.adsr/1"; params = { attack = 12ms; decay = 260ms; sustain = 0.45; release = 220ms; }; }
    node tri  { type = "synth.triangle/1"; params = { ratio = 1; level = 0.72; }; }
    node over { type = "synth.sine/1";     params = { ratio = 2; level = 0.18; }; }
    node sum  { type = "synth.mix/1";      config = { channels = 1; }; }
    node lp   { type = "synth.onepole/1";  config = { channels = 1; clamp = true; }; params = { cutoff = 2600Hz; }; }
    connect c1 { from = &tri:out;  to = &sum:in; }
    connect c2 { from = &over:out; to = &sum:in; }
    connect c3 { from = &sum:out;  to = &lp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.42; }; }
    node pan { type = "synth.pan/1";  params = { pan = 1/6; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

// + Holiday Layer 1: Sparkling Celesta Bell
instrument winter_celesta {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &sum:out;
    node amp { type = "synth.adsr/1"; params = { attack = 3ms; decay = 480ms; sustain = 0; release = 240ms; }; }
    node f1  { type = "synth.sine/1"; params = { ratio = 1; level = 0.76; }; }
    node f2  { type = "synth.sine/1"; params = { ratio = 2; level = 0.24; }; }
    node sum { type = "synth.mix/1";  config = { channels = 1; }; }
    connect c1 { from = &f1:out; to = &sum:in; }
    connect c2 { from = &f2:out; to = &sum:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.30; }; }
    node pan { type = "synth.pan/1";  params = { pan = -1/3; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

// + Holiday Layer 2: Airy Sleigh Bells
instrument sleigh_shaker {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &bp:out;
    node amp   { type = "synth.adsr/1"; params = { attack = 4ms; decay = 95ms; sustain = 0; release = 65ms; }; }
    node burst { type = "synth.noise/1"; config = { seed = 41; per_note = true; }; params = { level = 0.45; }; }
    node hp    { type = "synth.highpass/1"; config = { channels = 1; clamp = true; }; params = { cutoff = 6000Hz; }; }
    node bp    { type = "synth.svf/1"; config = { channels = 1; mode = bandpass; clamp = true; }; params = { cutoff = 9000Hz; q = 1.25; }; }
    connect c1 { from = &burst:out; to = &hp:in; }
    connect c2 { from = &hp:out;    to = &bp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.22; }; }
    node pan { type = "synth.pan/1";  params = { pan = 1/3; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

node piano   { instrument = &studio.piano; config = { voices = 12; }; }
node bass    { instrument = &studio.bass;  config = { voices = 4; }; }
node drums   { instrument = &studio.drums; }
node lead    { instrument = &town_lead;    config = { voices = 6; }; }
node celesta { instrument = &winter_celesta; config = { voices = 8; }; }
node sleigh  { instrument = &sleigh_shaker;  config = { voices = 6; }; }

node p_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.82; }; }
node b_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.72; }; }
node d_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.65; }; }
node mix    { type = "core.sum/1";  config = { channels = 2; }; }
node room   { type = "fx.reverb/1"; config = { channels = 2; }; params = { decay = 1.9s; mix = 0.18; }; }
node master { type = "fx.limiter/1"; config = { channels = 2; }; params = { gain = 0dB; ceiling = -1.2dB; release = 100ms; }; }

connect c_p1 { from = &piano:out;   to = &p_gain:in; }
connect c_p2 { from = &p_gain:out;  to = &mix:in; }
connect c_b1 { from = &bass:out;    to = &b_gain:in; }
connect c_b2 { from = &b_gain:out;  to = &mix:in; }
connect c_d1 { from = &drums:out;   to = &d_gain:in; }
connect c_d2 { from = &d_gain:out;  to = &mix:in; }
connect c_l  { from = &lead:out;    to = &mix:in; }
connect c_ce { from = &celesta:out; to = &mix:in; }
connect c_sl { from = &sleigh:out;  to = &mix:in; }
connect c_r  { from = &mix:out;     to = &room:in; }
connect c_m  { from = &room:out;    to = &master:in; }

pattern harmony {
  length = 16q;
  chord d1 { at = 0q;  dur = 2q; pitches = [D3, F#3, A3, C#4]; velocity = 0.52; }
  chord d2 { at = 2q;  dur = 2q; pitches = [D3, F#3, A3, C#4]; velocity = 0.44; }
  chord b1 { at = 4q;  dur = 2q; pitches = [B2, D3, F#3, A3];  velocity = 0.50; }
  chord b2 { at = 6q;  dur = 2q; pitches = [B2, D3, F#3, A3];  velocity = 0.43; }
  chord g1 { at = 8q;  dur = 2q; pitches = [G2, B2, D3, F#3];  velocity = 0.52; }
  chord g2 { at = 10q; dur = 2q; pitches = [G2, B2, D3, F#3];  velocity = 0.44; }
  chord a1 { at = 12q; dur = 2q; pitches = [A2, D3, E3, G3];   velocity = 0.50; }
  chord a2 { at = 14q; dur = 2q; pitches = [A2, C#3, E3, G3];  velocity = 0.48; }
}

pattern bassline {
  length = 16q;
  note n1 { at = 0q;  dur = 2q; pitch = D2; velocity = 0.65; }
  note n2 { at = 2q;  dur = 2q; pitch = A1; velocity = 0.56; }
  note n3 { at = 4q;  dur = 2q; pitch = B1; velocity = 0.62; }
  note n4 { at = 6q;  dur = 2q; pitch = F#2; velocity = 0.54; }
  note n5 { at = 8q;  dur = 2q; pitch = G1; velocity = 0.66; }
  note n6 { at = 10q; dur = 2q; pitch = D2; velocity = 0.56; }
  note n7 { at = 12q; dur = 2q; pitch = A1; velocity = 0.64; }
  note n8 { at = 14q; dur = 2q; pitch = E2; velocity = 0.58; }
}

pattern melody {
  length = 16q;
  note m1  { at = 0q;    dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m2  { at = 1q;    dur = 1/2q; pitch = A4;  velocity = 0.76; }
  note m3  { at = 3/2q;  dur = 1q;   pitch = B4;  velocity = 0.78; }
  note m4  { at = 5/2q;  dur = 3/2q; pitch = A4;  velocity = 0.70; }
  note m5  { at = 4q;    dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m6  { at = 5q;    dur = 1/2q; pitch = E4;  velocity = 0.68; }
  note m7  { at = 11/2q; dur = 5/2q; pitch = D4;  velocity = 0.74; }
  note m8  { at = 8q;    dur = 1q;   pitch = B4;  velocity = 0.76; }
  note m9  { at = 9q;    dur = 1/2q; pitch = D5;  velocity = 0.80; }
  note m10 { at = 19/2q; dur = 1q;   pitch = C#5; velocity = 0.76; }
  note m11 { at = 21/2q; dur = 3/2q; pitch = A4;  velocity = 0.72; }
  note m12 { at = 12q;   dur = 1q;   pitch = G4;  velocity = 0.70; }
  note m13 { at = 13q;   dur = 1q;   pitch = F#4; velocity = 0.72; }
  note m14 { at = 14q;   dur = 2q;   pitch = E4;  velocity = 0.74; }
}

pattern groove {
  length = 4q;
  hit k1 { at = 0q;    key = "kick";  velocity = 0.68; }
  hit h1 { at = 1/2q;  key = "hat";   velocity = 0.34; }
  hit s1 { at = 1q;    key = "snare"; velocity = 0.56; }
  hit h2 { at = 3/2q;  key = "hat";   velocity = 0.32; }
  hit k2 { at = 2q;    key = "kick";  velocity = 0.62; }
  hit k3 { at = 5/2q;  key = "kick";  velocity = 0.48; }
  hit s2 { at = 3q;    key = "snare"; velocity = 0.58; }
  hit h3 { at = 7/2q;  key = "hat";   velocity = 0.36; }
}

pattern holiday_sparkle {
  length = 16q;
  note c1  { at = 0q;    dur = 1/2q; pitch = A5;  velocity = 0.62; }
  note c2  { at = 1/2q;  dur = 1/2q; pitch = F#5; velocity = 0.52; }
  note c3  { at = 2q;    dur = 1/2q; pitch = D6;  velocity = 0.66; }
  note c4  { at = 5/2q;  dur = 1/2q; pitch = A5;  velocity = 0.54; }
  note c5  { at = 4q;    dur = 1/2q; pitch = B5;  velocity = 0.60; }
  note c6  { at = 9/2q;  dur = 1/2q; pitch = F#5; velocity = 0.50; }
  note c7  { at = 6q;    dur = 1/2q; pitch = A5;  velocity = 0.62; }
  note c8  { at = 13/2q; dur = 1/2q; pitch = F#5; velocity = 0.50; }
  note c9  { at = 8q;    dur = 1/2q; pitch = D6;  velocity = 0.66; }
  note c10 { at = 17/2q; dur = 1/2q; pitch = B5;  velocity = 0.54; }
  note c11 { at = 10q;   dur = 1/2q; pitch = F#5; velocity = 0.58; }
  note c12 { at = 21/2q; dur = 1/2q; pitch = B5;  velocity = 0.52; }
  note c13 { at = 12q;   dur = 1/2q; pitch = E6;  velocity = 0.68; }
  note c14 { at = 13q;   dur = 1/2q; pitch = C#6; velocity = 0.62; }
  note c15 { at = 14q;   dur = 1q;   pitch = A5;  velocity = 0.64; }
}

pattern sleigh_pulse {
  length = 2q;
  note s1 { at = 0q;    dur = 1/4q; pitch = C6; velocity = 0.72; }
  note s2 { at = 1/2q;  dur = 1/4q; pitch = C6; velocity = 0.44; }
  note s3 { at = 1q;    dur = 1/4q; pitch = C6; velocity = 0.64; }
  note s4 { at = 3/2q;  dur = 1/4q; pitch = C6; velocity = 0.48; }
}

track t_piano   { target = &piano:events; }
track t_bass    { target = &bass:events; }
track t_lead    { target = &lead:events; }
track t_drums   { target = &drums:events; }
track t_celesta { target = &celesta:events; }
track t_sleigh  { target = &sleigh:events; }

place p_harm    { pattern = &harmony;         track = &t_piano;   at = 0q; count = 1; }
place p_bass    { pattern = &bassline;        track = &t_bass;    at = 0q; count = 1; }
place p_lead    { pattern = &melody;          track = &t_lead;    at = 0q; count = 1; }
place p_drums   { pattern = &groove;          track = &t_drums;   at = 0q; count = 4; }
place p_celesta { pattern = &holiday_sparkle; track = &t_celesta; at = 0q; count = 1; }
place p_sleigh  { pattern = &sleigh_pulse;    track = &t_sleigh;  at = 0q; count = 8; }
"#;

const LOFI_CAFE_LOOP: &str = r#"maac 1;

// "Midnight Rain Lo-Fi" — 4-bar (10.67s) swung lo-fi hip-hop game menu loop at 90 BPM.
// Uses std/studio/1.2.0 (electric_piano, bass, drums, snare, pad), std/acoustic/1.0.0
// (nylon_guitar), 2/3 triplet swing groove, warm high-shelf EQ, and soft rain-vinyl texture.

project midnight_rain_lofi {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 90bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio   { builtin = "std/studio/1.2.0"; }
import acoustic { builtin = "std/acoustic/1.0.0"; }

groove lazy { grid = 1/2q; ratio = 2/3; }

// Subtle warm rain-on-window texture bed (kept gentle under the Rhodes & guitar)
instrument rain_texture {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &lp:out;
    node amp { type = "synth.adsr/1"; params = { attack = 120ms; sustain = 1; release = 200ms; }; }
    node n   { type = "synth.noise/1"; config = { seed = 1994; }; params = { level = 0.045; }; }
    node hp  { type = "synth.highpass/1"; config = { channels = 1; clamp = true; }; params = { cutoff = 900Hz; }; }
    node lp  { type = "synth.onepole/1";  config = { channels = 1; clamp = true; }; params = { cutoff = 3800Hz; }; }
    connect c1 { from = &n:out;  to = &hp:in; }
    connect c2 { from = &hp:out; to = &lp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node pan { type = "synth.pan/1"; params = { pan = 0; }; }
    connect c1 { from = &input:out; to = &pan:in; }
  }
}

node keys {
  instrument = &studio.electric_piano; config = { voices = 16; };
  params = { level = 0.16; release = 580ms; pan = -0.18; };
}
node bass {
  instrument = &studio.bass; config = { voices = 4; };
  params = { level = 0.62; release = 150ms; };
}
node drums {
  instrument = &studio.drums;
  params = { kick_level = 0.27; hat_level = 1.65; hat_pan = 0.32; hat_brightness = 6500Hz; };
}
node snare {
  instrument = &studio.snare; config = { voices = 4; };
  params = { level = 0.56; pan = 0.06; brightness = 5200Hz; };
}
node guitar {
  instrument = &acoustic.nylon_guitar; config = { voices = 6; };
  params = { level = 0.72; brightness = 3400Hz; release = 400ms; pan = 0.24; };
}
node rain { instrument = &rain_texture; config = { voices = 2; }; }

node bus        { type = "core.sum/1"; config = { channels = 2; }; }
node send       { type = "core.sum/1"; config = { channels = 2; }; }
node room       { type = "fx.reverb/1"; config = { channels = 2; predelay = 20ms; damping = 0.62; }; params = { mix = 1; decay = 2.0s; }; }
node send_level { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.28; }; }
node warmth     { type = "fx.eq/1"; config = { channels = 2; mode = high_shelf; }; params = { frequency = 4800Hz; gain = -5.5dB; }; }
node glue       { type = "fx.compressor/1"; config = { channels = 2; }; params = { threshold = -24dB; ratio = 3; knee = 6dB; attack = 20ms; release = 200ms; makeup = 3.5dB; }; }
node master     { type = "fx.limiter/1"; config = { channels = 2; }; params = { gain = 8.5dB; ceiling = -1.2dB; release = 140ms; }; }

connect c_k  { from = &keys:out;       to = &bus:in; }
connect c_b  { from = &bass:out;       to = &bus:in; }
connect c_d  { from = &drums:out;      to = &bus:in; }
connect c_sn { from = &snare:out;      to = &bus:in; }
connect c_g  { from = &guitar:out;     to = &bus:in; }
connect c_rn { from = &rain:out;       to = &bus:in; }
connect s_k  { from = &keys:out;       to = &send:in; }
connect s_g  { from = &guitar:out;     to = &send:in; }
connect s_sn { from = &snare:out;      to = &send:in; }
connect s_r  { from = &send:out;       to = &room:in; }
connect r_l  { from = &room:out;       to = &send_level:in; }
connect r_b  { from = &send_level:out; to = &bus:in; }
connect b_w  { from = &bus:out;        to = &warmth:in; }
connect w_gl { from = &warmth:out;     to = &glue:in; }
connect gl_m { from = &glue:out;       to = &master:in; }

// Lush Fmaj9 -> Em7 -> Dm9 -> Cmaj9 comping with pushed off-beat chords
pattern ep_chords {
  length = 16q;
  chord f1 { at = 0q;    dur = 13/10q; pitches = [A3, C4, E4, G4]; velocity = [0.52, 0.46, 0.46, 0.42]; }
  chord f2 { at = 5/2q;  dur = 13/10q; pitches = [A3, C4, E4, G4]; velocity = [0.42, 0.37, 0.37, 0.34]; }
  chord e1 { at = 4q;    dur = 13/10q; pitches = [G3, B3, D4, E4]; velocity = [0.52, 0.46, 0.46, 0.42]; }
  chord e2 { at = 13/2q; dur = 13/10q; pitches = [G3, B3, D4, E4]; velocity = [0.42, 0.37, 0.37, 0.34]; }
  chord d1 { at = 8q;    dur = 13/10q; pitches = [F3, A3, C4, E4]; velocity = [0.52, 0.46, 0.46, 0.42]; }
  chord d2 { at = 21/2q; dur = 13/10q; pitches = [F3, A3, C4, E4]; velocity = [0.42, 0.37, 0.37, 0.34]; }
  chord c1 { at = 12q;   dur = 13/10q; pitches = [E3, G3, B3, D4]; velocity = [0.52, 0.46, 0.46, 0.42]; }
  chord c2 { at = 29/2q; dur = 13/10q; pitches = [E3, G3, B3, D4]; velocity = [0.42, 0.37, 0.37, 0.34]; }
}

pattern lofi_bass {
  length = 16q;
  note f1 { at = 0q;    dur = 19/16q; pitch = F2; velocity = 0.64; }
  note f2 { at = 5/2q;  dur = 3/4q;   pitch = C3; velocity = 0.48; }
  note f3 { at = 7/2q;  dur = 1/2q;   pitch = F2; velocity = 0.40; }
  note e1 { at = 4q;    dur = 19/16q; pitch = E2; velocity = 0.62; }
  note e2 { at = 13/2q; dur = 3/4q;   pitch = B2; velocity = 0.46; }
  note e3 { at = 15/2q; dur = 1/2q;   pitch = E2; velocity = 0.40; }
  note d1 { at = 8q;    dur = 19/16q; pitch = D2; velocity = 0.64; }
  note d2 { at = 21/2q; dur = 3/4q;   pitch = A2; velocity = 0.48; }
  note d3 { at = 23/2q; dur = 1/2q;   pitch = D2; velocity = 0.40; }
  note c1 { at = 12q;   dur = 19/16q; pitch = C2; velocity = 0.62; }
  note c2 { at = 29/2q; dur = 3/4q;   pitch = G2; velocity = 0.46; }
  note c3 { at = 31/2q; dur = 1/2q;   pitch = E2; velocity = 0.42; }
}

pattern lofi_beat {
  length = 4q;
  hit k1 { at = 0q;   key = "kick"; velocity = 0.85; }
  hit k2 { at = 7/4q; key = "kick"; velocity = 0.50; }
  hit k3 { at = 5/2q; key = "kick"; velocity = 0.72; }
  hit h1 { at = 0q;   key = "hat";  velocity = 0.50; }
  hit h2 { at = 1/2q; key = "hat";  velocity = 0.30; }
  hit h3 { at = 1q;   key = "hat";  velocity = 0.46; }
  hit h4 { at = 3/2q; key = "hat";  velocity = 0.30; }
  hit h5 { at = 2q;   key = "hat";  velocity = 0.50; }
  hit h6 { at = 5/2q; key = "hat";  velocity = 0.30; }
  hit h7 { at = 3q;   key = "hat";  velocity = 0.46; }
  hit h8 { at = 7/2q; key = "hat";  velocity = 0.34; }
}

pattern lofi_snare {
  length = 4q;
  note s1 { at = 1q; dur = 3/20q; pitch = C2; velocity = 0.70; }
  note s2 { at = 3q; dur = 3/20q; pitch = C2; velocity = 0.74; }
}

pattern nylon_lead {
  length = 16q;
  note n1 { at = 0q;    dur = 11/8q; pitch = C6; velocity = 0.78; }
  note n2 { at = 2q;    dur = 11/8q; pitch = A5; velocity = 0.70; }
  note n3 { at = 4q;    dur = 11/8q; pitch = B5; velocity = 0.75; }
  note n4 { at = 6q;    dur = 11/8q; pitch = G5; velocity = 0.68; }
  note n5 { at = 8q;    dur = 11/8q; pitch = A5; velocity = 0.75; }
  note n6 { at = 10q;   dur = 1q;    pitch = F5; velocity = 0.68; }
  note n7 { at = 11q;   dur = 1q;    pitch = E5; velocity = 0.66; }
  note n8 { at = 12q;   dur = 3q;    pitch = G5; velocity = 0.72; }
}

pattern rain_bed {
  length = 16q;
  note r1 { at = 0q; dur = 16q; pitch = C4; velocity = 0.7; }
}

track t_keys   { target = &keys:events; }
track t_bass   { target = &bass:events; }
track t_drums  { target = &drums:events; }
track t_snare  { target = &snare:events; }
track t_guitar { target = &guitar:events; }
track t_rain   { target = &rain:events; }

place p_keys   { pattern = &ep_chords;  track = &t_keys;   at = 0q; groove = &lazy; }
place p_bass   { pattern = &lofi_bass;  track = &t_bass;   at = 0q; groove = &lazy; }
place p_drums  { pattern = &lofi_beat;  track = &t_drums;  at = 0q; count = 4; groove = &lazy; }
place p_snare  { pattern = &lofi_snare; track = &t_snare;  at = 0q; count = 4; }
place p_guitar { pattern = &nylon_lead; track = &t_guitar; at = 0q; groove = &lazy; }
place p_rain   { pattern = &rain_bed;   track = &t_rain;   at = 0q; }
"#;

const CYBER_SYNTH_LOOP: &str = r#"maac 1;

// "Hyperdrive Pier" — 4-bar (7.50s) modern synthwave / cyber-boss action loop at 128 BPM (F minor).
// Features a 7-voice detuned stereo supersaw, rolling 16th saw bass, kick-keyed sidechain
// compression pump, sparkling pluck arpeggio, and punchy modern electronic drums.

project hyperdrive_pier {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 128bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio { builtin = "std/studio/1.2.0"; }

harmony prog { length = 16q; chords = [(0q, "Fm"), (4q, "Db"), (8q, "Ab"), (12q, "Eb")]; }

// Punchy pitch-drop electronic kick (also keys the sidechain pump compressor)
instrument kick_drum {
  channels = 2;
  voice voice {
    channels = 1;
    amplitude = &amp;
    output = &punch:out;
    node amp { type = "synth.adsr/1"; params = { attack = 0.5ms; decay = 380ms; sustain = 0; release = 100ms; curve = 4; }; }
    node body { type = "synth.sine/1"; }
    node drop_env { type = "synth.adsr/1"; params = { decay = 52ms; sustain = 0; curve = 5; }; }
    modulate pitch_drop { from = &drop_env:out; to = &body.params.frequency; depth = 175Hz; }
    node noise { type = "synth.noise/1"; config = { seed = 17; per_note = true; }; params = { level = 0; }; }
    node click_env { type = "synth.adsr/1"; params = { decay = 6ms; sustain = 0; curve = 4; }; }
    modulate click_shape { from = &click_env:out; to = &noise.params.level; depth = 0.35; }
    node click_bp { type = "synth.svf/1"; config = { channels = 1; mode = bandpass; }; params = { cutoff = 3800Hz; q = 0.8; }; }
    connect n_bp { from = &noise:out; to = &click_bp:in; }
    node mix { type = "synth.mix/1"; config = { channels = 1; }; }
    connect b_m { from = &body:out;     to = &mix:in; }
    connect c_m { from = &click_bp:out; to = &mix:in; }
    node punch { type = "synth.drive/1"; config = { channels = 1; }; params = { drive = 2; level = 0.78; }; }
    connect m_p { from = &mix:out; to = &punch:in; }
  }
  shared stage {
    channels = 2;
    output = &stereo:out;
    node dc     { type = "synth.highpass/1"; config = { channels = 1; }; params = { cutoff = 25Hz; }; }
    node gain   { type = "synth.gain/1";     config = { channels = 1; }; params = { level = 0.72; }; }
    node stereo { type = "synth.pan/1";      params = { pan = 0; }; }
    connect c1 { from = &input:out; to = &dc:in; }
    connect c2 { from = &dc:out;    to = &gain:in; }
    connect c3 { from = &gain:out;  to = &stereo:in; }
  }
}

// Rolling sub + detuned saw bass with snappy low-pass envelope
instrument saw_bass {
  channels = 2;
  voice voice {
    channels = 1;
    amplitude = &amp;
    output = &grit:out;
    node amp   { type = "synth.adsr/1"; params = { attack = 2ms; sustain = 1; release = 55ms; }; }
    node sub   { type = "synth.sine/1"; params = { level = 0.78; }; }
    node saw_a { type = "synth.saw/1";  params = { level = 0.36; }; }
    node saw_b { type = "synth.saw/1";  params = { ratio = 1.004; level = 0.36; phase = 1/2; }; }
    node mix   { type = "synth.mix/1";  config = { channels = 1; }; }
    connect c1 { from = &sub:out;   to = &mix:in; }
    connect c2 { from = &saw_a:out; to = &mix:in; }
    connect c3 { from = &saw_b:out; to = &mix:in; }
    node env  { type = "synth.adsr/1"; params = { decay = 150ms; sustain = 0; curve = 4; }; }
    node tone { type = "synth.svf/1";  config = { channels = 1; mode = lowpass; }; params = { cutoff = 200Hz; ratio = 3; q = 1.2; }; }
    modulate open { from = &env:out; to = &tone.params.cutoff; depth = 1500Hz; }
    connect c4 { from = &mix:out;  to = &tone:in; }
    node grit { type = "synth.drive/1"; config = { channels = 1; }; params = { drive = 1.5; level = 0.68; }; }
    connect c5 { from = &tone:out; to = &grit:in; }
  }
  shared stage {
    channels = 2;
    output = &stereo:out;
    node dc     { type = "synth.highpass/1"; config = { channels = 1; }; params = { cutoff = 28Hz; }; }
    node gain   { type = "synth.gain/1";     config = { channels = 1; }; params = { level = 0.44; }; }
    node stereo { type = "synth.pan/1";      params = { pan = 0; }; }
    connect c1 { from = &input:out; to = &dc:in; }
    connect c2 { from = &dc:out;    to = &gain:in; }
    connect c3 { from = &gain:out;  to = &stereo:in; }
  }
}

// Wide 5-voice stereo detuned supersaw pad/chords
instrument supersaw {
  channels = 2;
  voice voice {
    channels = 2;
    amplitude = &amp;
    output = &tone:out;
    node amp { type = "synth.adsr/1"; params = { attack = 5ms; decay = 500ms; sustain = 4/5; release = 260ms; curve = 3; }; }
    node c0 { type = "synth.saw/1"; params = { level = 1/4; }; }
    node l1 { type = "synth.saw/1"; params = { ratio = 0.9942; level = 1/4; phase = 0.13; }; }
    node r1 { type = "synth.saw/1"; params = { ratio = 1.0058; level = 1/4; phase = 0.71; }; }
    node l2 { type = "synth.saw/1"; params = { ratio = 0.9885; level = 1/5; phase = 0.37; }; }
    node r2 { type = "synth.saw/1"; params = { ratio = 1.0116; level = 1/5; phase = 0.53; }; }
    node left  { type = "synth.mix/1"; config = { channels = 1; }; }
    node right { type = "synth.mix/1"; config = { channels = 1; }; }
    connect cl1 { from = &l1:out; to = &left:in; }
    connect cl2 { from = &l2:out; to = &left:in; }
    connect cr1 { from = &r1:out; to = &right:in; }
    connect cr2 { from = &r2:out; to = &right:in; }
    node pl { type = "synth.pan/1"; params = { pan = -0.75; }; }
    node pr { type = "synth.pan/1"; params = { pan = 0.75; }; }
    node pc { type = "synth.pan/1"; params = { pan = 0; }; }
    connect cpl { from = &left:out;  to = &pl:in; }
    connect cpr { from = &right:out; to = &pr:in; }
    connect cpc { from = &c0:out;    to = &pc:in; }
    node spread { type = "synth.mix/1"; config = { channels = 2; }; }
    connect sl { from = &pl:out; to = &spread:in; }
    connect sr { from = &pr:out; to = &spread:in; }
    connect sc { from = &pc:out; to = &spread:in; }
    node env  { type = "synth.adsr/1"; params = { decay = 220ms; sustain = 0; curve = 4; }; }
    node tone { type = "synth.svf/1";  config = { channels = 2; mode = lowpass; }; params = { cutoff = 4200Hz; q = 0.9; }; }
    modulate open { from = &env:out; to = &tone.params.cutoff; depth = 2400Hz; }
    connect st { from = &spread:out; to = &tone:in; }
  }
  shared stage {
    channels = 2;
    output = &gain:out;
    node hp   { type = "synth.highpass/1"; config = { channels = 2; }; params = { cutoff = 180Hz; }; }
    node gain { type = "synth.gain/1";     config = { channels = 2; }; params = { level = 0.24; }; }
    connect c1 { from = &input:out; to = &hp:in; }
    connect c2 { from = &hp:out;    to = &gain:in; }
  }
}

// Sparkling saw + octave-square synth pluck lead/arp
instrument synth_pluck {
  channels = 2;
  voice voice {
    channels = 1;
    amplitude = &amp;
    output = &tone:out;
    node amp { type = "synth.adsr/1"; params = { attack = 1ms; decay = 240ms; sustain = 0.12; release = 140ms; curve = 4; }; }
    node saw { type = "synth.saw/1";    params = { level = 0.55; }; }
    node sq  { type = "synth.square/1"; params = { ratio = 2; level = 0.22; phase = 1/4; }; }
    node mix { type = "synth.mix/1";    config = { channels = 1; }; }
    connect c1 { from = &saw:out; to = &mix:in; }
    connect c2 { from = &sq:out;  to = &mix:in; }
    node env  { type = "synth.adsr/1"; params = { decay = 180ms; sustain = 0; curve = 4; }; }
    node tone { type = "synth.svf/1";  config = { channels = 1; mode = lowpass; }; params = { cutoff = 900Hz; q = 1.4; }; }
    modulate open { from = &env:out; to = &tone.params.cutoff; depth = 5200Hz; }
    connect c3 { from = &mix:out; to = &tone:in; }
  }
  shared stage {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.34; }; }
    node pan { type = "synth.pan/1";  params = { pan = 0.18; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

node kick   { instrument = &kick_drum;   config = { voices = 4; }; }
node drums  { instrument = &studio.drums; params = { open_hat_pan = 0.24; hat_pan = -0.18; }; }
node bass   { instrument = &saw_bass;    config = { voices = 4; }; }
node chords { instrument = &supersaw;    config = { voices = 16; }; }
node lead   { instrument = &synth_pluck; config = { voices = 8; }; }

// Kick-keyed external sidechain compressor for classic synthwave beat pump!
node music  { type = "core.sum/1"; config = { channels = 2; }; }
node pump   {
  type = "fx.compressor/1";
  config = { channels = 2; detector = external; sidechain_channels = 2; };
  params = { threshold = -30dB; ratio = 8; knee = 6dB; attack = 1ms; release = 210ms; makeup = 0dB; };
}
node verb   { type = "fx.reverb/1"; config = { channels = 2; predelay = 25ms; damping = 0.4; }; params = { mix = 0.22; decay = 2.4s; }; }
node bus    { type = "core.sum/1";  config = { channels = 2; }; }
node master { type = "fx.limiter/1"; config = { channels = 2; }; params = { gain = 6.5dB; ceiling = -1.2dB; release = 120ms; }; }

connect c_bm  { from = &bass:out;   to = &music:in; }
connect c_cm  { from = &chords:out; to = &music:in; }
connect c_lm  { from = &lead:out;   to = &music:in; }
connect c_mv  { from = &music:out;  to = &verb:in; }
connect c_vp  { from = &verb:out;   to = &pump:in; }
connect c_sc  { from = &kick:out;   to = &pump:sidechain; }
connect c_kb  { from = &kick:out;   to = &bus:in; }
connect c_db  { from = &drums:out;  to = &bus:in; }
connect c_pb  { from = &pump:out;   to = &bus:in; }
connect c_bm2 { from = &bus:out;    to = &master:in; }

voicing bs_fm { pitches = [F1, F2]; }
voicing bs_db { pitches = [Db2, Db3]; }
voicing bs_ab { pitches = [Ab1, Ab2]; }
voicing bs_eb { pitches = [Eb2, Eb3]; }
voicings bass_voicings { chords = [("Fm", &bs_fm), ("Db", &bs_db), ("Ab", &bs_ab), ("Eb", &bs_eb)]; }

voicing ch_fm { pitches = [F3, Ab3, C4, F4]; }
voicing ch_db { pitches = [F3, Ab3, Db4, F4]; }
voicing ch_ab { pitches = [Eb3, Ab3, C4, Eb4]; }
voicing ch_eb { pitches = [Eb3, G3, Bb3, Eb4]; }
voicings chord_voicings { chords = [("Fm", &ch_fm), ("Db", &ch_db), ("Ab", &ch_ab), ("Eb", &ch_eb)]; }

pattern kick4 {
  length = 4q;
  note k1 { at = 0q; dur = 1/2q; pitch = F1; velocity = 0.90; }
  note k2 { at = 1q; dur = 1/2q; pitch = F1; velocity = 0.86; }
  note k3 { at = 2q; dur = 1/2q; pitch = F1; velocity = 0.90; }
  note k4 { at = 3q; dur = 1/2q; pitch = F1; velocity = 0.86; }
}

pattern kit_drop {
  length = 4q;
  hit c1 { at = 1q;   key = "clap";     velocity = 0.82; }
  hit c2 { at = 3q;   key = "clap";     velocity = 0.86; }
  hit o1 { at = 1/2q; key = "open_hat"; velocity = 0.48; }
  hit o2 { at = 3/2q; key = "open_hat"; velocity = 0.44; }
  hit o3 { at = 5/2q; key = "open_hat"; velocity = 0.48; }
  hit o4 { at = 7/2q; key = "open_hat"; velocity = 0.44; }
  hit h1 { at = 1/4q; key = "hat";      velocity = 0.34; }
  hit h2 { at = 5/4q; key = "hat";      velocity = 0.34; }
  hit h3 { at = 9/4q; key = "hat";      velocity = 0.34; }
  hit h4 { at = 13/4q; key = "hat";     velocity = 0.34; }
}

pattern bs_roll {
  length = 4q;
  chord a1 { at = 1/4q;  dur = 3/16q; bottom = 1; velocity = 0.62; }
  chord a2 { at = 1/2q;  dur = 3/16q; bottom = 1; velocity = 0.86; }
  chord a3 { at = 3/4q;  dur = 3/16q; top = 1;    velocity = 0.68; }
  chord b1 { at = 5/4q;  dur = 3/16q; bottom = 1; velocity = 0.62; }
  chord b2 { at = 3/2q;  dur = 3/16q; bottom = 1; velocity = 0.84; }
  chord b3 { at = 7/4q;  dur = 3/16q; top = 1;    velocity = 0.66; }
  chord c1 { at = 9/4q;  dur = 3/16q; bottom = 1; velocity = 0.62; }
  chord c2 { at = 5/2q;  dur = 3/16q; bottom = 1; velocity = 0.86; }
  chord c3 { at = 11/4q; dur = 3/16q; top = 1;    velocity = 0.68; }
  chord d1 { at = 13/4q; dur = 3/16q; bottom = 1; velocity = 0.62; }
  chord d2 { at = 7/2q;  dur = 3/16q; bottom = 1; velocity = 0.84; }
  chord d3 { at = 15/4q; dur = 3/16q; top = 1;    velocity = 0.70; }
}

pattern ch_held {
  length = 4q;
  chord all { at = 0q; dur = 4q; velocity = 0.62; }
}

pattern cyber_hook {
  length = 16q;
  note l1  { at = 0q;    dur = 1/2q; pitch = C5;  velocity = 0.82; }
  note l2  { at = 1/2q;  dur = 1/2q; pitch = F5;  velocity = 0.86; }
  note l3  { at = 1q;    dur = 1/2q; pitch = Ab5; velocity = 0.88; }
  note l4  { at = 3/2q;  dur = 1/2q; pitch = G5;  velocity = 0.78; }
  note l5  { at = 2q;    dur = 1q;   pitch = F5;  velocity = 0.84; }
  note l6  { at = 3q;    dur = 1/2q; pitch = C5;  velocity = 0.76; }
  note l7  { at = 7/2q;  dur = 1/2q; pitch = Eb5; velocity = 0.80; }
  note l8  { at = 4q;    dur = 1/2q; pitch = F5;  velocity = 0.86; }
  note l9  { at = 9/2q;  dur = 1/2q; pitch = Ab5; velocity = 0.88; }
  note l10 { at = 5q;    dur = 1q;   pitch = Bb5; velocity = 0.90; }
  note l11 { at = 6q;    dur = 1q;   pitch = Ab5; velocity = 0.82; }
  note l12 { at = 7q;    dur = 1q;   pitch = F5;  velocity = 0.78; }
  note l13 { at = 8q;    dur = 1/2q; pitch = C6;  velocity = 0.90; }
  note l14 { at = 17/2q; dur = 1/2q; pitch = Bb5; velocity = 0.84; }
  note l15 { at = 9q;    dur = 1/2q; pitch = Ab5; velocity = 0.86; }
  note l16 { at = 19/2q; dur = 1/2q; pitch = G5;  velocity = 0.80; }
  note l17 { at = 10q;   dur = 1q;   pitch = Ab5; velocity = 0.86; }
  note l18 { at = 11q;   dur = 1q;   pitch = Eb5; velocity = 0.78; }
  note l19 { at = 12q;   dur = 1/2q; pitch = G5;  velocity = 0.84; }
  note l20 { at = 25/2q; dur = 1/2q; pitch = Bb5; velocity = 0.88; }
  note l21 { at = 13q;   dur = 1q;   pitch = Ab5; velocity = 0.82; }
  note l22 { at = 14q;   dur = 1q;   pitch = G5;  velocity = 0.84; }
  note l23 { at = 15q;   dur = 1q;   pitch = Eb5; velocity = 0.80; }
}

track t_kick   { target = &kick:events; }
track t_drums  { target = &drums:events; }
track t_bass   { target = &bass:events; }
track t_chords { target = &chords:events; }
track t_lead   { target = &lead:events; }

place p_kick   { pattern = &kick4;      track = &t_kick;   at = 0q; count = 4; }
place p_drums  { pattern = &kit_drop;   track = &t_drums;  at = 0q; count = 4; }
place p_bass   { pattern = &bs_roll;    track = &t_bass;   at = 0q; count = 4; harmony = &prog; voicings = &bass_voicings; }
place p_chords { pattern = &ch_held;    track = &t_chords; at = 0q; count = 4; harmony = &prog; voicings = &chord_voicings; }
place p_lead   { pattern = &cyber_hook; track = &t_lead;   at = 0q; }
"#;

const EPIC_ORCHESTRA_LOOP: &str = r#"maac 1;

// "Citadel Overture" — 4-bar (8.28s) grand cinematic RPG orchestral loop at 116 BPM (D minor).
// Combines std/orchestra/1.0.0 (concert_harp, cellos, violins) with custom cinematic
// French-horn brass swells and booming orchestral timpani in a lush concert hall.

project citadel_overture {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2.5s;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 116bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import orchestra { builtin = "std/orchestra/1.0.0"; }

// Warm cinematic French-horn / brass ensemble section
instrument epic_brass {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &lp:out;
    node amp  { type = "synth.adsr/1"; params = { attack = 70ms; decay = 320ms; sustain = 0.78; release = 280ms; }; }
    node saw1 { type = "synth.saw/1";      params = { ratio = 1;     level = 0.44; }; }
    node saw2 { type = "synth.saw/1";      params = { ratio = 1.003; level = 0.38; phase = 0.31; }; }
    node tri  { type = "synth.triangle/1"; params = { ratio = 0.5;   level = 0.36; }; }
    node mix  { type = "synth.mix/1";      config = { channels = 1; }; }
    connect c1 { from = &saw1:out; to = &mix:in; }
    connect c2 { from = &saw2:out; to = &mix:in; }
    connect c3 { from = &tri:out;  to = &mix:in; }
    node fenv { type = "synth.adsr/1"; params = { attack = 85ms; decay = 400ms; sustain = 0.55; release = 220ms; }; }
    node lp   { type = "synth.svf/1";  config = { channels = 1; mode = lowpass; clamp = true; }; params = { cutoff = 520Hz; q = 0.9; }; }
    modulate swell { from = &fenv:out; to = &lp.params.cutoff; depth = 1650Hz; }
    connect c4 { from = &mix:out; to = &lp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.34; }; }
    node pan { type = "synth.pan/1";  params = { pan = 0.14; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

// Resonant concert timpani kettledrum
instrument timpani_drum {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &lp:out;
    node amp  { type = "synth.adsr/1"; params = { attack = 3ms; decay = 900ms; sustain = 0; release = 350ms; curve = 3; }; }
    node body { type = "synth.sine/1";     params = { ratio = 1;    level = 0.85; }; }
    node over { type = "synth.triangle/1"; params = { ratio = 1.5;  level = 0.28; }; }
    node penv { type = "synth.adsr/1"; params = { decay = 45ms; sustain = 0; curve = 4; }; }
    modulate drop { from = &penv:out; to = &body.params.frequency; depth = 42Hz; }
    node hit  { type = "synth.noise/1"; config = { seed = 88; per_note = true; }; params = { level = 0; }; }
    node henv { type = "synth.adsr/1"; params = { decay = 18ms; sustain = 0; curve = 4; }; }
    modulate mallet { from = &henv:out; to = &hit.params.level; depth = 0.35; }
    node mix  { type = "synth.mix/1"; config = { channels = 1; }; }
    connect c1 { from = &body:out; to = &mix:in; }
    connect c2 { from = &over:out; to = &mix:in; }
    connect c3 { from = &hit:out;  to = &mix:in; }
    node lp { type = "synth.onepole/1"; config = { channels = 1; clamp = true; }; params = { cutoff = 620Hz; }; }
    connect c4 { from = &mix:out; to = &lp:in; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g   { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.56; }; }
    node pan { type = "synth.pan/1";  params = { pan = -0.18; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out;     to = &pan:in; }
  }
}

node harp    { instrument = &orchestra.concert_harp; config = { voices = 32; }; }
node cellos  { instrument = &orchestra.cellos;       config = { voices = 16; }; }
node violins { instrument = &orchestra.violins;      config = { voices = 16; }; }
node brass   { instrument = &epic_brass;             config = { voices = 12; }; }
node timpani { instrument = &timpani_drum;           config = { voices = 8; }; }

node harp_g  { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.82; }; }
node cel_g   { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.78; }; }
node vln_g   { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.84; }; }
node mix     { type = "core.sum/1";  config = { channels = 2; }; }
node hall    { type = "fx.reverb/1"; config = { channels = 2; predelay = 28ms; damping = 0.45; }; params = { mix = 0.24; decay = 2.4s; }; }
node master  { type = "fx.limiter/1"; config = { channels = 2; }; params = { gain = 2.5dB; ceiling = -1.2dB; release = 140ms; }; }

connect c_h1 { from = &harp:out;    to = &harp_g:in; }
connect c_h2 { from = &harp_g:out;  to = &mix:in; }
connect c_c1 { from = &cellos:out;  to = &cel_g:in; }
connect c_c2 { from = &cel_g:out;   to = &mix:in; }
connect c_v1 { from = &violins:out; to = &vln_g:in; }
connect c_v2 { from = &vln_g:out;   to = &mix:in; }
connect c_br { from = &brass:out;   to = &mix:in; }
connect c_tp { from = &timpani:out; to = &mix:in; }
connect c_hl { from = &mix:out;     to = &hall:in; }
connect c_ms { from = &hall:out;    to = &master:in; }

// Sweeping Dm -> Bb -> C -> A7 concert harp arpeggios
pattern harp_arp {
  length = 16q;
  note h1  { at = 0q;    dur = 1q; pitch = D3;  velocity = 0.62; }
  note h2  { at = 1/2q;  dur = 1q; pitch = A3;  velocity = 0.56; }
  note h3  { at = 1q;    dur = 1q; pitch = D4;  velocity = 0.60; }
  note h4  { at = 3/2q;  dur = 1q; pitch = F4;  velocity = 0.64; }
  note h5  { at = 2q;    dur = 1q; pitch = A4;  velocity = 0.66; }
  note h6  { at = 5/2q;  dur = 1q; pitch = F4;  velocity = 0.56; }
  note h7  { at = 3q;    dur = 1q; pitch = D4;  velocity = 0.54; }
  note h8  { at = 7/2q;  dur = 1q; pitch = A3;  velocity = 0.50; }
  note h9  { at = 4q;    dur = 1q; pitch = Bb2; velocity = 0.62; }
  note h10 { at = 9/2q;  dur = 1q; pitch = F3;  velocity = 0.56; }
  note h11 { at = 5q;    dur = 1q; pitch = Bb3; velocity = 0.60; }
  note h12 { at = 11/2q; dur = 1q; pitch = D4;  velocity = 0.64; }
  note h13 { at = 6q;    dur = 1q; pitch = F4;  velocity = 0.66; }
  note h14 { at = 13/2q; dur = 1q; pitch = D4;  velocity = 0.56; }
  note h15 { at = 7q;    dur = 1q; pitch = Bb3; velocity = 0.54; }
  note h16 { at = 15/2q; dur = 1q; pitch = F3;  velocity = 0.50; }
  note h17 { at = 8q;    dur = 1q; pitch = C3;  velocity = 0.62; }
  note h18 { at = 17/2q; dur = 1q; pitch = G3;  velocity = 0.56; }
  note h19 { at = 9q;    dur = 1q; pitch = C4;  velocity = 0.60; }
  note h20 { at = 19/2q; dur = 1q; pitch = E4;  velocity = 0.64; }
  note h21 { at = 10q;   dur = 1q; pitch = G4;  velocity = 0.66; }
  note h22 { at = 21/2q; dur = 1q; pitch = E4;  velocity = 0.56; }
  note h23 { at = 11q;   dur = 1q; pitch = C4;  velocity = 0.54; }
  note h24 { at = 23/2q; dur = 1q; pitch = G3;  velocity = 0.50; }
  note h25 { at = 12q;   dur = 1q; pitch = A2;  velocity = 0.62; }
  note h26 { at = 25/2q; dur = 1q; pitch = E3;  velocity = 0.56; }
  note h27 { at = 13q;   dur = 1q; pitch = A3;  velocity = 0.60; }
  note h28 { at = 27/2q; dur = 1q; pitch = C#4; velocity = 0.64; }
  note h29 { at = 14q;   dur = 1q; pitch = E4;  velocity = 0.66; }
  note h30 { at = 29/2q; dur = 1q; pitch = C#4; velocity = 0.58; }
  note h31 { at = 15q;   dur = 1q; pitch = A3;  velocity = 0.54; }
  note h32 { at = 31/2q; dur = 1q; pitch = E3;  velocity = 0.50; }
}

// Driving heroic cello low pulse
pattern cello_pulse {
  length = 16q;
  note c1  { at = 0q;  dur = 7/8q; pitch = D2;  velocity = 0.72; }
  note c2  { at = 1q;  dur = 7/8q; pitch = D2;  velocity = 0.62; }
  note c3  { at = 2q;  dur = 7/8q; pitch = D2;  velocity = 0.70; }
  note c4  { at = 3q;  dur = 7/8q; pitch = A2;  velocity = 0.64; }
  note c5  { at = 4q;  dur = 7/8q; pitch = Bb1; velocity = 0.72; }
  note c6  { at = 5q;  dur = 7/8q; pitch = Bb1; velocity = 0.62; }
  note c7  { at = 6q;  dur = 7/8q; pitch = Bb1; velocity = 0.70; }
  note c8  { at = 7q;  dur = 7/8q; pitch = F2;  velocity = 0.64; }
  note c9  { at = 8q;  dur = 7/8q; pitch = C2;  velocity = 0.72; }
  note c10 { at = 9q;  dur = 7/8q; pitch = C2;  velocity = 0.62; }
  note c11 { at = 10q; dur = 7/8q; pitch = C2;  velocity = 0.70; }
  note c12 { at = 11q; dur = 7/8q; pitch = G2;  velocity = 0.64; }
  note c13 { at = 12q; dur = 7/8q; pitch = A1;  velocity = 0.74; }
  note c14 { at = 13q; dur = 7/8q; pitch = A1;  velocity = 0.64; }
  note c15 { at = 14q; dur = 7/8q; pitch = E2;  velocity = 0.72; }
  note c16 { at = 15q; dur = 7/8q; pitch = A2;  velocity = 0.76; }
}

// Soaring violin hero melody
pattern violin_theme {
  length = 16q;
  note v1 { at = 0q;    dur = 3/2q; pitch = D5;  velocity = 0.78; }
  note v2 { at = 3/2q;  dur = 1/2q; pitch = E5;  velocity = 0.74; }
  note v3 { at = 2q;    dur = 1q;   pitch = F5;  velocity = 0.82; }
  note v4 { at = 3q;    dur = 1q;   pitch = A5;  velocity = 0.86; }
  note v5 { at = 4q;    dur = 2q;   pitch = G5;  velocity = 0.80; }
  note v6 { at = 6q;    dur = 1q;   pitch = F5;  velocity = 0.76; }
  note v7 { at = 7q;    dur = 1q;   pitch = D5;  velocity = 0.74; }
  note v8 { at = 8q;    dur = 3/2q; pitch = E5;  velocity = 0.80; }
  note v9 { at = 19/2q; dur = 1/2q; pitch = F5;  velocity = 0.78; }
  note v10 { at = 10q;  dur = 1q;   pitch = G5;  velocity = 0.84; }
  note v11 { at = 11q;  dur = 1q;   pitch = A5;  velocity = 0.88; }
  note v12 { at = 12q;  dur = 2q;   pitch = A5;  velocity = 0.86; }
  note v13 { at = 14q;  dur = 2q;   pitch = C#5; velocity = 0.80; }
}

// Grand French-horn harmonic pillar chords
pattern brass_chords {
  length = 16q;
  chord b1 { at = 0q;  dur = 4q; pitches = [D3, A3, F4];  velocity = 0.68; }
  chord b2 { at = 4q;  dur = 4q; pitches = [Bb2, F3, D4]; velocity = 0.66; }
  chord b3 { at = 8q;  dur = 4q; pitches = [C3, G3, E4];  velocity = 0.68; }
  chord b4 { at = 12q; dur = 4q; pitches = [A2, E3, C#4]; velocity = 0.72; }
}

// Booming timpani strikes & cadence roll
pattern timpani_hits {
  length = 16q;
  note t1 { at = 0q;    dur = 1q;   pitch = D2;  velocity = 0.88; }
  note t2 { at = 3q;    dur = 1/2q; pitch = A2;  velocity = 0.64; }
  note t3 { at = 4q;    dur = 1q;   pitch = Bb1; velocity = 0.84; }
  note t4 { at = 7q;    dur = 1/2q; pitch = F2;  velocity = 0.62; }
  note t5 { at = 8q;    dur = 1q;   pitch = C2;  velocity = 0.86; }
  note t6 { at = 11q;   dur = 1/2q; pitch = G2;  velocity = 0.64; }
  note t7 { at = 12q;   dur = 1q;   pitch = A1;  velocity = 0.90; }
  note t8 { at = 14q;   dur = 1/2q; pitch = A1;  velocity = 0.68; }
  note t9 { at = 14.5q; dur = 1/2q; pitch = A1;  velocity = 0.74; }
  note t10 { at = 15q;  dur = 1/2q; pitch = A1;  velocity = 0.82; }
  note t11 { at = 15.5q; dur = 1/2q; pitch = A1; velocity = 0.90; }
}

track t_harp    { target = &harp:events; }
track t_cellos  { target = &cellos:events; }
track t_violins { target = &violins:events; }
track t_brass   { target = &brass:events; }
track t_timpani { target = &timpani:events; }

place p_harp    { pattern = &harp_arp;     track = &t_harp;    at = 0q; }
place p_cellos  { pattern = &cello_pulse;  track = &t_cellos;  at = 0q; }
place p_violins { pattern = &violin_theme; track = &t_violins; at = 0q; }
place p_brass   { pattern = &brass_chords; track = &t_brass;   at = 0q; }
place p_timpani { pattern = &timpani_hits; track = &t_timpani; at = 0q; }
"#;

pub fn templates_payload() -> Vec<TemplateEntry> {
    let mut out = vec![
        TemplateEntry {
            id: "town-loop",
            title: "Harbor Morning — Cozy Town Loop (Modern Studio)",
            description: "Fast 4-bar (8.0s) cozy game town loop — renders in ~3s in WebAssembly. Click '+ Add Sleigh Bells' for a sample-locked holiday diff.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o town.ogg",
            source: TOWN_LOOP_BASE,
        },
        TemplateEntry {
            id: "town-holiday",
            title: "Harbor Morning + Holiday Bells Diff",
            description: "Exact same 4-bar town loop with additive celesta arpeggio and sleigh bells layered on top — zero drift, deterministic git diff.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o town_holiday.ogg",
            source: TOWN_LOOP_HOLIDAY,
        },
        TemplateEntry {
            id: "lofi-cafe",
            title: "Midnight Rain Lo-Fi — Swung Rhodes, Nylon Guitar & Rain",
            description: "Vibey 90 BPM swung lo-fi hip-hop loop (`std/studio` electric piano, `std/acoustic` nylon guitar, dusty boom-bap, warm EQ & rain bed).",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o lofi_menu.ogg",
            source: LOFI_CAFE_LOOP,
        },
        TemplateEntry {
            id: "cyber-synth",
            title: "Hyperdrive Pier — Modern Synthwave (Supersaw + Sidechain Pump)",
            description: "128 BPM modern synthwave / cyber-boss action loop with 5-voice stereo supersaw, kick-keyed sidechain pump, rolling 16th saw bass & synth pluck.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o cyber_boss.ogg",
            source: CYBER_SYNTH_LOOP,
        },
        TemplateEntry {
            id: "epic-orchestra",
            title: "Citadel Overture — Grand RPG Orchestra (Strings, Harp, Brass, Timpani)",
            description: "116 BPM cinematic orchestral RPG loop combining `std/orchestra` violins, cellos, and concert harp with French-horn brass swells and timpani.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o citadel_overture.ogg",
            source: EPIC_ORCHESTRA_LOOP,
        },
    ];
    for kind in ALL_TEMPLATE_KINDS {
        let info = kind.info();
        out.push(TemplateEntry {
            id: info.id,
            title: info.title,
            description: info.description,
            profile: info.profile,
            next_command_hint: info.next_command_hint,
            source: kind.source(),
        });
    }
    out
}

fn compile_and_render_to_cache(
    source: &str,
    loop_wrap: bool,
    run_analyze: bool,
) -> Result<RenderMeta, PlaygroundError> {
    emit_progress(0, 1, PROGRESS_PHASE_COMPILE, 0, 0);
    let (_bundle, plan, limits) = compile_source(source)?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let channels = output.channels;
    let total_frames = output.total_frames;
    let score_frames = export::score_loop_frames_artifact(&plan, &limits).unwrap_or(total_frames);
    let doc = syntax::parse(source).ok();
    let meter = doc.as_ref().and_then(analyze::meter_of);
    let total_bars = score_bar_count(&plan, meter.as_ref());

    let (notes, hits) = plan.note_and_hit_counts();
    let regions: Vec<RegionMeta> = plan
        .region_frame_ranges(&limits)
        .map_err(|err| simple_error(&err.code, err.message))?
        .into_iter()
        .map(|(id, sf, ef)| RegionMeta {
            id,
            start_frame: sf,
            end_frame: ef,
            start_seconds: round3(sf as f64 / f64::from(rate)),
            end_seconds: round3(ef as f64 / f64::from(rate)),
        })
        .collect();

    // Drop previous result & cached render BEFORE allocating new PCM buffers
    // to keep peak 32-bit WASM linear memory minimal.
    clear_last_result();
    clear_cached_render();

    let (analysis, pcm_f64) = if run_analyze {
        let opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            ..AnalyzeOptions::default()
        };
        let (report, pcm) = analyze::analyze_artifact_with_pcm_progress(
            &plan,
            meter.as_ref(),
            &opts,
            loop_wrap,
            &limits,
            |done, total| {
                emit_progress(
                    done,
                    total,
                    PROGRESS_PHASE_RENDER,
                    bar_index_for_frame(done, score_frames, total_bars),
                    total_bars,
                );
            },
        )
        .map_err(|err| simple_error(err.code, err.message))?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_FINALIZE,
            total_bars,
            total_bars,
        );
        let output_src = report.sources.first();
        let summary = AnalysisSummary {
            integrated_lufs: output_src.and_then(|s| s.whole.integrated_lufs),
            true_peak_dbtp: output_src.and_then(|s| s.whole.true_peak_dbtp),
            rms_dbfs: output_src.and_then(|s| s.whole.rms_dbfs),
            crest_db: output_src.and_then(|s| s.whole.crest_db),
            clipped_samples: output_src.map_or(0, |s| s.whole.clipped_samples),
            stereo_correlation: output_src
                .and_then(|s| s.whole.stereo.as_ref())
                .and_then(|st| st.correlation),
            band_centers_hz: report.band_centers_hz,
            bands_db: output_src
                .map(|s| s.whole.bands_db.clone())
                .unwrap_or_default(),
            findings: report.findings,
            sources: report
                .sources
                .iter()
                .filter(|s| s.role == "output" || s.role == "stem" || s.role == "bus")
                .take(12)
                .map(|s| SourceSummary {
                    port: s.port.clone(),
                    role: s.role,
                    integrated_lufs: s.whole.integrated_lufs,
                    true_peak_dbtp: s.whole.true_peak_dbtp,
                })
                .collect(),
        };
        (Some(summary), pcm)
    } else {
        let pcm =
            render_pcm_for_plan_with_progress(&plan, loop_wrap, &limits, score_frames, total_bars)?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_FINALIZE,
            total_bars,
            total_bars,
        );
        (None, pcm)
    };

    let frames = (pcm_f64.len() / usize::from(channels)) as u64;
    let meta = RenderMeta {
        ok: true,
        sample_rate_hz: rate,
        channels,
        frames,
        score_frames,
        total_frames,
        seconds: round3(frames as f64 / f64::from(rate)),
        loop_wrapped: loop_wrap,
        notes,
        hits,
        regions,
        analysis,
    };

    let source_hash = hash_source(source);
    let pcm_f64 = Rc::new(pcm_f64);
    CACHED_RENDER.with(|cell| {
        *cell.borrow_mut() = Some(CachedRender {
            source_hash,
            loop_wrap,
            sample_rate_hz: rate,
            channels,
            pcm_f64,
        });
    });

    Ok(meta)
}

pub fn compile_and_render_inner(
    source: &str,
    loop_wrap: bool,
    run_analyze: bool,
) -> Result<(RenderMeta, Vec<f64>), PlaygroundError> {
    let meta = compile_and_render_to_cache(source, loop_wrap, run_analyze)?;
    let pcm = CACHED_RENDER.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|c| c.pcm_f64.as_ref().clone())
            .unwrap_or_default()
    });
    Ok((meta, pcm))
}

fn with_cached_or_rendered_pcm<T>(
    source: &str,
    loop_wrap: bool,
    f: impl FnOnce(u32, u8, &[f64]) -> Result<T, PlaygroundError>,
) -> Result<T, PlaygroundError> {
    let source_hash = hash_source(source);
    let is_hit = CACHED_RENDER.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|c| c.source_hash == source_hash && c.loop_wrap == loop_wrap)
    });
    if !is_hit {
        let (_bundle, plan, limits) = compile_source(source)?;
        let output = plan.output();
        let rate = output.sample_rate_hz;
        let channels = output.channels;
        clear_last_result();
        clear_cached_render();
        let pcm = Rc::new(render_pcm_for_plan(&plan, loop_wrap, &limits)?);
        CACHED_RENDER.with(|cell| {
            *cell.borrow_mut() = Some(CachedRender {
                source_hash,
                loop_wrap,
                sample_rate_hz: rate,
                channels,
                pcm_f64: pcm,
            });
        });
    } else {
        clear_last_result();
    }
    CACHED_RENDER.with(|cell| {
        let guard = cell.borrow();
        let cached = guard
            .as_ref()
            .ok_or_else(|| simple_error("E_NO_RENDER", "render cache missing"))?;
        f(cached.sample_rate_hz, cached.channels, &cached.pcm_f64)
    })
}

pub fn export_wav_inner(
    source: &str,
    format: WavFormat,
    loop_wrap: bool,
) -> Result<Vec<u8>, PlaygroundError> {
    with_cached_or_rendered_pcm(source, loop_wrap, |rate, channels, pcm| {
        let (bytes, _stats) =
            export::encode_f64_buffer_to_wav_bytes(rate, channels, format, pcm, loop_wrap)
                .map_err(|err| simple_error(err.code(), err.to_string()))?;
        Ok(bytes)
    })
}

pub fn export_ogg_inner(source: &str, loop_wrap: bool) -> Result<Vec<u8>, PlaygroundError> {
    with_cached_or_rendered_pcm(source, loop_wrap, |rate, channels, pcm| {
        let (bytes, _frames) =
            export::encode_f64_buffer_to_ogg_bytes(rate, channels, pcm, loop_wrap)
                .map_err(|err| simple_error(err.code(), err.to_string()))?;
        Ok(bytes)
    })
}

pub fn export_midi_inner(source: &str) -> Result<Vec<u8>, PlaygroundError> {
    let (_bundle, plan, limits) = compile_source(source)?;
    let (meter_num, meter_den) =
        midi_export::read_initial_meter_from_source(source).unwrap_or((4, 4));
    let opts = MidiExportOptions {
        title: "maac_playground".into(),
        meter_num,
        meter_den,
        include_expression: true,
        ..MidiExportOptions::default()
    };
    let result = midi_export::export_plan_to_midi(&plan, &limits, &opts)
        .map_err(|msg| simple_error("E_MIDI", msg))?;
    Ok(result.bytes)
}

pub fn import_midi_inner(
    bytes: &[u8],
    project_name: &str,
) -> Result<MidiImportPayload, PlaygroundError> {
    let name = if project_name.trim().is_empty() {
        "imported_midi"
    } else {
        project_name
    };
    let imported = midi_import::midi_bytes_to_maac_source(bytes, name)
        .map_err(|msg| simple_error("E_MIDI", msg))?;
    Ok(MidiImportPayload {
        ok: true,
        source: imported.source,
        track_count: imported.track_count,
        note_count: imported.note_count,
        bpm: imported.bpm,
        meter_num: imported.meter.0,
        meter_den: imported.meter.1,
        tracks: imported.tracks,
    })
}

pub fn render_sfx_clip_inner(
    source: &str,
    region_id: Option<&str>,
    variation_index: u32,
    format_code: u32,
    trim_silence: bool,
    pitch_jitter_cents: f64,
) -> Result<Vec<u8>, PlaygroundError> {
    clear_last_result();
    let limits = wasm_plan_limits();
    let bundle = SourceBundle::new("playground.maac", source);
    let sfx_format = match format_code {
        1 => SfxFormat::Ogg,
        2 => SfxFormat::Pcm16,
        _ => SfxFormat::Float32,
    };
    let (report, pcm) = sfx_export::render_sfx_clip_pcm(
        &bundle,
        region_id,
        variation_index,
        1,
        pitch_jitter_cents,
        trim_silence,
        -60.0,
        10.0,
        sfx_format,
        &limits,
    )
    .map_err(|err| simple_error(err.code, err.message))?;

    match format_code {
        // 0: Live browser audition payload ([u32 meta_len][meta_json][f32_le pcm])
        0 => {
            let payload = SfxClipPayload {
                ok: true,
                clip: report,
            };
            let meta_json = serde_json::to_vec(&payload)
                .map_err(|err| simple_error("E_JSON", err.to_string()))?;
            Ok(pack_meta_and_pcm(&meta_json, &pcm))
        }
        // 1: Raw OGG download bytes
        1 => {
            let (bytes, _) = export::encode_f64_buffer_to_ogg_bytes(
                report.sample_rate_hz,
                report.channels,
                &pcm,
                false,
            )
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
            Ok(bytes)
        }
        // 2: Raw WAV PCM16 download bytes
        2 => {
            let (bytes, _) = export::encode_f64_buffer_to_wav_bytes(
                report.sample_rate_hz,
                report.channels,
                WavFormat::Pcm16,
                &pcm,
                false,
            )
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
            Ok(bytes)
        }
        // 3: Raw WAV Float32 download bytes
        _ => {
            let (bytes, _) = export::encode_f64_buffer_to_wav_bytes(
                report.sample_rate_hz,
                report.channels,
                WavFormat::Float32,
                &pcm,
                false,
            )
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
            Ok(bytes)
        }
    }
}

fn sfx_sanitize_stem(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "sfx".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sfx_peak_dbfs(samples: &[f64]) -> Option<f64> {
    let peak = samples.iter().fold(0.0_f64, |acc, &s| acc.max(s.abs()));
    if peak > 0.0 {
        Some(round3(20.0 * peak.log10()))
    } else {
        None
    }
}

fn sfx_deterministic_jitter_cents(clip_id: &str, variation: u32, max_cents: f64) -> f64 {
    if variation == 0 || max_cents <= 0.0 {
        return 0.0;
    }
    let mut h: u64 =
        0x9E37_79B9_7F4A_7C15 ^ u64::from(variation).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    for b in clip_id.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= h >> 31;
    }
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    let unit = ((h >> 11) as f64) / ((1u64 << 53) as f64);
    let signed = unit * 2.0 - 1.0;
    (signed * max_cents * 100.0).round() / 100.0
}

fn sfx_resample_pitch_cents(samples: &[f64], channels: usize, cents: f64) -> Vec<f64> {
    if cents.abs() < 1e-6 || samples.is_empty() {
        return samples.to_vec();
    }
    let in_frames = samples.len() / channels;
    if in_frames < 2 {
        return samples.to_vec();
    }
    let ratio = 2.0_f64.powf(cents / 1200.0);
    let out_frames = ((in_frames as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_frames * channels);
    for f in 0..out_frames {
        let src_pos = (f as f64) * ratio;
        let idx = src_pos.floor() as isize;
        let t = src_pos - (idx as f64);
        let t2 = t * t;
        let t3 = t2 * t;
        for c in 0..channels {
            let sample_at = |i: isize| -> f64 {
                let clamped = i.clamp(0, (in_frames - 1) as isize) as usize;
                samples[clamped * channels + c]
            };
            let y0 = sample_at(idx - 1);
            let y1 = sample_at(idx);
            let y2 = sample_at(idx + 1);
            let y3 = sample_at(idx + 2);
            let val = 0.5
                * ((2.0 * y1)
                    + (-y0 + y2) * t
                    + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
                    + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3);
            out.push(val);
        }
    }
    out
}

fn sfx_trim_silence(
    samples: &[f64],
    channels: usize,
    sample_rate_hz: u32,
    threshold_db: f64,
    pad_ms: f64,
) -> (Vec<f64>, u64, u64) {
    let total_frames = samples.len() / channels;
    if total_frames == 0 {
        return (Vec::new(), 0, 0);
    }
    let thresh = 10.0_f64.powf(threshold_db / 20.0);
    let frame_active = |f: usize| -> bool {
        let base = f * channels;
        (0..channels).any(|c| samples[base + c].abs() >= thresh)
    };
    let Some(first_active) = (0..total_frames).find(|&f| frame_active(f)) else {
        return (
            samples[..channels].to_vec(),
            0,
            total_frames.saturating_sub(1) as u64,
        );
    };
    let last_active = (first_active..total_frames)
        .rev()
        .find(|&f| frame_active(f))
        .unwrap_or(first_active);
    let pad_frames = ((pad_ms.max(0.0) / 1000.0) * f64::from(sample_rate_hz)).round() as usize;
    let end_frame = (last_active + 1 + pad_frames).min(total_frames);
    let mut trimmed = samples[first_active * channels..end_frame * channels].to_vec();
    let trimmed_trailing = (total_frames - end_frame) as u64;
    if trimmed_trailing > 0 {
        let fade_frames =
            ((0.002 * f64::from(sample_rate_hz)).round() as usize).min(trimmed.len() / channels);
        let out_frames = trimmed.len() / channels;
        for i in 0..fade_frames {
            let gain = 1.0 - ((i + 1) as f64 / fade_frames as f64);
            let f = out_frames - fade_frames + i;
            for c in 0..channels {
                trimmed[f * channels + c] *= gain;
            }
        }
    }
    (trimmed, first_active as u64, trimmed_trailing)
}

/// Compile and render a full SFX score once for `variation_index`, then slice,
/// optionally silence-trim, and pitch-jitter all requested `regions` in a
/// single pass (4x faster than per-region `render_sfx_clip_inner` calls).
pub fn render_sfx_bank_inner(
    source: &str,
    regions: &[String],
    variation_index: u32,
    trim_silence: bool,
    pitch_jitter_cents: f64,
) -> Result<(SfxBankPayload, Vec<f64>), PlaygroundError> {
    if !pitch_jitter_cents.is_finite() || !(0.0..=200.0).contains(&pitch_jitter_cents) {
        return Err(simple_error(
            "E_USAGE",
            "pitch_jitter_cents must be between 0 and 200",
        ));
    }

    clear_last_result();
    let limits = wasm_plan_limits();
    let (_, rewritten_seeds) = sfx_export::rewrite_source_seeds(source, 0)
        .map_err(|err| simple_error(err.code, err.message))?;

    let variant_bundle = if variation_index == 0 || rewritten_seeds == 0 {
        SourceBundle::new("playground.maac", source)
    } else {
        let (variant_src, _) = sfx_export::rewrite_source_seeds(source, u64::from(variation_index))
            .map_err(|err| simple_error(err.code, err.message))?;
        SourceBundle::new("playground.maac", variant_src)
    };

    let plan = compiler::compile_bundle_artifact_with_limits(&variant_bundle, &limits)
        .map_err(|diags| error_from_diagnostics(source, &diags))?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let channels = output.channels;
    let ch = usize::from(channels);
    let total_frames = output.total_frames;

    let all_ranges = plan
        .region_frame_ranges(&limits)
        .map_err(|err| simple_error(&err.code, err.message))?;

    let mut slices: Vec<(String, u64, u64)> = Vec::new();
    if regions.is_empty() {
        if all_ranges.is_empty() {
            slices.push(("sfx".to_owned(), 0, total_frames));
        } else {
            for (id, start_f, end_f) in all_ranges {
                slices.push((sfx_sanitize_stem(&id), start_f, end_f));
            }
        }
    } else {
        for req_id in regions {
            let (id, start_f, end_f) = all_ranges
                .iter()
                .find(|(id, _, _)| id == req_id)
                .ok_or_else(|| {
                    simple_error("E_REFERENCE", format!("no region `{req_id}` to export"))
                })?;
            if *end_f <= *start_f {
                return Err(simple_error("E_RANGE", "SFX slice is empty"));
            }
            slices.push((sfx_sanitize_stem(id), *start_f, *end_f));
        }
    }
    if slices.is_empty() {
        return Err(simple_error("E_RANGE", "no non-empty SFX slices to export"));
    }

    let total_samples = usize::try_from(total_frames)
        .ok()
        .and_then(|f| f.checked_mul(ch))
        .ok_or_else(|| simple_error("E_RANGE", "SFX buffer size overflow"))?;
    let mut engine = dsp::DspEngine::new_artifact_with_limits(&plan, &limits)
        .map_err(|err| simple_error(err.code(), err.to_string()))?;
    let mut full_pcm = Vec::with_capacity(total_samples);
    engine
        .render(|frame| {
            full_pcm.extend_from_slice(frame);
            Ok(())
        })
        .map_err(|err| simple_error(err.code(), err.to_string()))?;

    let ext = SfxFormat::Float32.extension();
    let mut clips = Vec::with_capacity(slices.len());
    let mut packed_pcm = Vec::new();

    for (id, start_f, end_f) in slices {
        let s_idx = usize::try_from(start_f)
            .ok()
            .and_then(|f| f.checked_mul(ch))
            .ok_or_else(|| simple_error("E_RANGE", "SFX slice start index overflow"))?;
        let e_idx = usize::try_from(end_f)
            .ok()
            .and_then(|f| f.checked_mul(ch))
            .ok_or_else(|| simple_error("E_RANGE", "SFX slice end index overflow"))?
            .min(full_pcm.len());
        if s_idx > e_idx {
            return Err(simple_error("E_RANGE", "SFX slice bounds out of range"));
        }
        let mut clip_pcm = full_pcm[s_idx..e_idx].to_vec();

        let (trimmed_leading, trimmed_trailing) = if trim_silence {
            let (trimmed, lead, trail) = sfx_trim_silence(&clip_pcm, ch, rate, -60.0, 10.0);
            clip_pcm = trimmed;
            (lead, trail)
        } else {
            (0, 0)
        };

        let pitch_cents = sfx_deterministic_jitter_cents(&id, variation_index, pitch_jitter_cents);
        if pitch_cents.abs() > 0.0 {
            clip_pcm = sfx_resample_pitch_cents(&clip_pcm, ch, pitch_cents);
        }

        let frames = (clip_pcm.len() / ch) as u64;
        let file = if variation_index == 0 {
            format!("{id}.{ext}")
        } else {
            format!("{id}_{:02}.{ext}", variation_index + 1)
        };
        let report = SfxClipReport {
            id,
            variation: variation_index + 1,
            file,
            format: SfxFormat::Float32.as_str(),
            sample_rate_hz: rate,
            channels,
            frames,
            seconds: round3(frames as f64 / f64::from(rate)),
            peak_dbfs: sfx_peak_dbfs(&clip_pcm),
            trimmed_leading_frames: trimmed_leading,
            trimmed_trailing_frames: trimmed_trailing,
            pitch_shift_cents: pitch_cents,
        };
        let pcm_offset = packed_pcm.len();
        let pcm_len = clip_pcm.len();
        packed_pcm.extend_from_slice(&clip_pcm);
        clips.push(SfxBankClipMeta {
            clip: report,
            pcm_offset,
            pcm_len,
        });
    }

    Ok((SfxBankPayload { ok: true, clips }, packed_pcm))
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            continue;
        }
        break;
    }
    Some(i)
}

/// Find the byte offset right after the real `maac <version>;` header statement,
/// ignoring leading whitespace and `//` or `/* ... */` comments (as well as
/// arbitrary whitespace/comments between `maac`, version digits, and `;`).
fn find_header_end(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = skip_ws_and_comments(bytes, 0)?;
    if !bytes[i..].starts_with(b"maac") {
        return None;
    }
    i += 4;
    if bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return None;
    }
    i = skip_ws_and_comments(bytes, i)?;
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    i = skip_ws_and_comments(bytes, i)?;
    if bytes.get(i) != Some(&b';') {
        return None;
    }
    Some(i + 1)
}

fn object_contains_hit(obj: &syntax::Object) -> bool {
    obj.kind == "hit" || obj.children.values().any(object_contains_hit)
}

fn collect_kit_node_ids(source: &str, doc: &syntax::Document) -> BTreeSet<String> {
    let mut kit_nodes = BTreeSet::new();

    // 1. Authoritative resolution via LibrarySet (covers both local & builtin kits).
    let bundle = SourceBundle::new("playground.maac", source);
    if let Ok(resolved) = bundle.resolve() {
        if let Ok(libraries) = LibrarySet::resolve(&resolved) {
            for obj in doc.objects.values() {
                if obj.kind == "node" && obj.fields.contains_key("instrument") {
                    if let Ok(inst) = libraries.resolve_instance("playground.maac", obj) {
                        if inst.kit {
                            kit_nodes.insert(obj.id.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. AST + builtin fallback (still works even if the user's score has an
    //    unrelated compile error elsewhere in the document).
    let mut builtin_docs: BTreeMap<String, syntax::Document> = BTreeMap::new();
    for obj in doc.objects.values() {
        if obj.kind == "import" {
            if let Some(bf) = obj.fields.get("builtin") {
                if let syntax::ValueKind::String(builtin_id) = &bf.value.kind {
                    if let Some(src) = stdlib::lookup(builtin_id) {
                        if let Ok(lib_doc) = syntax::parse(src.source) {
                            builtin_docs.insert(obj.id.clone(), lib_doc);
                        }
                    }
                }
            }
        }
    }

    for obj in doc.objects.values() {
        if obj.kind != "node" {
            continue;
        }
        let Some(inst_field) = obj.fields.get("instrument") else {
            continue;
        };
        if let syntax::ValueKind::Reference(r) = &inst_field.value.kind {
            let is_kit_def = match r.path.as_slice() {
                [local_name] => doc.objects.get(local_name).is_some_and(|inst_obj| {
                    inst_obj.kind == "instrument"
                        && inst_obj.children.values().any(|c| c.kind == "piece")
                }),
                [alias, export_name] => builtin_docs.get(alias).is_some_and(|lib_doc| {
                    lib_doc.objects.get(export_name).is_some_and(|inst_obj| {
                        inst_obj.kind == "instrument"
                            && inst_obj.children.values().any(|c| c.kind == "piece")
                    })
                }),
                _ => false,
            };
            if is_kit_def {
                kit_nodes.insert(obj.id.clone());
            }
        }
    }

    // 3. Any node targeted by a track that contains or places `hit` events.
    let mut track_targets: BTreeMap<&str, &str> = BTreeMap::new();
    for obj in doc.objects.values() {
        if obj.kind == "track" {
            if let Some(tf) = obj.fields.get("target") {
                if let syntax::ValueKind::Reference(r) = &tf.value.kind {
                    if let Some(node_id) = r.path.first() {
                        track_targets.insert(obj.id.as_str(), node_id.as_str());
                        if object_contains_hit(obj) {
                            kit_nodes.insert(node_id.clone());
                        }
                    }
                }
            }
        }
    }
    for obj in doc.objects.values() {
        if obj.kind != "place" {
            continue;
        }
        let pat_has_hit = obj
            .fields
            .get("pattern")
            .and_then(|f| match &f.value.kind {
                syntax::ValueKind::Reference(r) if r.path.len() == 1 => {
                    doc.objects.get(&r.path[0]).map(object_contains_hit)
                }
                _ => None,
            })
            .unwrap_or(false);
        if !pat_has_hit {
            continue;
        }
        if let Some(tf) = obj.fields.get("track") {
            if let syntax::ValueKind::Reference(r) = &tf.value.kind {
                if let Some(track_id) = r.path.first() {
                    if let Some(&node_id) = track_targets.get(track_id.as_str()) {
                        kit_nodes.insert(node_id.to_owned());
                    }
                }
            }
        }
    }

    kit_nodes
}

/// Extract ordered top-level melodic `node <id> { instrument = ...; }` names
/// from `.maac` source, excluding drum kit nodes (which receive `hit` events
/// and cannot be swapped with melodic `.sf2` instruments).
pub fn list_instrument_nodes_inner(
    source: &str,
) -> Result<InstrumentNodesPayload, PlaygroundError> {
    let doc = syntax::parse(source).map_err(|diags| error_from_diagnostics(source, &diags))?;
    let kit_nodes = collect_kit_node_ids(source, &doc);
    let mut inst_nodes: Vec<&syntax::Object> = doc
        .objects
        .values()
        .filter(|obj| {
            obj.kind == "node"
                && obj.fields.contains_key("instrument")
                && !kit_nodes.contains(&obj.id)
        })
        .collect();
    inst_nodes.sort_by_key(|obj| obj.span.start);
    let nodes = inst_nodes.into_iter().map(|obj| obj.id.clone()).collect();
    Ok(InstrumentNodesPayload { ok: true, nodes })
}

/// List all `(bank, program, name)` presets stored inside an in-memory `.sf2` SoundFont.
pub fn sf2_list_presets_inner(bytes: &[u8]) -> Result<Sf2PresetListPayload, PlaygroundError> {
    let presets = sf2::list_sf2_presets_bytes(bytes).map_err(|msg| simple_error("E_SF2", msg))?;
    Ok(Sf2PresetListPayload { ok: true, presets })
}

#[derive(Clone, Copy, Debug)]
struct SourcePatchMap {
    header_end: usize,
    import_len: usize,
    orig_node_start: usize,
    orig_node_end: usize,
    patched_node_start: usize,
    patched_node_end: usize,
}

impl SourcePatchMap {
    fn to_original_offset(self, patched_offset: usize) -> usize {
        if patched_offset < self.header_end {
            patched_offset
        } else if patched_offset < self.header_end + self.import_len {
            self.header_end
        } else if patched_offset < self.patched_node_start {
            patched_offset - self.import_len
        } else if patched_offset < self.patched_node_end {
            self.orig_node_start
        } else {
            self.orig_node_end + (patched_offset - self.patched_node_end)
        }
    }
}

fn error_from_patched_diagnostics(
    original_source: &str,
    patch_map: SourcePatchMap,
    diags: &Diagnostics,
) -> PlaygroundError {
    if let Some(first) = diags.first() {
        let (line, col) = first
            .span
            .map(|span| line_col_of(original_source, patch_map.to_original_offset(span.start)))
            .map_or((None, None), |(l, c)| (Some(l), Some(c)));
        PlaygroundError {
            ok: false,
            code: first.code.as_str().to_owned(),
            message: first.message.clone(),
            line,
            col,
        }
    } else {
        PlaygroundError {
            ok: false,
            code: "E_COMPILE".into(),
            message: "compilation failed".into(),
            line: None,
            col: None,
        }
    }
}

fn emitted_instrument_controls(lib_src: &str, inst_slug: &str) -> BTreeSet<String> {
    let mut controls = BTreeSet::new();
    if let Ok(doc) = syntax::parse(lib_src) {
        if let Some(inst) = doc.objects.get(inst_slug) {
            for child in inst.children.values() {
                if child.kind == "control" {
                    controls.insert(child.id.clone());
                }
            }
        }
    }
    if controls.is_empty() {
        controls.insert("level".to_owned());
        controls.insert("release".to_owned());
    }
    controls
}

fn param_compatible_with_sf2_control(name: &str, value: &syntax::Value) -> bool {
    match name {
        "level" | "pan" => matches!(value.kind, syntax::ValueKind::Number(_)),
        "release" => matches!(
            value.kind,
            syntax::ValueKind::Quantity {
                unit: syntax::Unit::S | syntax::Unit::Ms,
                ..
            }
        ),
        _ => true,
    }
}

fn rewrite_source_with_sf2_override(
    source: &str,
    target_node: &str,
    lib_rel_path: &str,
    lib_hash: &str,
    inst_slug: &str,
    allowed_controls: &BTreeSet<String>,
) -> Result<(String, String, SourcePatchMap), PlaygroundError> {
    let doc = syntax::parse(source).map_err(|diags| error_from_diagnostics(source, &diags))?;
    let kit_nodes = collect_kit_node_ids(source, &doc);
    let mut all_inst_nodes: Vec<&syntax::Object> = doc
        .objects
        .values()
        .filter(|obj| obj.kind == "node" && obj.fields.contains_key("instrument"))
        .collect();
    all_inst_nodes.sort_by_key(|obj| obj.span.start);
    let melodic_nodes: Vec<&syntax::Object> = all_inst_nodes
        .iter()
        .copied()
        .filter(|obj| !kit_nodes.contains(&obj.id))
        .collect();
    if melodic_nodes.is_empty() {
        return Err(simple_error(
            "E_SF2_NODE",
            "no melodic instrument nodes found in this .maac score",
        ));
    }
    let trimmed_target = target_node.trim();
    let chosen = if trimmed_target.is_empty() {
        melodic_nodes[0]
    } else if kit_nodes.contains(trimmed_target) {
        return Err(simple_error(
            "E_SF2_NODE",
            format!(
                "drum kit node `{trimmed_target}` cannot be replaced with a melodic .sf2 instrument"
            ),
        ));
    } else {
        melodic_nodes
            .iter()
            .copied()
            .find(|obj| obj.id == trimmed_target)
            .ok_or_else(|| {
                simple_error(
                    "E_SF2_NODE",
                    format!("instrument node `{trimmed_target}` not found in score"),
                )
            })?
    };

    // Preserve polyphony voice count (default 16) and compatible params
    // supported by the emitted SF2 instrument (e.g. level/release, plus pan
    // when mono SF2 emits `control pan`; stereo SF2 omits `control pan`).
    let mut voices = 16u64;
    if let Some(cfg_field) = chosen.fields.get("config") {
        if let syntax::ValueKind::Record(entries) = &cfg_field.value.kind {
            if let Some(v_field) = entries.get("voices") {
                if let syntax::ValueKind::Number(rat) = &v_field.value.kind {
                    if let Ok(parsed) = rat.to_string().parse::<u64>() {
                        voices = parsed.clamp(4, 32);
                    }
                }
            }
        }
    }

    let mut preserved_params: Vec<(usize, String, String)> = Vec::new();
    let mut has_level = false;
    if let Some(params_field) = chosen.fields.get("params") {
        if let syntax::ValueKind::Record(entries) = &params_field.value.kind {
            for (name, field) in entries {
                if allowed_controls.contains(name)
                    && param_compatible_with_sf2_control(name, &field.value)
                {
                    let val_src = field.value.span.slice(source).trim();
                    if !val_src.is_empty() {
                        if name == "level" {
                            has_level = true;
                        }
                        preserved_params.push((
                            field.span.start,
                            name.clone(),
                            format!("{name} = {val_src};"),
                        ));
                    }
                }
            }
        }
    }
    preserved_params.sort_by_key(|(start, _, _)| *start);
    let mut param_parts: Vec<String> = Vec::with_capacity(preserved_params.len() + 1);
    if !has_level && allowed_controls.contains("level") {
        param_parts.push("level = 85/100;".to_owned());
    }
    param_parts.extend(preserved_params.into_iter().map(|(_, _, s)| s));

    let params_clause = if param_parts.is_empty() {
        String::new()
    } else {
        format!(" params = {{ {} }};", param_parts.join(" "))
    };
    let replacement_node = format!(
        "node {} {{ instrument = &__ext_sf2.{inst_slug}; config = {{ voices = {voices}; }};{params_clause} }}",
        chosen.id
    );

    let header_end = find_header_end(source).unwrap_or(0).min(chosen.span.start);
    let import_line =
        format!("\nimport __ext_sf2 {{ path = \"{lib_rel_path}\"; hash = \"{lib_hash}\"; }}\n");

    let mut patched =
        String::with_capacity(source.len() + import_line.len() + replacement_node.len());
    patched.push_str(&source[..header_end]);
    patched.push_str(&import_line);
    patched.push_str(&source[header_end..chosen.span.start]);
    let patched_node_start = patched.len();
    patched.push_str(&replacement_node);
    let patched_node_end = patched.len();
    patched.push_str(&source[chosen.span.end..]);

    let patch_map = SourcePatchMap {
        header_end,
        import_len: import_line.len(),
        orig_node_start: chosen.span.start,
        orig_node_end: chosen.span.end,
        patched_node_start,
        patched_node_end,
    };

    Ok((patched, chosen.id.clone(), patch_map))
}

struct EmittedSf2InlineBundle {
    library_rel_path: String,
    library_hash: String,
    instrument_name: String,
    lib_source: String,
    assets: BTreeMap<String, Vec<u8>>,
}

fn encode_float32_wav_bytes(samples: &[f32], rate_hz: u32, channels: u8) -> Vec<u8> {
    let ch = u16::from(channels.max(1));
    let data_bytes = (samples.len() * 4) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = rate_hz.saturating_mul(u32::from(ch)).saturating_mul(4);
    let block_align = ch.saturating_mul(4);
    let mut out = Vec::with_capacity(44 + samples.len() * 4);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&rate_hz.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let v = if s.is_finite() { s } else { 0.0_f32 };
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn sf2_normalize_channels(sample: &mut ImportedSample, target_ch: u8) {
    if sample.channels == target_ch {
        return;
    }
    if sample.channels == 1 && target_ch == 2 {
        let mut stereo = Vec::with_capacity(sample.samples.len() * 2);
        for &s in &sample.samples {
            stereo.push(s);
            stereo.push(s);
        }
        sample.samples = stereo;
        sample.channels = 2;
    } else if sample.channels == 2 && target_ch == 1 {
        let mut mono = Vec::with_capacity(sample.samples.len() / 2);
        for pair in sample.samples.as_chunks::<2>().0 {
            mono.push(0.5 * (pair[0] + pair[1]));
        }
        sample.samples = mono;
        sample.channels = 1;
    }
}

fn sf2_decimate_sample(sample: &mut ImportedSample, factor: usize) {
    if factor <= 1 {
        return;
    }
    let ch = usize::from(sample.channels.max(1));
    let frames = sample.frames();
    let new_frames = frames.div_ceil(factor).max(2);
    let mut out = Vec::with_capacity(new_frames * ch);
    for f in (0..frames).step_by(factor) {
        for c in 0..ch {
            out.push(sample.samples[f * ch + c]);
        }
    }
    sample.samples = out;
    sample.rate_hz = (sample.rate_hz / factor as u32).max(8_000);
    if let Some((a, b)) = sample.loop_range {
        let a2 = a / factor as u32;
        let b2 = (b / factor as u32).min(sample.frames() as u32);
        sample.loop_range = (b2 > a2 + 1).then_some((a2, b2));
    }
}

fn sf2_format_frac_seconds(secs: f32) -> String {
    let ms = (secs * 1000.0).round().max(1.0) as i64;
    format!("{ms}ms")
}

fn sf2_format_frac_unit(val: f32) -> String {
    let num = (val.clamp(0.0, 1.0) * 100.0).round() as i64;
    format!("{num}/100")
}

/// Build an inline MaaC SF2 library + WAV asset map directly without running
/// a separate throwaway `check_bundle_artifact_with_limits` pass (the caller
/// immediately validates and compiles the full bundle once via
/// `compile_bundle_artifact_with_limits`, avoiding duplicate WAV hashing and
/// decoding).
fn build_sf2_inline_bundle(
    mut inst: ImportedInstrument,
    slug_override: Option<&str>,
) -> EmittedSf2InlineBundle {
    const MAX_MAAC_SAMPLES: usize = 64;
    const MAX_MAAC_ZONES: usize = 128;
    const EMBEDDED_SAMPLE_VALUE_BUDGET: usize = 262_144;

    if inst.zones.len() > MAX_MAAC_ZONES {
        let step = inst.zones.len().div_ceil(MAX_MAAC_ZONES);
        inst.zones = inst.zones.iter().step_by(step).cloned().collect();
    }

    let mut used_old_to_new: BTreeMap<usize, usize> = BTreeMap::new();
    let mut kept_samples: Vec<ImportedSample> = Vec::new();
    let mut kept_zones: Vec<ImportedZone> = Vec::new();
    for z in &inst.zones {
        let new_idx = if let Some(&idx) = used_old_to_new.get(&z.sample_index) {
            idx
        } else if kept_samples.len() < MAX_MAAC_SAMPLES {
            let idx = kept_samples.len();
            kept_samples.push(inst.samples[z.sample_index].clone());
            used_old_to_new.insert(z.sample_index, idx);
            idx
        } else {
            let target_root = inst.samples[z.sample_index].root_midi;
            kept_samples
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.root_midi.abs_diff(target_root))
                .map(|(i, _)| i)
                .unwrap_or(0)
        };
        kept_zones.push(ImportedZone {
            sample_index: new_idx,
            ..z.clone()
        });
    }

    let raw_stereo_values: usize = kept_samples.iter().map(|s| s.frames() * 2).sum();
    let target_ch = if inst.channels == 2 && raw_stereo_values <= EMBEDDED_SAMPLE_VALUE_BUDGET {
        2u8
    } else {
        1u8
    };
    for s in &mut kept_samples {
        sf2_normalize_channels(s, target_ch);
    }

    let mut total_values: usize = kept_samples.iter().map(|s| s.samples.len()).sum();
    if total_values > EMBEDDED_SAMPLE_VALUE_BUDGET {
        let factor = total_values.div_ceil(EMBEDDED_SAMPLE_VALUE_BUDGET).min(4);
        for s in &mut kept_samples {
            sf2_decimate_sample(s, factor);
        }
        total_values = kept_samples.iter().map(|s| s.samples.len()).sum();
        if total_values > EMBEDDED_SAMPLE_VALUE_BUDGET {
            let max_per_sample = (EMBEDDED_SAMPLE_VALUE_BUDGET / kept_samples.len().max(1))
                .max(usize::from(target_ch) * 64);
            let max_frames = max_per_sample / usize::from(target_ch);
            for s in &mut kept_samples {
                if s.frames() > max_frames {
                    s.samples.truncate(max_frames * usize::from(target_ch));
                    if let Some((a, b)) = s.loop_range {
                        let b2 = b.min(max_frames as u32);
                        s.loop_range = (b2 > a + 1).then_some((a.min(b2.saturating_sub(1)), b2));
                    }
                }
            }
        }
    }

    if !kept_zones.is_empty() {
        let min_lo = kept_zones.iter().map(|z| z.low_key).min().unwrap_or(0);
        let max_hi = kept_zones.iter().map(|z| z.high_key).max().unwrap_or(127);
        if min_lo > 0 {
            for z in &mut kept_zones {
                if z.low_key == min_lo {
                    z.low_key = 0;
                }
            }
        }
        if max_hi < 127 {
            for z in &mut kept_zones {
                if z.high_key == max_hi {
                    z.high_key = 127;
                }
            }
        }
    }

    let slug = match slug_override {
        Some(raw) if !raw.trim().is_empty() => sanitize_maac_ident(raw),
        _ => inst.slug.clone(),
    };
    let lib_dir_rel = format!("imported/{slug}");
    let lib_rel_path = format!("{lib_dir_rel}/{slug}.maac");

    let mut bundle_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut sample_decls = String::new();
    for s in &kept_samples {
        let loop_clause = match s.loop_range {
            Some((a, b)) => format!(" loop = [{a}frame, {b}frame];"),
            None => String::new(),
        };
        let wav = encode_float32_wav_bytes(&s.samples, s.rate_hz, s.channels);
        let hash = sha256_digest(&wav);
        let rel_from_lib = format!("samples/{}.wav", s.id);
        let rel_from_root = format!("{lib_dir_rel}/{rel_from_lib}");
        bundle_assets.insert(rel_from_root, wav);
        sample_decls.push_str(&format!(
            "sample {} {{ path = \"{rel_from_lib}\"; hash = \"{hash}\"; root = key({});{loop_clause} }}\n",
            s.id, s.root_midi
        ));
    }

    let mut zone_entries = Vec::with_capacity(kept_zones.len());
    for z in &kept_zones {
        let sid = &kept_samples[z.sample_index].id;
        let vel_clause = if z.low_vel > 0 || z.high_vel < 127 {
            let v0 = sf2_format_frac_unit(f32::from(z.low_vel) / 127.0);
            let v1 = if z.high_vel >= 127 {
                "1".to_owned()
            } else {
                sf2_format_frac_unit((f32::from(z.high_vel) + 1.0).min(127.0) / 127.0)
            };
            format!(" velocity = [{v0}, {v1}];")
        } else {
            String::new()
        };
        zone_entries.push(format!(
            "      {{ sample = &{sid}; low = key({}); high = key({});{vel_clause} }}",
            z.low_key, z.high_key
        ));
    }

    let ch_clause = if target_ch == 2 { " channels = 2;" } else { "" };
    let release_str = sf2_format_frac_seconds(inst.release_s);
    let (pan_control, shared_stage) = if target_ch == 1 {
        (
            "           control pan { target = &stage.stereo.params.pan; default = 0; }\n",
            "           shared stage {\n\
             \x20            channels = 2;\n\
             \x20            output = &stereo:out;\n\
             \x20            node stereo { type = \"synth.pan/1\"; params = { pan = 0; }; }\n\
             \x20            connect input_stereo { from = &input:out; to = &stereo:in; }\n\
             \x20          }\n",
        )
    } else {
        ("", "")
    };
    let lib_source = format!(
        "maac 1;\n\
         // Imported from \"{}\" by MaaC\n\
         library {slug}_lib {{ version = \"1.0.0\"; }}\n\n\
         {sample_decls}\n\
         instrument {slug} {{\n\
           channels = 2;\n\
           control level {{ target = &v.smp.params.level; default = 8/10; }}\n\
           control release {{ target = &v.amp.params.release; default = {release_str}; }}\n\
         {pan_control}\
           voice v {{\n\
             channels = {target_ch};\n\
             amplitude = &amp;\n\
             output = &smp:out;\n\
             node amp {{ type = \"synth.adsr/1\"; params = {{ attack = {}; decay = {}; sustain = {}; release = {release_str}; }}; }}\n\
             node smp {{ type = \"synth.sample/1\"; config = {{{ch_clause} zones = [\n\
         {}\n\
             ]; }}; params = {{ level = 8/10; }}; }}\n\
           }}\n\
         {shared_stage}\
         }}\n",
        inst.name.replace('"', "'"),
        sf2_format_frac_seconds(inst.attack_s),
        sf2_format_frac_seconds(inst.decay_s),
        sf2_format_frac_unit(inst.sustain),
        zone_entries.join(",\n")
    );
    let library_hash = sha256_digest(lib_source.as_bytes());
    EmittedSf2InlineBundle {
        library_rel_path: lib_rel_path,
        library_hash,
        instrument_name: slug,
        lib_source,
        assets: bundle_assets,
    }
}

/// Parse one `(bank, program)` preset from an uploaded `.sf2` SoundFont in pure
/// Rust, swap it onto `target_node` in `source`, compile in memory, and render
/// 48 kHz stereo PCM (updating the cached render buffer for instant WAV/OGG export).
fn sf2_render_override_to_cache(
    source: &str,
    sf2_bytes: &[u8],
    bank: u16,
    program: u16,
    target_node: &str,
    loop_wrap: bool,
    run_analyze: bool,
) -> Result<RenderMeta, PlaygroundError> {
    let limits = wasm_plan_limits();
    let inst = sf2::parse_sf2_preset_bytes(sf2_bytes, bank, program, "ext_sf2")
        .map_err(|msg| simple_error("E_SF2", msg))?;
    let emitted = build_sf2_inline_bundle(inst, Some("ext_sf2"));

    let allowed_controls =
        emitted_instrument_controls(&emitted.lib_source, &emitted.instrument_name);
    let (patched_source, _chosen_node, patch_map) = rewrite_source_with_sf2_override(
        source,
        target_node,
        &emitted.library_rel_path,
        &emitted.library_hash,
        &emitted.instrument_name,
        &allowed_controls,
    )?;

    let mut sources = BTreeMap::new();
    sources.insert("playground.maac".into(), patched_source.clone());
    sources.insert(emitted.library_rel_path, emitted.lib_source);
    let bundle = SourceBundle {
        entry: "playground.maac".into(),
        sources,
        assets: emitted.assets,
    };

    emit_progress(0, 1, PROGRESS_PHASE_COMPILE, 0, 0);
    let plan = compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
        .map_err(|diags| error_from_patched_diagnostics(source, patch_map, &diags))?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let channels = output.channels;
    let total_frames = output.total_frames;
    let score_frames = export::score_loop_frames_artifact(&plan, &limits).unwrap_or(total_frames);
    let doc = syntax::parse(&patched_source).ok();
    let meter = doc.as_ref().and_then(analyze::meter_of);
    let total_bars = score_bar_count(&plan, meter.as_ref());
    let (notes, hits) = plan.note_and_hit_counts();
    let regions: Vec<RegionMeta> = plan
        .region_frame_ranges(&limits)
        .map_err(|err| simple_error(&err.code, err.message))?
        .into_iter()
        .map(|(id, sf, ef)| RegionMeta {
            id,
            start_frame: sf,
            end_frame: ef,
            start_seconds: round3(sf as f64 / f64::from(rate)),
            end_seconds: round3(ef as f64 / f64::from(rate)),
        })
        .collect();

    // Free old render/result buffers BEFORE allocating new SF2 PCM buffers.
    clear_last_result();
    clear_cached_render();

    let (analysis, pcm_f64) = if run_analyze {
        let opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            ..AnalyzeOptions::default()
        };
        let (report, pcm) = analyze::analyze_artifact_with_pcm_progress(
            &plan,
            meter.as_ref(),
            &opts,
            loop_wrap,
            &limits,
            |done, total| {
                emit_progress(
                    done,
                    total,
                    PROGRESS_PHASE_RENDER,
                    bar_index_for_frame(done, score_frames, total_bars),
                    total_bars,
                );
            },
        )
        .map_err(|err| simple_error(err.code, err.message))?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_FINALIZE,
            total_bars,
            total_bars,
        );
        let output_src = report.sources.first();
        let summary_an = AnalysisSummary {
            integrated_lufs: output_src.and_then(|s| s.whole.integrated_lufs),
            true_peak_dbtp: output_src.and_then(|s| s.whole.true_peak_dbtp),
            rms_dbfs: output_src.and_then(|s| s.whole.rms_dbfs),
            crest_db: output_src.and_then(|s| s.whole.crest_db),
            clipped_samples: output_src.map_or(0, |s| s.whole.clipped_samples),
            stereo_correlation: output_src
                .and_then(|s| s.whole.stereo.as_ref())
                .and_then(|st| st.correlation),
            band_centers_hz: report.band_centers_hz,
            bands_db: output_src
                .map(|s| s.whole.bands_db.clone())
                .unwrap_or_default(),
            findings: report.findings,
            sources: report
                .sources
                .iter()
                .filter(|s| s.role == "output" || s.role == "stem" || s.role == "bus")
                .take(12)
                .map(|s| SourceSummary {
                    port: s.port.clone(),
                    role: s.role,
                    integrated_lufs: s.whole.integrated_lufs,
                    true_peak_dbtp: s.whole.true_peak_dbtp,
                })
                .collect(),
        };
        (Some(summary_an), pcm)
    } else {
        let pcm =
            render_pcm_for_plan_with_progress(&plan, loop_wrap, &limits, score_frames, total_bars)?;
        emit_progress(
            total_frames,
            total_frames,
            PROGRESS_PHASE_FINALIZE,
            total_bars,
            total_bars,
        );
        (None, pcm)
    };

    let frames = (pcm_f64.len() / usize::from(channels)) as u64;
    let meta = RenderMeta {
        ok: true,
        sample_rate_hz: rate,
        channels,
        frames,
        score_frames,
        total_frames,
        seconds: round3(frames as f64 / f64::from(rate)),
        loop_wrapped: loop_wrap,
        notes,
        hits,
        regions,
        analysis,
    };

    // Cache the SF2-rendered buffer so WAV/OGG export can download it directly.
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    bank.hash(&mut hasher);
    program.hash(&mut hasher);
    target_node.hash(&mut hasher);
    emitted.library_hash.hash(&mut hasher);
    let combined_hash = hasher.finish();
    let pcm_f64 = Rc::new(pcm_f64);
    CACHED_RENDER.with(|cell| {
        *cell.borrow_mut() = Some(CachedRender {
            source_hash: combined_hash,
            loop_wrap,
            sample_rate_hz: rate,
            channels,
            pcm_f64,
        });
    });

    Ok(meta)
}

pub fn sf2_render_override_inner(
    source: &str,
    sf2_bytes: &[u8],
    bank: u16,
    program: u16,
    target_node: &str,
    loop_wrap: bool,
    run_analyze: bool,
) -> Result<(RenderMeta, Vec<f64>), PlaygroundError> {
    let meta = sf2_render_override_to_cache(
        source,
        sf2_bytes,
        bank,
        program,
        target_node,
        loop_wrap,
        run_analyze,
    )?;
    let pcm = CACHED_RENDER.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|c| c.pcm_f64.as_ref().clone())
            .unwrap_or_default()
    });
    Ok((meta, pcm))
}

/// Export the most recently rendered audio buffer (including `.sf2`-overridden mixes)
/// to WAV PCM16 (`0`), WAV Float32 (`1`), or Ogg Vorbis (`2`).
pub fn export_cached_audio_inner(format_code: u32) -> Result<Vec<u8>, PlaygroundError> {
    clear_last_result();
    CACHED_RENDER.with(|cell| {
        let guard = cell.borrow();
        let cached = guard
            .as_ref()
            .ok_or_else(|| simple_error("E_NO_RENDER", "render a score first before exporting"))?;
        let rate = cached.sample_rate_hz;
        let channels = cached.channels;
        let loop_wrap = cached.loop_wrap;
        let pcm = cached.pcm_f64.as_slice();
        match format_code {
            0 => {
                let (bytes, _) = export::encode_f64_buffer_to_wav_bytes(
                    rate,
                    channels,
                    WavFormat::Pcm16,
                    pcm,
                    loop_wrap,
                )
                .map_err(|err| simple_error(err.code(), err.to_string()))?;
                Ok(bytes)
            }
            1 => {
                let (bytes, _) = export::encode_f64_buffer_to_wav_bytes(
                    rate,
                    channels,
                    WavFormat::Float32,
                    pcm,
                    loop_wrap,
                )
                .map_err(|err| simple_error(err.code(), err.to_string()))?;
                Ok(bytes)
            }
            _ => {
                let (bytes, _) =
                    export::encode_f64_buffer_to_ogg_bytes(rate, channels, pcm, loop_wrap)
                        .map_err(|err| simple_error(err.code(), err.to_string()))?;
                Ok(bytes)
            }
        }
    })
}

fn gm_drum_note_for_key(key: &str) -> u8 {
    match key.to_ascii_lowercase().as_str() {
        "kick" | "bd" => 36,
        "rim" | "sidestick" => 37,
        "snare" | "sd" => 38,
        "clap" => 39,
        "hat" | "closed_hat" | "ch" => 42,
        "open_hat" | "oh" => 46,
        "crash" => 49,
        "ride" => 51,
        "tom" | "mid_tom" => 47,
        "low_tom" => 45,
        "hi_tom" => 50,
        _ => 42,
    }
}

fn rational_to_f64(r: &maac::Rational) -> f64 {
    let s = r.to_string();
    if let Some((n, d)) = s.split_once('/') {
        let nf: f64 = n.parse().unwrap_or(0.0);
        let df: f64 = d.parse().unwrap_or(1.0);
        if df != 0.0 {
            nf / df
        } else {
            0.0
        }
    } else {
        s.parse().unwrap_or(0.0)
    }
}

/// Clamp a MIDI Note-On / Note-Off pair so `off_s` stays strictly within
/// `[on_s, loop_seconds - 0.001]` (and `round3(off_s) <= round3(loop_seconds) - 0.001`)
/// so cycle N's Note-Off can never cross the loop boundary and cut off cycle N+1's downbeat.
fn clamp_midi_note_window(on_s: f64, raw_off_s: f64, loop_seconds: f64) -> (f64, f64) {
    let max_off = (loop_seconds.min(round3(loop_seconds)) - 0.001).max(0.0);
    let max_on = (max_off - 0.001).max(0.0);
    let clamped_on = on_s.clamp(0.0, max_on);
    let preferred_off = raw_off_s
        .min((loop_seconds - 0.005).max(0.0))
        .max(clamped_on + 0.01);
    let clamped_off = preferred_off.min(max_off).max(clamped_on);
    (clamped_on, clamped_off)
}

/// Compile `source` into exact time-stamped MIDI note/hit events per track for
/// live browser Web MIDI Out (routing to native DAW VST3/CLAP/AUv2 plugins) and
/// WAM2 WebAudio Module synth plugins.
pub fn midi_schedule_inner(source: &str) -> Result<MidiSchedulePayload, PlaygroundError> {
    let (_bundle, plan, limits) = compile_source(source)?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let loop_frames =
        export::score_loop_frames_artifact(&plan, &limits).unwrap_or(output.total_frames);
    let loop_seconds = loop_frames as f64 / f64::from(rate);

    let events = plan
        .query_events_score_window_with_limits(&output.score_start_q, &output.score_end_q, &limits)
        .map_err(|err| simple_error(&err.code, err.message))?;

    type NodeMidiEvents = (bool, Vec<(f64, u8, u8, u8, u8)>);
    let mut per_node: BTreeMap<String, NodeMidiEvents> = BTreeMap::new();
    for ev in &events {
        let entry = per_node
            .entry(ev.target.node.clone())
            .or_insert_with(|| (false, Vec::new()));
        let on_s = ev.on_frame as f64 / f64::from(rate);
        match &ev.kind {
            EventKind::Note {
                pitch_hz, velocity, ..
            } => {
                let midi = (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                    .round()
                    .clamp(0.0, 127.0) as u8;
                let vel = (rational_to_f64(velocity).clamp(0.0, 1.0) * 127.0)
                    .round()
                    .clamp(1.0, 127.0) as u8;
                let raw_off = ev
                    .off_frame
                    .map(|f| f as f64 / f64::from(rate))
                    .unwrap_or(on_s + 0.25);
                let (clamped_on, clamped_off) = clamp_midi_note_window(on_s, raw_off, loop_seconds);
                entry.1.push((clamped_on, 1, 0x90, midi, vel));
                entry.1.push((clamped_off, 0, 0x80, midi, 0));
            }
            EventKind::Hit { key, velocity, .. } => {
                entry.0 = true;
                let midi = gm_drum_note_for_key(key);
                let vel = (rational_to_f64(velocity).clamp(0.0, 1.0) * 127.0)
                    .round()
                    .clamp(1.0, 127.0) as u8;
                let (clamped_on, clamped_off) =
                    clamp_midi_note_window(on_s, on_s + 0.08, loop_seconds);
                entry.1.push((clamped_on, 1, 0x90, midi, vel));
                entry.1.push((clamped_off, 0, 0x80, midi, 0));
            }
            EventKind::Message { .. } => {}
        }
    }

    let mut next_ch = 0u8;
    let mut tracks = Vec::with_capacity(per_node.len());
    for (node, (is_drum, mut evs)) in per_node {
        let ch = if is_drum {
            9
        } else {
            if next_ch == 9 {
                next_ch += 1;
            }
            let c = next_ch % 16;
            next_ch = (next_ch + 1) % 16;
            c
        };
        evs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let packed: Vec<[f64; 4]> = evs
            .into_iter()
            .map(|(t, _ord, base_st, d1, d2)| {
                [
                    round3(t),
                    f64::from(base_st | ch),
                    f64::from(d1),
                    f64::from(d2),
                ]
            })
            .collect();
        tracks.push(MidiScheduleTrack {
            node,
            channel: ch,
            is_drum,
            events: packed,
        });
    }

    Ok(MidiSchedulePayload {
        ok: true,
        sample_rate_hz: rate,
        loop_seconds: round3(loop_seconds),
        tracks,
    })
}

// ---------------------------------------------------------------------------
// C-ABI WASM exports
// ---------------------------------------------------------------------------

fn store_result(bytes: Vec<u8>) -> i32 {
    LAST_RESULT.with(|cell| {
        *cell.borrow_mut() = bytes;
    });
    0
}

fn store_error(err: PlaygroundError) -> i32 {
    let json = serde_json::to_vec(&err).unwrap_or_else(|_| {
        b"{\"ok\":false,\"code\":\"E_INTERNAL\",\"message\":\"serialization error\"}".to_vec()
    });
    LAST_RESULT.with(|cell| {
        *cell.borrow_mut() = json;
    });
    1
}

/// # Safety
/// `ptr` must be valid for reads of `len` bytes from linear memory.
unsafe fn read_utf8(ptr: *const u8, len: usize) -> Result<String, PlaygroundError> {
    if len == 0 {
        return Ok(String::new());
    }
    if ptr.is_null() {
        return Err(simple_error("E_ABI", "null input pointer"));
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|err| simple_error("E_UTF8", format!("invalid UTF-8 input: {err}")))
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let size = len.max(1);
    let Ok(layout) = Layout::from_size_align(size, 1) else {
        return std::ptr::null_mut();
    };
    unsafe { std_alloc(layout) }
}

/// # Safety
/// `ptr` must have been allocated by `alloc(len)` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let size = len.max(1);
    if let Ok(layout) = Layout::from_size_align(size, 1) {
        unsafe { std_dealloc(ptr, layout) };
    }
}

#[no_mangle]
pub extern "C" fn result_ptr() -> *const u8 {
    LAST_RESULT.with(|cell| cell.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn result_len() -> usize {
    LAST_RESULT.with(|cell| cell.borrow().len())
}

#[no_mangle]
pub extern "C" fn maac_clear_result() {
    clear_last_result();
}

#[no_mangle]
pub extern "C" fn maac_version() -> i32 {
    let payload = format!("{{\"version\":\"{}\"}}", env!("CARGO_PKG_VERSION"));
    store_result(payload.into_bytes())
}

#[no_mangle]
pub extern "C" fn maac_templates_json() -> i32 {
    match serde_json::to_vec(&templates_payload()) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(simple_error("E_JSON", err.to_string())),
    }
}

/// # Safety
/// `src_ptr` must point to `src_len` readable UTF-8 bytes.
#[no_mangle]
pub unsafe extern "C" fn maac_compile_and_render(
    src_ptr: *const u8,
    src_len: usize,
    loop_wrap: u32,
    run_analyze: u32,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match compile_and_render_to_cache(&source, loop_wrap != 0, run_analyze != 0) {
        Ok(meta) => match serde_json::to_vec(&meta) {
            Ok(meta_json) => {
                let packed = CACHED_RENDER.with(|cell| {
                    let guard = cell.borrow();
                    let pcm = guard.as_ref().map(|c| c.pcm_f64.as_slice()).unwrap_or(&[]);
                    pack_meta_and_pcm(&meta_json, pcm)
                });
                store_result(packed)
            }
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr` must point to `src_len` readable UTF-8 bytes.
#[no_mangle]
pub unsafe extern "C" fn maac_export_wav(
    src_ptr: *const u8,
    src_len: usize,
    format_code: u32,
    loop_wrap: u32,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    let format = if format_code == 0 {
        WavFormat::Pcm16
    } else {
        WavFormat::Float32
    };
    match export_wav_inner(&source, format, loop_wrap != 0) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr` must point to `src_len` readable UTF-8 bytes.
#[no_mangle]
pub unsafe extern "C" fn maac_export_ogg(
    src_ptr: *const u8,
    src_len: usize,
    loop_wrap: u32,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match export_ogg_inner(&source, loop_wrap != 0) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr` must point to `src_len` readable UTF-8 bytes.
#[no_mangle]
pub unsafe extern "C" fn maac_export_midi(src_ptr: *const u8, src_len: usize) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match export_midi_inner(&source) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `mid_ptr`/`mid_len` and `name_ptr`/`name_len` must be valid readable slices.
#[no_mangle]
pub unsafe extern "C" fn maac_import_midi(
    mid_ptr: *const u8,
    mid_len: usize,
    name_ptr: *const u8,
    name_len: usize,
) -> i32 {
    if mid_ptr.is_null() || mid_len == 0 {
        return store_error(simple_error("E_MIDI", "empty MIDI input"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(mid_ptr, mid_len) };
    let name = match unsafe { read_utf8(name_ptr, name_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match import_midi_inner(bytes, &name) {
        Ok(payload) => match serde_json::to_vec(&payload) {
            Ok(json) => store_result(json),
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr`/`src_len` and `reg_ptr`/`reg_len` must be valid readable UTF-8 slices.
#[no_mangle]
pub unsafe extern "C" fn maac_render_sfx_clip(
    src_ptr: *const u8,
    src_len: usize,
    reg_ptr: *const u8,
    reg_len: usize,
    variation_index: u32,
    format_code: u32,
    trim_silence: u32,
    pitch_jitter_cents: f64,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    let region = match unsafe { read_utf8(reg_ptr, reg_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    let region_opt = if region.is_empty() {
        None
    } else {
        Some(region.as_str())
    };
    match render_sfx_clip_inner(
        &source,
        region_opt,
        variation_index,
        format_code,
        trim_silence != 0,
        pitch_jitter_cents,
    ) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr`/`src_len` and `regs_ptr`/`regs_len` must be valid readable UTF-8 slices.
#[no_mangle]
pub unsafe extern "C" fn maac_render_sfx_bank(
    src_ptr: *const u8,
    src_len: usize,
    regs_ptr: *const u8,
    regs_len: usize,
    variation_index: u32,
    trim_silence: u32,
    pitch_jitter_cents: f64,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    let regs_csv = match unsafe { read_utf8(regs_ptr, regs_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    let regions: Vec<String> = regs_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    match render_sfx_bank_inner(
        &source,
        &regions,
        variation_index,
        trim_silence != 0,
        pitch_jitter_cents,
    ) {
        Ok((payload, pcm)) => match serde_json::to_vec(&payload) {
            Ok(meta_json) => store_result(pack_meta_and_pcm(&meta_json, &pcm)),
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr`/`src_len` must be a valid readable UTF-8 slice.
#[no_mangle]
pub unsafe extern "C" fn maac_list_instrument_nodes(src_ptr: *const u8, src_len: usize) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match list_instrument_nodes_inner(&source) {
        Ok(payload) => match serde_json::to_vec(&payload) {
            Ok(json) => store_result(json),
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `sf2_ptr`/`sf2_len` must be a valid readable byte slice.
#[no_mangle]
pub unsafe extern "C" fn maac_sf2_list_presets(sf2_ptr: *const u8, sf2_len: usize) -> i32 {
    if sf2_ptr.is_null() || sf2_len == 0 {
        return store_error(simple_error("E_SF2", "empty .sf2 input"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(sf2_ptr, sf2_len) };
    match sf2_list_presets_inner(bytes) {
        Ok(payload) => match serde_json::to_vec(&payload) {
            Ok(json) => store_result(json),
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr`/`src_len`, `sf2_ptr`/`sf2_len`, and `node_ptr`/`node_len` must be valid readable slices.
#[no_mangle]
pub unsafe extern "C" fn maac_sf2_render_override(
    src_ptr: *const u8,
    src_len: usize,
    sf2_ptr: *const u8,
    sf2_len: usize,
    bank: u32,
    program: u32,
    node_ptr: *const u8,
    node_len: usize,
    loop_wrap: u32,
    run_analyze: u32,
) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    if sf2_ptr.is_null() || sf2_len == 0 {
        return store_error(simple_error("E_SF2", "empty .sf2 input"));
    }
    let sf2_bytes = unsafe { std::slice::from_raw_parts(sf2_ptr, sf2_len) };
    let target_node = match unsafe { read_utf8(node_ptr, node_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match sf2_render_override_to_cache(
        &source,
        sf2_bytes,
        bank as u16,
        program as u16,
        &target_node,
        loop_wrap != 0,
        run_analyze != 0,
    ) {
        Ok(meta) => match serde_json::to_vec(&meta) {
            Ok(meta_json) => {
                let packed = CACHED_RENDER.with(|cell| {
                    let guard = cell.borrow();
                    let pcm = guard.as_ref().map(|c| c.pcm_f64.as_slice()).unwrap_or(&[]);
                    pack_meta_and_pcm(&meta_json, pcm)
                });
                store_result(packed)
            }
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

#[no_mangle]
pub extern "C" fn maac_export_cached_audio(format_code: u32) -> i32 {
    match export_cached_audio_inner(format_code) {
        Ok(bytes) => store_result(bytes),
        Err(err) => store_error(err),
    }
}

/// # Safety
/// `src_ptr`/`src_len` must be a valid readable UTF-8 slice.
#[no_mangle]
pub unsafe extern "C" fn maac_midi_schedule_json(src_ptr: *const u8, src_len: usize) -> i32 {
    let source = match unsafe { read_utf8(src_ptr, src_len) } {
        Ok(s) => s,
        Err(e) => return store_error(e),
    };
    match midi_schedule_inner(&source) {
        Ok(payload) => match serde_json::to_vec(&payload) {
            Ok(json) => store_result(json),
            Err(err) => store_error(simple_error("E_JSON", err.to_string())),
        },
        Err(err) => store_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_templates_compile_and_render_with_analysis() {
        let templates = templates_payload();
        assert_eq!(templates.len(), 10);
        for tpl in &templates {
            let (meta, pcm) =
                compile_and_render_inner(tpl.source, true, true).unwrap_or_else(|e| {
                    panic!("template `{}` failed: {} {}", tpl.id, e.code, e.message)
                });
            assert!(meta.ok);
            assert!(meta.frames > 0);
            assert!(!pcm.is_empty());
            assert!(meta.analysis.is_some());
        }
    }

    #[test]
    fn wav_ogg_midi_roundtrip_and_sfx_slice_work_in_memory() {
        let templates = templates_payload();
        let hello = templates.iter().find(|t| t.id == "hello").unwrap();

        let (meta, _pcm) = compile_and_render_inner(hello.source, true, true).unwrap();
        assert!(meta.loop_wrapped);

        let wav = export_wav_inner(hello.source, WavFormat::Float32, true).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert!(wav.windows(4).any(|w| w == b"smpl"));

        let ogg = export_ogg_inner(hello.source, true).unwrap();
        assert_eq!(&ogg[0..4], b"OggS");
        assert!(ogg.windows(11).any(|w| w == b"LOOPSTART=0"));

        let mid = export_midi_inner(hello.source).unwrap();
        assert_eq!(&mid[0..4], b"MThd");

        let reimported = import_midi_inner(&mid, "hello_roundtrip").unwrap();
        assert!(reimported.ok);
        assert!(reimported.note_count > 0);
        let (re_meta, _) = compile_and_render_inner(&reimported.source, false, false).unwrap();
        assert!(re_meta.frames > 0);

        let sfx = templates.iter().find(|t| t.id == "sfx-pack").unwrap();
        let clip_preview =
            render_sfx_clip_inner(sfx.source, Some("coin"), 1, 0, true, 35.0).unwrap();
        assert!(clip_preview.len() > 8);
        let clip_ogg = render_sfx_clip_inner(sfx.source, Some("coin"), 1, 1, true, 35.0).unwrap();
        assert_eq!(&clip_ogg[0..4], b"OggS");
    }

    #[test]
    fn town_loop_and_holiday_compile_and_export_cleanly() {
        for (name, src) in [
            ("town-loop", TOWN_LOOP_BASE),
            ("town-holiday", TOWN_LOOP_HOLIDAY),
            ("lofi-cafe", LOFI_CAFE_LOOP),
            ("cyber-synth", CYBER_SYNTH_LOOP),
            ("epic-orchestra", EPIC_ORCHESTRA_LOOP),
        ] {
            let (meta, pcm) = compile_and_render_inner(src, true, true)
                .unwrap_or_else(|e| panic!("{name} failed: {} {}", e.code, e.message));
            assert!(meta.ok && meta.loop_wrapped && !pcm.is_empty());
            let analysis = meta.analysis.expect("analysis");
            assert!(
                !analysis.findings.iter().any(|f| f.severity == "error"),
                "{name} had error findings: {:?}",
                analysis.findings
            );
            if name == "town-loop" || name == "lofi-cafe" {
                let ogg = export_ogg_inner(src, true).unwrap();
                assert_eq!(&ogg[0..4], b"OggS");
                assert!(ogg.windows(11).any(|w| w == b"LOOPSTART=0"));
            }
        }
    }

    #[test]
    fn syntax_error_reports_exact_line_and_column() {
        let bad = "maac 1;\nproject p { broken = ; }\n";
        let err = compile_and_render_inner(bad, false, false).unwrap_err();
        assert!(!err.ok);
        assert_eq!(err.line, Some(2));
        assert!(err.col.is_some());
    }

    fn build_test_sf2() -> Vec<u8> {
        let write_chunk = |buf: &mut Vec<u8>, id: &[u8; 4], body: &[u8]| {
            buf.extend_from_slice(id);
            buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
            buf.extend_from_slice(body);
            if body.len() % 2 == 1 {
                buf.push(0);
            }
        };
        let write_list = |buf: &mut Vec<u8>, lt: &[u8; 4], body: &[u8]| {
            let mut inner = Vec::with_capacity(4 + body.len());
            inner.extend_from_slice(lt);
            inner.extend_from_slice(body);
            write_chunk(buf, b"LIST", &inner);
        };
        let mut smpl_bytes = Vec::new();
        for i in 0..2400 {
            let s = ((std::f64::consts::TAU * 440.0 * i as f64 / 24_000.0).sin() * 20000.0) as i16;
            smpl_bytes.extend_from_slice(&s.to_le_bytes());
        }
        let mut sdta = Vec::new();
        write_chunk(&mut sdta, b"smpl", &smpl_bytes);

        let mut phdr = Vec::new();
        let mut rec = [0u8; 38];
        rec[..11].copy_from_slice(b"Grand Piano");
        phdr.extend_from_slice(&rec);
        let mut eop = [0u8; 38];
        eop[..3].copy_from_slice(b"EOP");
        eop[24..26].copy_from_slice(&1u16.to_le_bytes());
        phdr.extend_from_slice(&eop);

        let mut pbag = Vec::new();
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pbag.extend_from_slice(&1u16.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());

        let mut pgen = Vec::new();
        pgen.extend_from_slice(&41u16.to_le_bytes());
        pgen.extend_from_slice(&0u16.to_le_bytes());

        let mut inst = Vec::new();
        let mut irec = [0u8; 22];
        irec[..5].copy_from_slice(b"Piano");
        inst.extend_from_slice(&irec);
        let mut eoi = [0u8; 22];
        eoi[..3].copy_from_slice(b"EOI");
        eoi[20..22].copy_from_slice(&1u16.to_le_bytes());
        inst.extend_from_slice(&eoi);

        let mut ibag = Vec::new();
        ibag.extend_from_slice(&0u16.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());
        ibag.extend_from_slice(&3u16.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());

        let mut igen = Vec::new();
        igen.extend_from_slice(&43u16.to_le_bytes());
        igen.extend_from_slice(&(127u16 << 8).to_le_bytes());
        igen.extend_from_slice(&54u16.to_le_bytes());
        igen.extend_from_slice(&1u16.to_le_bytes());
        igen.extend_from_slice(&53u16.to_le_bytes());
        igen.extend_from_slice(&0u16.to_le_bytes());

        let mut shdr = Vec::new();
        let mut srec = [0u8; 46];
        srec[..6].copy_from_slice(b"A4Tone");
        srec[24..28].copy_from_slice(&2400u32.to_le_bytes());
        srec[28..32].copy_from_slice(&200u32.to_le_bytes());
        srec[32..36].copy_from_slice(&1800u32.to_le_bytes());
        srec[36..40].copy_from_slice(&24_000u32.to_le_bytes());
        srec[40] = 69;
        srec[44..46].copy_from_slice(&1u16.to_le_bytes());
        shdr.extend_from_slice(&srec);
        let mut eos = [0u8; 46];
        eos[..3].copy_from_slice(b"EOS");
        shdr.extend_from_slice(&eos);

        let mut pdta = Vec::new();
        write_chunk(&mut pdta, b"phdr", &phdr);
        write_chunk(&mut pdta, b"pbag", &pbag);
        write_chunk(&mut pdta, b"pgen", &pgen);
        write_chunk(&mut pdta, b"inst", &inst);
        write_chunk(&mut pdta, b"ibag", &ibag);
        write_chunk(&mut pdta, b"igen", &igen);
        write_chunk(&mut pdta, b"shdr", &shdr);

        let mut body = Vec::new();
        body.extend_from_slice(b"sfbk");
        write_list(&mut body, b"sdta", &sdta);
        write_list(&mut body, b"pdta", &pdta);
        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn sf2_browser_override_and_midi_schedule_work_end_to_end() {
        let sf2_bytes = build_test_sf2();
        let listed = sf2_list_presets_inner(&sf2_bytes).expect("list sf2 presets");
        assert!(listed.ok && listed.presets.len() == 1);
        assert_eq!(listed.presets[0].name, "Grand Piano");

        let nodes = list_instrument_nodes_inner(LOFI_CAFE_LOOP).expect("list nodes");
        assert!(nodes.nodes.contains(&"guitar".to_owned()));
        assert!(nodes.nodes.contains(&"keys".to_owned()));

        // Swap SF2 onto `guitar` (which had custom `brightness` & `pan` params!)
        let (meta, pcm) =
            sf2_render_override_inner(LOFI_CAFE_LOOP, &sf2_bytes, 0, 0, "guitar", true, false)
                .expect("render sf2 override on lofi guitar");
        assert!(meta.ok && meta.frames > 0 && !pcm.is_empty());
        let peak = pcm.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
        assert!(peak > 0.05, "expected audible SF2 override mix, got {peak}");

        // Export cached SF2 render to OGG!
        let ogg = export_cached_audio_inner(2).expect("export cached ogg");
        assert_eq!(&ogg[0..4], b"OggS");

        // Verify live MIDI schedule JSON for Web MIDI Out / WAM2 plugins
        let sched = midi_schedule_inner(LOFI_CAFE_LOOP).expect("midi schedule");
        assert!(sched.ok);
        assert!((sched.loop_seconds - 10.667).abs() < 0.01);
        assert!(sched
            .tracks
            .iter()
            .any(|t| t.node == "keys" && !t.events.is_empty()));
        assert!(sched
            .tracks
            .iter()
            .any(|t| t.node == "drums" && t.is_drum && t.channel == 9));
    }

    #[test]
    fn list_instrument_nodes_excludes_builtin_and_local_kits() {
        let lofi_nodes = list_instrument_nodes_inner(LOFI_CAFE_LOOP).expect("list lofi nodes");
        assert!(lofi_nodes.nodes.contains(&"guitar".to_owned()));
        assert!(lofi_nodes.nodes.contains(&"keys".to_owned()));
        assert!(
            !lofi_nodes.nodes.contains(&"drums".to_owned()),
            "builtin kit node `drums` must be excluded: {:?}",
            lofi_nodes.nodes
        );

        let town_nodes = list_instrument_nodes_inner(TOWN_LOOP_BASE).expect("list town nodes");
        assert!(town_nodes.nodes.contains(&"piano".to_owned()));
        assert!(
            !town_nodes.nodes.contains(&"drums".to_owned()),
            "town kit node `drums` must be excluded: {:?}",
            town_nodes.nodes
        );

        let local_kit_src = r#"maac 1;
project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &t;
  meter = &m;
  output = &mix:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
instrument custom_kit {
  channels = 2;
  piece k { instrument = &studio.kick; key = "kick"; gate = 100ms; }
}
node mykit { instrument = &custom_kit; }
node keys  { instrument = &studio.piano; config = { voices = 8; }; }
node mix   { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &mykit:out; to = &mix:in; }
connect c2 { from = &keys:out;  to = &mix:in; }
"#;
        let nodes = list_instrument_nodes_inner(local_kit_src).expect("list custom kit score");
        assert_eq!(nodes.nodes, vec!["keys".to_owned()]);

        // Targeting a kit node explicitly in SF2 override must return E_SF2_NODE.
        let sf2_bytes = build_test_sf2();
        let err = sf2_render_override_inner(TOWN_LOOP_BASE, &sf2_bytes, 0, 0, "drums", true, false)
            .unwrap_err();
        assert_eq!(err.code, "E_SF2_NODE");
    }

    #[test]
    fn sf2_rewrite_handles_leading_comments_whitespace_params_and_stereo_controls() {
        let src = r#"// Leading comment mentioning maac 1; inside comment!
/* Another block comment with maac 1; inside */
maac   1  ;

project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &t;
  meter = &m;
  output = &lead:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import acoustic { builtin = "std/acoustic/1.0.0"; }

node lead {
  instrument = &acoustic.nylon_guitar;
  config = { voices = 8; };
  params = { level = 0.65; brightness = 3200Hz; release = 420ms; pan = 0.25; };
}

pattern mel {
  length = 4q;
  note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.7; }
}
track tr { target = &lead:events; }
place pl { pattern = &mel; track = &tr; at = 0q; }
"#;

        // Mono SF2 controls include `level`, `release`, and `pan`.
        let mono_controls: BTreeSet<String> = ["level", "release", "pan"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (patched_mono, chosen, _map) = rewrite_source_with_sf2_override(
            src,
            "lead",
            "imported/ext_sf2/ext_sf2.maac",
            "sha256:0000",
            "ext_sf2",
            &mono_controls,
        )
        .expect("rewrite mono");
        assert_eq!(chosen, "lead");
        // Import MUST appear after the real `maac   1  ;`, NOT inside the leading comments.
        let real_header_pos = patched_mono.find("maac   1  ;").expect("real header");
        let import_pos = patched_mono.find("import __ext_sf2").expect("import line");
        assert!(
            import_pos > real_header_pos,
            "import inserted before real header:\n{patched_mono}"
        );
        // Preserves compatible params (`level`, `release`, `pan`) and drops `brightness`.
        assert!(patched_mono.contains("level = 0.65;"));
        assert!(patched_mono.contains("release = 420ms;"));
        assert!(patched_mono.contains("pan = 0.25;"));
        assert!(!patched_mono.contains("brightness"));
        // Verify rewritten syntax parses cleanly.
        syntax::parse(&patched_mono).expect("patched mono parses cleanly");

        // Stereo SF2 omits `control pan`: rewrite must preserve `level` & `release` and omit `pan`.
        let stereo_controls: BTreeSet<String> = ["level", "release"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (patched_stereo, _, _) = rewrite_source_with_sf2_override(
            src,
            "lead",
            "imported/ext_sf2/ext_sf2.maac",
            "sha256:0000",
            "ext_sf2",
            &stereo_controls,
        )
        .expect("rewrite stereo");
        assert!(patched_stereo.contains("level = 0.65;"));
        assert!(patched_stereo.contains("release = 420ms;"));
        assert!(!patched_stereo.contains("pan = 0.25;"));
        syntax::parse(&patched_stereo).expect("patched stereo parses cleanly");

        // Also confirm full end-to-end SF2 render succeeds on the commented/spaced header score!
        let sf2_bytes = build_test_sf2();
        let (meta, pcm) = sf2_render_override_inner(src, &sf2_bytes, 0, 0, "lead", true, false)
            .expect("end-to-end sf2 render with leading comments and spaced header");
        assert!(meta.ok && !pcm.is_empty());
    }

    #[test]
    fn sf2_override_reports_original_editor_line_numbers_after_rewrite() {
        // Line 1: // comment mentioning maac 1;
        // Line 2: maac  1 ;
        // Line 3: project p { score = [0q, 4q]; rate = 48000Hz; tail = 1s; tempo = &t; meter = &m; output = &lead:out; }
        // Line 4: tempo t { points = [(0q, 120bpm, step)]; }
        // Line 5: meter m { points = [(0q, 4, 4)]; }
        // Line 6: import studio { builtin = "std/studio/1.2.0"; }
        // Line 7-11: multi-line `node lead { ... }` (5 lines -> collapsed to 1 line)
        // Line 12: pattern mel { length = 4q; note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.7; } }
        // Line 13: track tr { target = &missing_node:events; }   <-- semantic error on EXACT line 13!
        // Line 14: place pl { pattern = &mel; track = &tr; at = 0q; }
        let src_with_err_after_node = "\
// comment mentioning maac 1;
maac  1 ;
project p { score = [0q, 4q]; rate = 48000Hz; tail = 1s; tempo = &t; meter = &m; output = &lead:out; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = \"std/studio/1.2.0\"; }
node lead {
  instrument = &studio.piano;
  config = { voices = 8; };
  params = { level = 0.7; };
}
pattern mel { length = 4q; note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.7; } }
track tr { target = &missing_node:events; }
place pl { pattern = &mel; track = &tr; at = 0q; }
";
        let sf2_bytes = build_test_sf2();
        let err = sf2_render_override_inner(
            src_with_err_after_node,
            &sf2_bytes,
            0,
            0,
            "lead",
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(
            err.line,
            Some(13),
            "expected diagnostic line 13 in original source, got {:?} ({})",
            err.line,
            err.message
        );

        // Also test an error BEFORE the rewritten node (Line 3 references missing tempo `&no_tempo`).
        let src_with_err_before_node = "\
// comment mentioning maac 1;
maac  1 ;
project p { score = [0q, 4q]; rate = 48000Hz; tail = 1s; tempo = &no_tempo; meter = &m; output = &lead:out; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = \"std/studio/1.2.0\"; }
node lead {
  instrument = &studio.piano;
}
pattern mel { length = 4q; note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.7; } }
track tr { target = &lead:events; }
place pl { pattern = &mel; track = &tr; at = 0q; }
";
        let err_before = sf2_render_override_inner(
            src_with_err_before_node,
            &sf2_bytes,
            0,
            0,
            "lead",
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(
            err_before.line,
            Some(3),
            "expected diagnostic line 3 in original source, got {:?} ({})",
            err_before.line,
            err_before.message
        );
    }

    #[test]
    fn midi_schedule_clamps_note_off_strictly_inside_loop_boundary() {
        // Direct clamping invariant checks for notes right near `loop_seconds`.
        for (on_s, raw_off, loop_s) in [
            (7.995, 8.05, 8.0),
            (7.998, 8.10, 8.0),
            (7.9995, 8.20, 8.0),
            (10.664, 10.75, 10.666_666_666),
            (0.0, 8.0, 8.0),
        ] {
            let (on_c, off_c) = clamp_midi_note_window(on_s, raw_off, loop_s);
            assert!(
                off_c <= loop_s - 0.001 + 1e-12,
                "off_c ({off_c}) exceeded loop_s - 0.001 for loop_s={loop_s}"
            );
            assert!(
                round3(off_c) <= round3(loop_s) - 0.001 + 1e-12,
                "round3(off_c) ({}) exceeded round3(loop_s) - 0.001 ({})",
                round3(off_c),
                round3(loop_s) - 0.001
            );
            assert!(
                on_c < off_c,
                "expected on_c ({on_c}) < off_c ({off_c}) for on_s={on_s}, loop_s={loop_s}"
            );
        }

        // End-to-end score with a note starting 4 ms before loop end (at 15992/1000 q in [0q, 16q] @ 120 BPM = 7.996s).
        let edge_score = r#"maac 1;
project p {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &t;
  meter = &m;
  output = &lead:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node lead { instrument = &studio.piano; config = { voices = 4; }; }
pattern p_edge {
  length = 16q;
  note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 0.8; }
  note n2 { at = 1599/100q; dur = 1/100q; pitch = C4; velocity = 0.8; }
}
track tr { target = &lead:events; }
place pl { pattern = &p_edge; track = &tr; at = 0q; }
"#;
        let sched = midi_schedule_inner(edge_score).expect("midi schedule");
        assert!((sched.loop_seconds - 8.0).abs() < 1e-6);
        let tr = sched
            .tracks
            .iter()
            .find(|t| t.node == "lead")
            .expect("lead track");
        assert_eq!(tr.events.len(), 4);
        for ev in &tr.events {
            let t = ev[0];
            assert!(
                t <= sched.loop_seconds - 0.001 + 1e-9,
                "MIDI event time {t} crossed loop_seconds - 0.001 ({})",
                sched.loop_seconds - 0.001
            );
        }
        // The last event must be a Note-Off (0x80) at <= 7.999 and after its Note-On.
        let last_on = tr.events[2];
        let last_off = tr.events[3];
        assert_eq!((last_on[1] as u8) & 0xf0, 0x90);
        assert_eq!((last_off[1] as u8) & 0xf0, 0x80);
        assert!(last_on[0] < last_off[0]);
        assert!(last_off[0] <= 7.999 + 1e-9);
    }

    #[test]
    fn wasm_limits_clear_result_and_sfx_export_guards_work() {
        assert_eq!(
            wasm_plan_limits().max_duration_seconds,
            WASM_MAX_DURATION_SECONDS
        );

        // Score exceeding WASM_MAX_DURATION_SECONDS (180s) must fail cleanly instead of OOMing.
        let huge_score = r#"maac 1;
project huge {
  score = [0q, 400q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &t;
  meter = &m;
  output = &lead:out;
}
tempo t { points = [(0q, 60bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node lead { instrument = &studio.piano; config = { voices = 4; }; }
pattern p { length = 4q; note n { at = 0q; dur = 1q; pitch = A4; velocity = 0.7; } }
track tr { target = &lead:events; }
place pl { pattern = &p; track = &tr; at = 0q; }
"#;
        let err = compile_and_render_inner(huge_score, false, false).unwrap_err();
        assert_eq!(err.code, "E_RESOURCE_LIMIT");

        // Verify `maac_clear_result` drops LAST_RESULT cleanly.
        assert_eq!(maac_version(), 0);
        assert!(result_len() > 0);
        maac_clear_result();
        assert_eq!(result_len(), 0);

        // Verify `sfx_export::render_sfx_clip_pcm` works with checked mul & wasm_plan_limits,
        // and rejects over-limit durations cleanly.
        let sfx_tpl = templates_payload()
            .into_iter()
            .find(|t| t.id == "sfx-pack")
            .unwrap();
        let bundle = SourceBundle::new("playground.maac", sfx_tpl.source);
        let (report, pcm) = sfx_export::render_sfx_clip_pcm(
            &bundle,
            Some("coin"),
            0,
            1,
            0.0,
            true,
            -60.0,
            10.0,
            SfxFormat::Float32,
            &wasm_plan_limits(),
        )
        .expect("sfx clip render under wasm limits");
        assert!(report.frames > 0 && !pcm.is_empty());

        let huge_bundle = SourceBundle::new("playground.maac", huge_score);
        let sfx_err = sfx_export::render_sfx_clip_pcm(
            &huge_bundle,
            None,
            0,
            1,
            0.0,
            false,
            -60.0,
            10.0,
            SfxFormat::Float32,
            &wasm_plan_limits(),
        )
        .unwrap_err();
        assert_eq!(sfx_err.code, "E_RESOURCE_LIMIT");
    }

    #[test]
    fn pack_meta_and_pcm_pads_header_to_4_byte_alignment() {
        let samples = [0.25_f64, -0.5, f64::NAN, f64::INFINITY, 1.0];
        let expected_f32 = [0.25_f32, -0.5, 0.0, 0.0, 1.0];
        for json_str in [
            r#"{"a":1}"#,    // len = 7 (mod 4 = 3)
            r#"{"ab":1}"#,   // len = 8 (mod 4 = 0)
            r#"{"abc":1}"#,  // len = 9 (mod 4 = 1)
            r#"{"abcd":1}"#, // len = 10 (mod 4 = 2)
        ] {
            let packed = pack_meta_and_pcm(json_str.as_bytes(), &samples);
            let meta_len = u32::from_le_bytes(packed[0..4].try_into().unwrap()) as usize;
            assert_eq!(meta_len % 4, 0, "meta_len must be 4-byte aligned");
            let pcm_start = 4 + meta_len;
            assert_eq!(pcm_start % 4, 0, "PCM start offset must be 4-byte aligned");
            let parsed_meta: serde_json::Value =
                serde_json::from_slice(&packed[4..pcm_start]).expect("valid padded JSON");
            let expected_meta: serde_json::Value = serde_json::from_str(json_str).unwrap();
            assert_eq!(parsed_meta, expected_meta);

            let pcm_bytes = &packed[pcm_start..];
            assert_eq!(pcm_bytes.len(), expected_f32.len() * 4);
            let decoded: Vec<f32> = pcm_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| f32::from_le_bytes(c))
                .collect();
            assert_eq!(decoded, expected_f32);
        }
    }

    #[test]
    fn render_sfx_bank_matches_individual_sfx_clip_renders_exactly() {
        let templates = templates_payload();
        let sfx = templates.iter().find(|t| t.id == "sfx-pack").unwrap();
        let regions: Vec<String> = ["click", "coin", "jump", "hit"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let limits = PlanLimits::song();
        let bundle = SourceBundle::new("playground.maac", sfx.source);

        for variation in 0..3u32 {
            let (bank_payload, bank_pcm) =
                render_sfx_bank_inner(sfx.source, &regions, variation, true, 35.0)
                    .expect("batch sfx bank render");
            assert!(bank_payload.ok);
            assert_eq!(bank_payload.clips.len(), regions.len());

            for (entry, region_id) in bank_payload.clips.iter().zip(regions.iter()) {
                let (single_report, single_pcm) = sfx_export::render_sfx_clip_pcm(
                    &bundle,
                    Some(region_id.as_str()),
                    variation,
                    1,
                    35.0,
                    true,
                    -60.0,
                    10.0,
                    SfxFormat::Float32,
                    &limits,
                )
                .expect("single sfx clip render");

                assert_eq!(entry.clip.id, single_report.id);
                assert_eq!(entry.clip.variation, single_report.variation);
                assert_eq!(entry.clip.file, single_report.file);
                assert_eq!(entry.clip.format, single_report.format);
                assert_eq!(entry.clip.sample_rate_hz, single_report.sample_rate_hz);
                assert_eq!(entry.clip.channels, single_report.channels);
                assert_eq!(entry.clip.frames, single_report.frames);
                assert_eq!(entry.clip.seconds, single_report.seconds);
                assert_eq!(entry.clip.peak_dbfs, single_report.peak_dbfs);
                assert_eq!(
                    entry.clip.trimmed_leading_frames,
                    single_report.trimmed_leading_frames
                );
                assert_eq!(
                    entry.clip.trimmed_trailing_frames,
                    single_report.trimmed_trailing_frames
                );
                assert_eq!(
                    entry.clip.pitch_shift_cents,
                    single_report.pitch_shift_cents
                );

                let bank_slice = &bank_pcm[entry.pcm_offset..entry.pcm_offset + entry.pcm_len];
                assert_eq!(
                    bank_slice.len(),
                    single_pcm.len(),
                    "sample count mismatch for {region_id} v{variation}"
                );
                for (idx, (&a, &b)) in bank_slice.iter().zip(single_pcm.iter()).enumerate() {
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "bit-exact mismatch for {region_id} v{variation} sample {idx}"
                    );
                }
            }
        }
    }
}
