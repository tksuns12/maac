//! Transactional `.maac` editor powered by `maac::editing::SourceDocument`
//! and `maac::editing::BundleEditContext::checking_compile`.
//!
//! Every edit is validated atomically against the full bundle and compiler
//! before committing; untouched source comments and formatting are preserved
//! byte-for-byte.

mod arrangement;
mod note_ops;
mod notes;
mod song;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use maac::editing::Operation;
use serde_json::{json, Value};

#[cfg(test)]
pub use self::arrangement::extract_placements_by_node;
pub use self::arrangement::{
    delete_placement, duplicate_placement_after, edit_pattern_length_q, edit_placement_at_q,
    edit_placement_count, extract_placements_by_node_from_tree, PlacementInfo,
};
pub use self::notes::{
    add_hit_at_score_pos, add_note_at_score_pos, add_notes_batch_at_score_pos,
    apply_batch_note_edit, apply_note_edit, inspect_note_in_bundle, materialize_note_placement,
    BatchInsertNote,
};
pub use self::song::{
    add_region_to_project, add_stdlib_track_to_project, create_starter_project_source,
    delete_region_from_project, delete_track_from_project, set_project_bpm, StdlibInstrumentPreset,
    STDLIB_TRACK_PRESETS,
};

const PITCH_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

#[derive(Clone, Debug)]
pub struct NoteSourceInfo {
    pub path: Vec<String>,
    pub kind: String,
    pub pitch_symbol: Option<String>,
    pub pitch_midi: Option<i32>,
    pub chord_pitches: Vec<String>,
    pub chord_pitches_midi: Vec<i32>,
    pub strum_dir: Option<String>,
    pub slur: bool,
    pub slide_ms: Option<i64>,
    pub expressions: Vec<(String, String)>,
    pub hit_key: Option<String>,
    pub at_q: (i64, i64),
    pub dur_q: (i64, i64),
    pub velocity: Option<f32>,
    pub pattern_length_q: Option<(i64, i64)>,
}

/// Curated pure-MaaC per-note expression presets (`vibrato` / `curve` + child `expression`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpressionPreset {
    Vibrato,
    PitchScoop,
    PitchFall,
    GainSwell,
    ClearAll,
}

#[derive(Clone, Debug)]
pub enum NoteEdit {
    SetPitchMidi(i32),
    SetChordPitches(Vec<i32>),
    SetChordStrum(Option<String>),
    SetSlur(bool),
    SetSlideMs(Option<i64>),
    ApplyExpressionPreset(ExpressionPreset),
    SetHitKey(String),
    ShiftAtQuarter16ths(i64),
    ShiftDurQuarter16ths(i64),
    QuantizeAt(i64),
    SetVelocity(f32),
    Duplicate,
    Delete,
}

#[derive(Clone, Debug)]
pub enum BatchNoteEdit {
    ShiftPitchSemitones(i32),
    ShiftAtQuarter16ths(i64),
    ShiftDurQuarter16ths(i64),
    QuantizeAt(i64),
    SetVelocity(f32),
    Delete,
}

/// Convert a MIDI note number (`0..=127`, where 60 = `C4`, 69 = `A4`) into a
/// MaaC pitch symbol such as `"C4"` or `"F#5"`.
pub fn midi_to_pitch_symbol(midi: i32) -> String {
    let clamped = midi.clamp(12, 119);
    let pc = clamped.rem_euclid(12) as usize;
    let octave = (clamped / 12) - 1;
    format!("{}{octave}", PITCH_NAMES[pc])
}

/// Parse a MaaC pitch symbol (`C4`, `F#3`, `Bb2`, etc.) into a MIDI note number.
pub fn pitch_symbol_to_midi(symbol: &str) -> Option<i32> {
    let bytes = symbol.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let base = match bytes[0] {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return None,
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
    let octave: i32 = symbol[idx..].parse().ok()?;
    Some((octave + 1) * 12 + base + accidental)
}

fn extend_score_end_op_if_needed(
    objects: &serde_json::Map<String, Value>,
    required_end_q: (i64, i64),
) -> Option<Operation> {
    let (proj_id, proj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let start_q = read_quantity_q(items.first()?)?;
    let cur_end_q = read_quantity_q(items.get(1)?)?;
    if cmp_frac(required_end_q, cur_end_q) <= 0 {
        return None;
    }
    Some(Operation::Set {
        object: vec![proj_id.clone()],
        field: vec!["score".into()],
        value: json!({
            "t": "list",
            "items": [
                quantity_q_json(start_q.0, start_q.1),
                quantity_q_json(required_end_q.0, required_end_q.1),
            ]
        }),
        expect: None,
        expect_absent: false,
    })
}

fn read_quantity_bpm(value: &Value) -> Option<f64> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    if value.get("u")?.as_str()? != "bpm" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn project_score_bounds_q(objects: &serde_json::Map<String, Value>) -> Option<(f64, f64)> {
    let proj = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let a = read_quantity_q(items.first()?)?;
    let b = read_quantity_q(items.get(1)?)?;
    Some((frac_to_f64(a), frac_to_f64(b)))
}

fn slugify_ident(label: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else if trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
    {
        trimmed.to_owned()
    } else {
        format!("{fallback}_{trimmed}")
    }
}

fn unique_object_id(objects: &serde_json::Map<String, Value>, base: &str) -> String {
    if !objects.contains_key(base) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if !objects.contains_key(&cand) {
            return cand;
        }
    }
    format!("{base}_new")
}

fn reserve_unique_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
    if reserved.insert(base.to_owned()) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
    }
    let cand = format!("{base}_new");
    reserved.insert(cand.clone());
    cand
}

fn find_sum_bus_target(objects: &serde_json::Map<String, Value>) -> Option<(String, String)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
    };

    // Walk upstream from `project.output` to find the primary mix sum bus.
    if let Some(out_node) = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/output/path/0"))
        .and_then(|v| v.as_str())
    {
        let mut queue = std::collections::VecDeque::from([out_node.to_owned()]);
        let mut seen = BTreeSet::new();
        while let Some(cur) = queue.pop_front() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if is_sum(&cur) {
                return Some((cur, "in".to_owned()));
            }
            for obj in objects.values() {
                if obj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
                    continue;
                }
                if obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(cur.as_str()) {
                    if let Some(from_id) =
                        obj.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                    {
                        queue.push_back(from_id.to_owned());
                    }
                }
            }
        }
    }

    // Fallback: any `core.sum/1` node declared in the entry document.
    objects
        .keys()
        .find(|id| is_sum(id))
        .map(|id| (id.clone(), "in".to_owned()))
}

fn pattern_length_f64(objects: &serde_json::Map<String, Value>, pat_id: &str) -> Option<f64> {
    let pat = objects.get(pat_id)?;
    if pat.get("kind")?.as_str()? != "pattern" {
        return None;
    }
    let len = pat.pointer("/fields/length").and_then(read_quantity_q)?;
    let f = frac_to_f64(len);
    (f > 0.0).then_some(f)
}

fn frac_to_f64(q: (i64, i64)) -> f64 {
    q.0 as f64 / q.1.max(1) as f64
}

fn read_transpose_semitones(value: &Value) -> Option<i32> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    let unit = value.get("u")?.as_str()?;
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    if d <= 0.0 {
        return None;
    }
    let v = n / d;
    match unit {
        "ct" => Some((v / 100.0).round() as i32),
        "st" => Some(v.round() as i32),
        _ => None,
    }
}

fn lookup_object<'a>(tree: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut current = tree.get("objects")?.get(&path[0])?;
    for segment in &path[1..] {
        current = current.get("children")?.get(segment)?;
    }
    Some(current)
}

fn read_quantity_q(value: &Value) -> Option<(i64, i64)> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "q" {
        return None;
    }
    let n: i64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then(|| reduce_frac(n, d))
}

fn read_quantity_ms(value: &Value) -> Option<i64> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    let unit = value.get("u")?.as_str()?;
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    if d <= 0.0 {
        return None;
    }
    match unit {
        "ms" => Some((n / d).round() as i64),
        "s" => Some(((n / d) * 1000.0).round() as i64),
        _ => None,
    }
}

fn read_number_f32(value: &Value) -> Option<f32> {
    if value.get("t")?.as_str()? != "number" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some((n / d) as f32)
}

fn quantity_q_json(num: i64, den: i64) -> Value {
    let (n, d) = reduce_frac(num, den);
    json!({
        "t": "quantity",
        "n": n.to_string(),
        "d": d.to_string(),
        "u": "q",
    })
}

fn gcd_i64(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn reduce_frac(n: i64, d: i64) -> (i64, i64) {
    let g = gcd_i64(n, d);
    (n / g, d / g)
}

fn add_frac(a: (i64, i64), b: (i64, i64)) -> (i64, i64) {
    let num =
        a.0.saturating_mul(b.1)
            .saturating_add(b.0.saturating_mul(a.1));
    let den = a.1.saturating_mul(b.1).max(1);
    reduce_frac(num, den)
}

fn cmp_frac(a: (i64, i64), b: (i64, i64)) -> i8 {
    let left = (a.0 as i128) * (b.1 as i128);
    let right = (b.0 as i128) * (a.1 as i128);
    match left.cmp(&right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn format_q(num: i64, den: i64) -> String {
    let (n, d) = reduce_frac(num, den);
    if d == 1 {
        format!("{n}q")
    } else {
        format!("{n}/{d}q")
    }
}
