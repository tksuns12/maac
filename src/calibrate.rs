//! Offline loudness calibration helper for custom MaaC instruments (`F42`).
//!
//! Renders each custom `instrument` declared in a `.maac` composition or library
//! file with a standard reference phrase (default: 4-bar 120 BPM melody at
//! velocity `0.7`), measures ITU-R BS.1770-5 integrated loudness and 4x true
//! peak via [`crate::production_analysis::Analyzer`], and recommends the exact
//! gain multiplier and `level` control default needed to hit the target LUFS
//! (default `-20.0 LUFS`, matching `std/studio`'s calibration scale).

use std::collections::BTreeSet;

use num_traits::ToPrimitive;
use serde::Serialize;

use crate::bundle::SourceBundle;
use crate::compiler::compile_bundle_artifact_with_limits;
use crate::dsp::DspEngine;
use crate::plan::PlanLimits;
use crate::production_analysis::Analyzer;
use crate::syntax::{parse, Object, ValueKind};

pub const DEFAULT_TARGET_LUFS: f64 = -20.0;
pub const DEFAULT_VELOCITY: f64 = 0.7;
pub const DEFAULT_ROOT_MIDI: i32 = 60; // C4

const PITCH_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

#[derive(Clone, Debug)]
pub struct CalibrateOptions {
    /// Target integrated loudness in LUFS (default `-20.0`).
    pub target_lufs: f64,
    /// Note velocity in `(0, 1]` for the reference phrase (default `0.7`).
    pub velocity: f64,
    /// Root MIDI note (`12..=108`) for the reference phrase (default `60` = `C4`).
    pub root_midi: i32,
    /// Optional subset of custom `instrument` IDs to calibrate (empty = all).
    pub instruments: Vec<String>,
}

impl Default for CalibrateOptions {
    fn default() -> Self {
        Self {
            target_lufs: DEFAULT_TARGET_LUFS,
            velocity: DEFAULT_VELOCITY,
            root_midi: DEFAULT_ROOT_MIDI,
            instruments: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CalibratedInstrumentReport {
    pub instrument: String,
    pub channels: u8,
    pub target_lufs: f64,
    pub measured_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub delta_db: Option<f64>,
    pub gain_multiplier: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_level: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_level: Option<f64>,
    pub within_1lu: bool,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CalibrationReport {
    pub analyzer: String,
    pub target_lufs: f64,
    pub velocity: f64,
    pub root_pitch: String,
    pub instruments: Vec<CalibratedInstrumentReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrateError {
    pub code: &'static str,
    pub message: String,
}

impl CalibrateError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Parse a pitch name like `C4`, `D2`, `F#3`, `Bb4` into a MIDI note number (`12..=108`).
pub fn parse_pitch_name(raw: &str) -> Result<i32, CalibrateError> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return Err(CalibrateError::new(
            "E_USAGE",
            format!("invalid --pitch `{raw}` (expected e.g. C4, D2, F#3, Bb4)"),
        ));
    }
    let base = match bytes[0] {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => {
            return Err(CalibrateError::new(
                "E_USAGE",
                format!("invalid --pitch `{raw}` (note letter must be uppercase A-G)"),
            ))
        }
    };
    let mut idx = 1usize;
    let mut accidental = 0i32;
    while idx < bytes.len() {
        match bytes[idx] {
            b'#' => {
                accidental += 1;
                idx += 1;
            }
            b'b' => {
                accidental -= 1;
                idx += 1;
            }
            _ => break,
        }
    }
    let octave: i32 = s[idx..].parse().map_err(|_| {
        CalibrateError::new(
            "E_USAGE",
            format!("invalid --pitch `{raw}` (missing or invalid octave)"),
        )
    })?;
    let midi = (octave + 1) * 12 + base + accidental;
    if !(12..=108).contains(&midi) {
        return Err(CalibrateError::new(
            "E_RANGE",
            format!("--pitch `{raw}` (MIDI {midi}) must be between C0 and C8"),
        ));
    }
    Ok(midi)
}

fn midi_to_pitch_name(midi: i32) -> String {
    let clamped = midi.clamp(12, 119);
    let pc = clamped.rem_euclid(12) as usize;
    let oct = (clamped / 12) - 1;
    format!("{}{oct}", PITCH_NAMES[pc])
}

/// Calibrate every custom `instrument` declared in `bundle`'s entry source.
pub fn calibrate_bundle(
    bundle: &SourceBundle,
    options: &CalibrateOptions,
    limits: &PlanLimits,
) -> Result<CalibrationReport, CalibrateError> {
    if !options.target_lufs.is_finite() || !(-60.0..=-1.0).contains(&options.target_lufs) {
        return Err(CalibrateError::new(
            "E_USAGE",
            "--target-lufs must be finite and between -60 and -1 LUFS",
        ));
    }
    if !options.velocity.is_finite() || options.velocity <= 0.0 || options.velocity > 1.0 {
        return Err(CalibrateError::new(
            "E_USAGE",
            "--velocity must be in (0, 1]",
        ));
    }
    if !(12..=108).contains(&options.root_midi) {
        return Err(CalibrateError::new(
            "E_RANGE",
            "--pitch root MIDI must be between 12 and 108",
        ));
    }

    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| CalibrateError::new("E_IO", "missing entry source in bundle"))?;
    let doc = parse(entry_src)
        .map_err(|e| CalibrateError::new("E_SYNTAX", format!("failed to parse source: {e}")))?;

    let mut all_instruments: Vec<&Object> = doc
        .objects
        .values()
        .filter(|obj| obj.kind == "instrument")
        .collect();
    all_instruments.sort_by_key(|obj| obj.span.start);

    if all_instruments.is_empty() {
        return Err(CalibrateError::new(
            "E_RANGE",
            "no custom `instrument` declarations found in entry source",
        ));
    }

    let selected: Vec<&Object> = if options.instruments.is_empty() {
        all_instruments
    } else {
        let available: BTreeSet<&str> = all_instruments.iter().map(|o| o.id.as_str()).collect();
        for name in &options.instruments {
            if !available.contains(name.as_str()) {
                let list: Vec<&str> = all_instruments.iter().map(|o| o.id.as_str()).collect();
                return Err(CalibrateError::new(
                    "E_REFERENCE",
                    format!(
                        "instrument `{name}` not found in entry source (available: {})",
                        list.join(", ")
                    ),
                ));
            }
        }
        let wanted: BTreeSet<&str> = options.instruments.iter().map(String::as_str).collect();
        all_instruments
            .into_iter()
            .filter(|o| wanted.contains(o.id.as_str()))
            .collect()
    };

    // Preserve all supporting top-level declarations (imports, non-descriptor assets,
    // samples, wavetables, curves, tunings, effects, instruments) verbatim by byte span.
    let mut kept_decls: Vec<&Object> =
        doc.objects
            .values()
            .filter(|obj| match obj.kind.as_str() {
                "import" | "sample" | "wavetable" | "curve" | "tuning" | "effect"
                | "instrument" => true,
                "asset" => {
                    obj.field("kind").and_then(|f| match &f.value.kind {
                        ValueKind::Symbol(sym) => Some(sym.as_str()),
                        _ => None,
                    }) != Some("descriptor")
                }
                _ => false,
            })
            .collect();
    kept_decls.sort_by_key(|obj| obj.span.start);
    let mut decls_src = String::new();
    for obj in kept_decls {
        if let Some(slice) = entry_src.get(obj.span.start..obj.span.end) {
            decls_src.push_str(slice);
            decls_src.push('\n');
        }
    }

    let existing_ids: BTreeSet<&str> = doc.objects.keys().map(String::as_str).collect();
    let fresh_id = |base: &str| -> String {
        if !existing_ids.contains(base) {
            return base.to_owned();
        }
        for n in 1..10_000 {
            let cand = format!("{base}_{n}");
            if !existing_ids.contains(cand.as_str()) {
                return cand;
            }
        }
        format!("{base}_99999")
    };
    let proj_id = fresh_id("maac_cal_project");
    let clock_id = fresh_id("maac_cal_clock");
    let metre_id = fresh_id("maac_cal_metre");
    let node_id = fresh_id("maac_cal_node");
    let pat_id = fresh_id("maac_cal_pat");
    let track_id = fresh_id("maac_cal_track");
    let place_id = fresh_id("maac_cal_place");

    let vel_num = (options.velocity * 1000.0).round() as i64;
    let phrase_offsets = [0, 2, 4, 7, 9, 7, 4, 0];
    let mut notes_src = String::new();
    for (idx, &semi) in phrase_offsets.iter().enumerate() {
        let pitch = midi_to_pitch_name(options.root_midi + semi);
        let at_q = idx * 2;
        notes_src.push_str(&format!(
            "  note n{idx} {{ at = {at_q}q; dur = 3/2q; pitch = {pitch}; velocity = {vel_num}/1000; }}\n"
        ));
    }

    let mut reports = Vec::with_capacity(selected.len());
    for inst in selected {
        let current_level = read_level_control_default(inst);
        let harness = format!(
            "maac 1;\n\n\
             project {proj_id} {{\n\
               score = [0q, 16q];\n\
               rate = 48000Hz;\n\
               tail = 2s;\n\
               tempo = &{clock_id};\n\
               meter = &{metre_id};\n\
               output = &{node_id}:out;\n\
             }}\n\
             tempo {clock_id} {{ points = [(0q, 120bpm, step)]; }}\n\
             meter {metre_id} {{ points = [(0q, 4, 4)]; }}\n\n\
             {decls_src}\n\
             node {node_id} {{ instrument = &{}; }}\n\
             pattern {pat_id} {{\n\
               length = 16q;\n\
             {notes_src}\
             }}\n\
             track {track_id} {{ target = &{node_id}:events; }}\n\
             place {place_id} {{ pattern = &{pat_id}; track = &{track_id}; at = 0q; count = 1; }}\n",
            inst.id
        );

        let mut cal_bundle = bundle.clone();
        cal_bundle.sources.insert(cal_bundle.entry.clone(), harness);
        let plan = compile_bundle_artifact_with_limits(&cal_bundle, limits).map_err(|diags| {
            CalibrateError::new(
                "E_COMPILE",
                format!(
                    "failed to compile calibration harness for `{}`: {diags}",
                    inst.id
                ),
            )
        })?;
        let out = plan.output();
        let channels = out.channels;
        let rate = out.sample_rate_hz;
        let mut engine = DspEngine::new_artifact_with_limits(&plan, limits).map_err(|err| {
            CalibrateError::new(
                "E_RENDER",
                format!("failed to initialize renderer for `{}`: {err}", inst.id),
            )
        })?;
        let mut analyzer = Analyzer::new(rate, channels)
            .map_err(|err| CalibrateError::new("E_PRODUCTION_ANALYSIS", format!("{err}")))?;
        let mut analysis_err: Option<CalibrateError> = None;
        engine
            .render(|frame| {
                if analysis_err.is_none() {
                    if let Err(err) = analyzer.push_frame(frame) {
                        analysis_err = Some(CalibrateError::new(
                            "E_PRODUCTION_ANALYSIS",
                            format!("{err}"),
                        ));
                    }
                }
                Ok(())
            })
            .map_err(|err| {
                CalibrateError::new("E_RENDER", format!("failed to render `{}`: {err}", inst.id))
            })?;
        if let Some(err) = analysis_err {
            return Err(err);
        }
        let analysis = analyzer
            .finish()
            .map_err(|err| CalibrateError::new("E_PRODUCTION_ANALYSIS", format!("{err}")))?;

        let measured_lufs = analysis.integrated_loudness.value.map(round2);
        let true_peak_dbtp = analysis.true_peak.value.map(round2);
        let (delta_db, gain_multiplier, recommended_level, within_1lu, status) = match measured_lufs
        {
            Some(lufs) if lufs.is_finite() => {
                let delta = options.target_lufs - lufs;
                let mult = 10.0_f64.powf(delta / 20.0);
                let rec = current_level.map(|lvl| round4(lvl * mult));
                let ok = delta.abs() <= 1.0;
                let status = if ok {
                    "calibrated".to_owned()
                } else if delta > 0.0 {
                    "too_quiet".to_owned()
                } else {
                    "too_loud".to_owned()
                };
                (Some(round2(delta)), Some(round4(mult)), rec, ok, status)
            }
            _ => (None, None, None, false, "silent".to_owned()),
        };

        reports.push(CalibratedInstrumentReport {
            instrument: inst.id.clone(),
            channels,
            target_lufs: round2(options.target_lufs),
            measured_lufs,
            true_peak_dbtp,
            delta_db,
            gain_multiplier,
            current_level: current_level.map(round4),
            recommended_level,
            within_1lu,
            status,
        });
    }

    Ok(CalibrationReport {
        analyzer: crate::production_analysis::ANALYZER_ID.to_owned(),
        target_lufs: round2(options.target_lufs),
        velocity: round4(options.velocity),
        root_pitch: midi_to_pitch_name(options.root_midi),
        instruments: reports,
    })
}

fn read_level_control_default(inst: &Object) -> Option<f64> {
    let ctrl = inst
        .children
        .values()
        .find(|child| child.kind == "control" && child.id == "level")?;
    let default = ctrl.field("default")?;
    match &default.value.kind {
        ValueKind::Number(r) => r.to_f64().filter(|v| v.is_finite() && *v > 0.0),
        _ => None,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibrates_custom_instrument_and_recommends_exact_level() {
        let src = r#"
maac 1;
project demo { score = [0q, 4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &s:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
instrument soft_lead {
  channels = 2;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &osc:out;
    node amp { type = "synth.adsr/1"; params = { attack = 5ms; decay = 100ms; sustain = 0.7; release = 80ms; }; }
    node osc { type = "synth.sine/1"; params = { level = 0.25; }; }
  }
  shared s {
    channels = 2;
    output = &pan:out;
    node g { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.1; }; }
    node pan { type = "synth.pan/1"; params = { pan = 0; }; }
    connect c1 { from = &input:out; to = &g:in; }
    connect c2 { from = &g:out; to = &pan:in; }
  }
  control level { target = &s.g.params.level; default = 0.1; }
}
node s { instrument = &soft_lead; }
"#;
        let bundle = SourceBundle::new("demo.maac", src);
        let report = calibrate_bundle(&bundle, &CalibrateOptions::default(), &PlanLimits::song())
            .expect("calibrate soft_lead");
        assert_eq!(report.instruments.len(), 1);
        let item = &report.instruments[0];
        assert_eq!(item.instrument, "soft_lead");
        assert_eq!(item.status, "too_quiet");
        assert!(!item.within_1lu);
        assert_eq!(item.current_level, Some(0.1));
        let rec = item.recommended_level.expect("recommended level");
        assert!(rec > 0.5, "expected higher level recommendation, got {rec}");

        // Applying the recommended level must land within +-0.5 LU of -20.0 LUFS!
        let tuned_src = src
            .replace("default = 0.1;", &format!("default = {rec};"))
            .replace(
                "params = { level = 0.1; }",
                &format!("params = {{ level = {rec}; }}"),
            );
        let tuned_bundle = SourceBundle::new("demo.maac", tuned_src);
        let tuned = calibrate_bundle(
            &tuned_bundle,
            &CalibrateOptions::default(),
            &PlanLimits::song(),
        )
        .expect("calibrate tuned soft_lead");
        let tuned_item = &tuned.instruments[0];
        assert!(
            tuned_item.within_1lu,
            "expected calibrated within 1 LU, got {:?}",
            tuned_item
        );
        assert_eq!(tuned_item.status, "calibrated");
    }
}
