//! Zero-dependency `wasm32-unknown-unknown` C-ABI bridge for the MaaC browser
//! playground. Exposes single-pass compile + render + `maac analyze`, in-memory
//! WAV / Ogg Vorbis / MIDI export, `.mid` -> `.maac` import, and per-region SFX
//! auditioning & download without requiring `wasm-bindgen` or Node.js.

use std::alloc::{alloc as std_alloc, dealloc as std_dealloc, Layout};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use maac::analyze::{self, AnalyzeOptions, Finding, SectionMode};
use maac::export::{self, WavFormat};
use maac::midi_export::{self, MidiExportOptions};
use maac::midi_import;
use maac::plan::PlanLimits;
use maac::sfx_export::{self, SfxClipReport, SfxFormat};
use maac::templates::ALL_TEMPLATE_KINDS;
use maac::{compiler, dsp, syntax, Diagnostics, PlanArtifact, SourceBundle};
use serde::Serialize;

struct CachedRender {
    source_hash: u64,
    loop_wrap: bool,
    sample_rate_hz: u32,
    channels: u8,
    pcm_f64: Vec<f64>,
}

thread_local! {
    static LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static CACHED_RENDER: RefCell<Option<CachedRender>> = const { RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn js_panic(ptr: *const u8, len: usize);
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
    let limits = PlanLimits::song();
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
    let output = plan.output();
    let ch = usize::from(output.channels);
    let total_frames = output.total_frames;
    let mut engine = dsp::DspEngine::new_artifact_with_limits(plan, limits)
        .map_err(|err| simple_error(err.code(), err.to_string()))?;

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
                Ok(())
            })
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
        Ok(folded)
    } else {
        let cap = (total_frames as usize).saturating_mul(ch);
        let mut buf = Vec::with_capacity(cap);
        engine
            .render(|frame| {
                buf.extend_from_slice(frame);
                Ok(())
            })
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
        Ok(buf)
    }
}

fn pack_meta_and_pcm(meta_json: &[u8], pcm_f64: &[f64]) -> Vec<u8> {
    let meta_len = meta_json.len() as u32;
    let mut out = Vec::with_capacity(4 + meta_json.len() + pcm_f64.len() * 4);
    out.extend_from_slice(&meta_len.to_le_bytes());
    out.extend_from_slice(meta_json);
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

pub fn templates_payload() -> Vec<TemplateEntry> {
    let mut out = vec![
        TemplateEntry {
            id: "town-loop",
            title: "Harbor Morning — Instant 4-Bar Town BGM Loop (Fast)",
            description: "Fast 4-bar (8.0s) cozy game town loop — renders in ~1-2s in WebAssembly. Edit BPM/notes or click '+ Add Sleigh Bells' for an instant holiday remix.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o town.ogg",
            source: TOWN_LOOP_BASE,
        },
        TemplateEntry {
            id: "town-holiday",
            title: "Harbor Morning + Holiday Bells Diff (Fast)",
            description: "Exact same 4-bar town loop with additive celesta arpeggio and sleigh bells layered on top — zero drift, deterministic git diff.",
            profile: "song",
            next_command_hint: "maac build <FILE> --loop-wrap --format ogg --profile song -o town_holiday.ogg",
            source: TOWN_LOOP_HOLIDAY,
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

pub fn compile_and_render_inner(
    source: &str,
    loop_wrap: bool,
    run_analyze: bool,
) -> Result<(RenderMeta, Vec<f64>), PlaygroundError> {
    let (_bundle, plan, limits) = compile_source(source)?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let channels = output.channels;
    let total_frames = output.total_frames;
    let score_frames = export::score_loop_frames_artifact(&plan, &limits).unwrap_or(total_frames);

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

    let (analysis, pcm_f64) = if run_analyze {
        let doc = syntax::parse(source).ok();
        let meter = doc.as_ref().and_then(analyze::meter_of);
        let opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            ..AnalyzeOptions::default()
        };
        let (report, pcm) =
            analyze::analyze_artifact_with_pcm(&plan, meter.as_ref(), &opts, loop_wrap, &limits)
                .map_err(|err| simple_error(err.code, err.message))?;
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
        let pcm = render_pcm_for_plan(&plan, loop_wrap, &limits)?;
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
    CACHED_RENDER.with(|cell| {
        *cell.borrow_mut() = Some(CachedRender {
            source_hash,
            loop_wrap,
            sample_rate_hz: rate,
            channels,
            pcm_f64: pcm_f64.clone(),
        });
    });

    Ok((meta, pcm_f64))
}

fn get_or_render_pcm(
    source: &str,
    loop_wrap: bool,
) -> Result<(u32, u8, Vec<f64>), PlaygroundError> {
    let source_hash = hash_source(source);
    let hit = CACHED_RENDER.with(|cell| {
        cell.borrow().as_ref().and_then(|c| {
            if c.source_hash == source_hash && c.loop_wrap == loop_wrap {
                Some((c.sample_rate_hz, c.channels, c.pcm_f64.clone()))
            } else {
                None
            }
        })
    });
    if let Some(cached) = hit {
        return Ok(cached);
    }
    let (_bundle, plan, limits) = compile_source(source)?;
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let channels = output.channels;
    let pcm = render_pcm_for_plan(&plan, loop_wrap, &limits)?;
    CACHED_RENDER.with(|cell| {
        *cell.borrow_mut() = Some(CachedRender {
            source_hash,
            loop_wrap,
            sample_rate_hz: rate,
            channels,
            pcm_f64: pcm.clone(),
        });
    });
    Ok((rate, channels, pcm))
}

pub fn export_wav_inner(
    source: &str,
    format: WavFormat,
    loop_wrap: bool,
) -> Result<Vec<u8>, PlaygroundError> {
    let (rate, channels, pcm) = get_or_render_pcm(source, loop_wrap)?;
    let (bytes, _stats) =
        export::encode_f64_buffer_to_wav_bytes(rate, channels, format, &pcm, loop_wrap)
            .map_err(|err| simple_error(err.code(), err.to_string()))?;
    Ok(bytes)
}

pub fn export_ogg_inner(source: &str, loop_wrap: bool) -> Result<Vec<u8>, PlaygroundError> {
    let (rate, channels, pcm) = get_or_render_pcm(source, loop_wrap)?;
    let (bytes, _frames) = export::encode_f64_buffer_to_ogg_bytes(rate, channels, &pcm, loop_wrap)
        .map_err(|err| simple_error(err.code(), err.to_string()))?;
    Ok(bytes)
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
    let limits = PlanLimits::song();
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
    match compile_and_render_inner(&source, loop_wrap != 0, run_analyze != 0) {
        Ok((meta, pcm)) => match serde_json::to_vec(&meta) {
            Ok(meta_json) => store_result(pack_meta_and_pcm(&meta_json, &pcm)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_templates_compile_and_render_with_analysis() {
        let templates = templates_payload();
        assert_eq!(templates.len(), 7);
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
            let ogg = export_ogg_inner(src, true).unwrap();
            assert_eq!(&ogg[0..4], b"OggS");
            assert!(ogg.windows(11).any(|w| w == b"LOOPSTART=0"));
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
}
