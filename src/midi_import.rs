//! Pure-Rust Standard MIDI File (`.mid`) parser and `.maac` score importer.
//!
//! Converts SMF Format 0 and Format 1 files (PPQ and SMPTE time divisions) into
//! ready-to-compile MaaC source using exact rational quarter-note timing
//! (default 1/48q grid preserving 16ths, dotted notes, and 8th/16th triplets),
//! GM program -> `std/studio` / `std/orchestra` / `std/acoustic` mapping, and
//! Channel 10 drum hit conversion.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Serialize;

use crate::semantic::MAX_SOURCE_TEMPO_POINTS;
use crate::syntax::MAX_IDENTIFIER_BYTES;

/// Default quantization grid for imported `.maac` note times: 1/48 of a quarter
/// note represents 1/16ths (`3/48`), 1/8ths (`6/48`), dotted values, AND
/// 8th/16th triplets (`16/48 = 1/3`, `8/48 = 1/6`) exactly without huge fractions.
pub const DEFAULT_IMPORT_SUBDIV_PER_Q: u16 = 48;

const PITCH_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

#[derive(Clone, Debug)]
pub struct ParsedMidiNote {
    pub start_q: f64,
    pub dur_q: f64,
    pub pitch: u8,
    pub velocity: f32,
}

#[derive(Clone, Debug)]
pub struct ParsedMidiTrack {
    pub name: Option<String>,
    pub channel: u8,
    pub program: Option<u8>,
    pub notes: Vec<ParsedMidiNote>,
}

#[derive(Clone, Debug)]
pub struct ParsedMidiFile {
    pub initial_bpm: f64,
    /// `(score_q, bpm)` sorted by `score_q`.
    pub tempo_changes: Vec<(f64, f64)>,
    pub meter_num: u32,
    pub meter_den: u32,
    pub tracks: Vec<ParsedMidiTrack>,
}

/// Summary of one imported track in the generated `.maac` score.
#[derive(Clone, Debug, Serialize)]
pub struct ImportedMidiTrackSummary {
    pub node_id: String,
    pub channel: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gm_program: Option<u8>,
    pub library: &'static str,
    pub instrument: &'static str,
    pub is_drums: bool,
    pub events: usize,
}

/// Options controlling `.mid` -> `.maac` conversion.
#[derive(Clone, Copy, Debug)]
pub struct MidiImportOptions {
    /// Subdivisions per quarter note (`1..=192`, default `48`).
    pub subdiv_per_q: u16,
}

impl Default for MidiImportOptions {
    fn default() -> Self {
        Self {
            subdiv_per_q: DEFAULT_IMPORT_SUBDIV_PER_Q,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MidiImportResult {
    pub source: String,
    pub track_count: usize,
    pub note_count: usize,
    pub bpm: f64,
    pub meter: (u32, u32),
    pub subdiv_per_q: u16,
    pub tracks: Vec<ImportedMidiTrackSummary>,
}

#[derive(Clone, Copy, Debug)]
enum Division {
    Ppq(u16),
    Smpte { ticks_per_sec: f64 },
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

pub fn gcd_i64(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

pub fn reduce_frac(n: i64, d: i64) -> (i64, i64) {
    let g = gcd_i64(n, d);
    (n / g, d / g)
}

pub fn format_q(num: i64, den: i64) -> String {
    let (n, d) = reduce_frac(num, den);
    if d == 1 {
        format!("{n}q")
    } else {
        format!("{n}/{d}q")
    }
}

/// Parse a Standard MIDI File (`.mid`) into musical quarter-note tracks.
pub fn parse_smf(bytes: &[u8]) -> Result<ParsedMidiFile, String> {
    parse_smf_with_subdiv(bytes, DEFAULT_IMPORT_SUBDIV_PER_Q)
}

fn parse_smf_with_subdiv(bytes: &[u8], subdiv_per_q: u16) -> Result<ParsedMidiFile, String> {
    let subdiv = f64::from(subdiv_per_q.clamp(1, 192));
    if bytes.len() < 14 {
        return Err("file is too short to be a Standard MIDI File".into());
    }
    if &bytes[0..4] != b"MThd" {
        return Err("invalid MIDI header (missing `MThd`)".into());
    }
    let header_len_u32 = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let Some(header_end) = usize::try_from(header_len_u32)
        .ok()
        .and_then(|len| 8usize.checked_add(len))
    else {
        return Err("truncated MIDI `MThd` header".into());
    };
    if header_len_u32 < 6 || header_end > bytes.len() {
        return Err("truncated MIDI `MThd` header".into());
    }
    let _format = u16::from_be_bytes([bytes[8], bytes[9]]);
    let declared_tracks = u16::from_be_bytes([bytes[10], bytes[11]]) as usize;
    let raw_div = u16::from_be_bytes([bytes[12], bytes[13]]);
    let division = if raw_div & 0x8000 == 0 {
        let ppq = raw_div;
        if ppq == 0 {
            return Err("invalid MIDI PPQ division (0)".into());
        }
        Division::Ppq(ppq)
    } else {
        let fps_i8 = ((raw_div >> 8) as u8) as i8;
        let fps = match -i16::from(fps_i8) {
            24 => 24.0,
            25 => 25.0,
            29 => 29.97,
            30 => 30.0,
            other if other > 0 => f64::from(other),
            _ => 25.0,
        };
        let tpf = f64::from((raw_div & 0x00FF).max(1));
        Division::Smpte {
            ticks_per_sec: fps * tpf,
        }
    };

    let mut pos = header_end;
    let mut raw_tracks: Vec<&[u8]> = Vec::with_capacity(declared_tracks.min(bytes.len() / 8));
    while let Some(chunk_hdr_end) = pos.checked_add(8) {
        if chunk_hdr_end > bytes.len() {
            break;
        }
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len_u32 = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]);
        pos = chunk_hdr_end;
        let end = usize::try_from(chunk_len_u32)
            .ok()
            .and_then(|len| pos.checked_add(len))
            .map_or(bytes.len(), |end| end.min(bytes.len()));
        if chunk_id == b"MTrk" {
            raw_tracks.push(&bytes[pos..end]);
        }
        pos = end;
    }
    if raw_tracks.is_empty() {
        return Err("MIDI file contains no `MTrk` track chunks".into());
    }

    struct RawNote {
        on_tick: u64,
        off_tick: u64,
        pitch: u8,
        velocity: f32,
        channel: u8,
    }
    struct RawTrack {
        name: Option<String>,
        programs: BTreeMap<u8, u8>,
        notes: Vec<RawNote>,
    }

    let mut tempo_events: Vec<(u64, f64)> = Vec::new();
    let mut meter: Option<(u32, u32)> = None;
    let mut parsed_raw_tracks: Vec<RawTrack> = Vec::with_capacity(raw_tracks.len());

    for track_bytes in raw_tracks {
        let mut cursor = 0usize;
        let mut tick = 0u64;
        let mut running_status: Option<u8> = None;
        let mut name: Option<String> = None;
        let mut programs: BTreeMap<u8, u8> = BTreeMap::new();
        let mut active: BTreeMap<(u8, u8), VecDeque<(u64, f32)>> = BTreeMap::new();
        let mut notes: Vec<RawNote> = Vec::new();

        while cursor < track_bytes.len() {
            let Some(delta) = read_vlq(track_bytes, &mut cursor) else {
                break;
            };
            tick = tick.saturating_add(delta);
            if cursor >= track_bytes.len() {
                break;
            }

            let peek = track_bytes[cursor];
            let status = if peek >= 0x80 {
                cursor += 1;
                match peek {
                    0x80..=0xEF => running_status = Some(peek),
                    0xF0..=0xF7 | 0xFF => running_status = None,
                    _ => {}
                }
                peek
            } else {
                let Some(rs) = running_status else {
                    break;
                };
                rs
            };

            match status {
                0xFF => {
                    if cursor >= track_bytes.len() {
                        break;
                    }
                    let meta_type = track_bytes[cursor];
                    cursor += 1;
                    let Some(len) = read_vlq(track_bytes, &mut cursor) else {
                        break;
                    };
                    let len = len as usize;
                    let data_end = cursor.saturating_add(len).min(track_bytes.len());
                    let data = &track_bytes[cursor..data_end];
                    cursor = data_end;

                    match meta_type {
                        0x03 | 0x04 => {
                            if name.is_none() && !data.is_empty() {
                                let text = String::from_utf8_lossy(data).trim().to_owned();
                                if !text.is_empty() {
                                    name = Some(text);
                                }
                            }
                        }
                        0x51 if data.len() >= 3 => {
                            let us = (u32::from(data[0]) << 16)
                                | (u32::from(data[1]) << 8)
                                | u32::from(data[2]);
                            if us > 0 {
                                let bpm = (60_000_000.0 / f64::from(us)).clamp(20.0, 360.0);
                                tempo_events.push((tick, bpm));
                            }
                        }
                        0x58 if data.len() >= 2 => {
                            if meter.is_none() {
                                let num = u32::from(data[0]).clamp(1, 16);
                                let den_pow = u32::from(data[1]).min(5);
                                let den = 1u32 << den_pow;
                                meter = Some((num, den));
                            }
                        }
                        0x2F => break,
                        _ => {}
                    }
                }
                0xF0 | 0xF7 => {
                    let Some(len) = read_vlq(track_bytes, &mut cursor) else {
                        break;
                    };
                    cursor = cursor.saturating_add(len as usize).min(track_bytes.len());
                }
                0x80..=0xEF => {
                    let msg_type = status & 0xF0;
                    let ch = status & 0x0F;
                    match msg_type {
                        0x80 | 0x90 | 0xA0 | 0xB0 | 0xE0 => {
                            if cursor
                                .checked_add(2)
                                .is_none_or(|end| end > track_bytes.len())
                            {
                                break;
                            }
                            let d1 = track_bytes[cursor] & 0x7F;
                            let d2 = track_bytes[cursor + 1] & 0x7F;
                            cursor += 2;
                            if msg_type == 0x90 && d2 > 0 {
                                let vel = (f32::from(d2) / 127.0).clamp(0.05, 1.0);
                                active.entry((ch, d1)).or_default().push_back((tick, vel));
                            } else if msg_type == 0x80 || (msg_type == 0x90 && d2 == 0) {
                                if let Some(queue) = active.get_mut(&(ch, d1)) {
                                    if let Some((on_tick, vel)) = queue.pop_front() {
                                        notes.push(RawNote {
                                            on_tick,
                                            off_tick: tick.max(on_tick.saturating_add(1)),
                                            pitch: d1,
                                            velocity: vel,
                                            channel: ch,
                                        });
                                    }
                                }
                            }
                        }
                        0xC0 | 0xD0 => {
                            if cursor >= track_bytes.len() {
                                break;
                            }
                            let d1 = track_bytes[cursor] & 0x7F;
                            cursor += 1;
                            if msg_type == 0xC0 {
                                programs.entry(ch).or_insert(d1);
                            }
                        }
                        _ => {}
                    }
                }
                _ => match status {
                    0xF1 | 0xF3 => cursor = cursor.saturating_add(1).min(track_bytes.len()),
                    0xF2 => cursor = cursor.saturating_add(2).min(track_bytes.len()),
                    _ => {}
                },
            }
        }

        for ((ch, pitch), queue) in active {
            for (on_tick, vel) in queue {
                let fallback_dur = match division {
                    Division::Ppq(ppq) => (u64::from(ppq) / 2).max(1),
                    Division::Smpte { ticks_per_sec } => (ticks_per_sec * 0.25).round() as u64,
                };
                let off_tick = tick.max(on_tick.saturating_add(fallback_dur.max(1)));
                notes.push(RawNote {
                    on_tick,
                    off_tick,
                    pitch,
                    velocity: vel,
                    channel: ch,
                });
            }
        }

        parsed_raw_tracks.push(RawTrack {
            name,
            programs,
            notes,
        });
    }

    tempo_events.sort_by_key(|(t, _)| *t);
    // Per SMF spec, the default tempo at tick 0 is 120 BPM unless overridden at tick 0.
    let initial_bpm = tempo_events
        .iter()
        .take_while(|(t, _)| *t == 0)
        .last()
        .map(|(_, b)| *b)
        .unwrap_or(120.0);
    let tick_to_q = |t: u64| -> f64 {
        match division {
            Division::Ppq(ppq) => t as f64 / f64::from(ppq),
            Division::Smpte { ticks_per_sec } => {
                let secs = t as f64 / ticks_per_sec.max(1.0);
                secs * (initial_bpm / 60.0)
            }
        }
    };

    let mut tempo_changes: Vec<(f64, f64)> = vec![(0.0, initial_bpm)];
    for (t, b) in tempo_events {
        let mut q = (tick_to_q(t) * subdiv).round() / subdiv;
        if t > 0 && q <= 0.0 {
            q = 1.0 / subdiv;
        }
        if let Some(last) = tempo_changes.last_mut() {
            if (last.0 - q).abs() < 1e-6 {
                last.1 = b;
                continue;
            }
            if (last.1 - b).abs() < 0.05 {
                continue;
            }
        }
        tempo_changes.push((q, b));
    }
    if tempo_changes.len() > MAX_SOURCE_TEMPO_POINTS {
        let n = tempo_changes.len();
        let max_pts = MAX_SOURCE_TEMPO_POINTS;
        let mut decimated = Vec::with_capacity(max_pts);
        for i in 0..max_pts {
            let idx = ((i as u128) * ((n - 1) as u128) / ((max_pts - 1) as u128)) as usize;
            decimated.push(tempo_changes[idx]);
        }
        tempo_changes = decimated;
    }

    let (meter_num, meter_den) = meter.unwrap_or((4, 4));

    let mut logical_tracks: Vec<ParsedMidiTrack> = Vec::new();
    for raw in parsed_raw_tracks {
        if raw.notes.is_empty() {
            continue;
        }
        let distinct_channels: BTreeSet<u8> = raw.notes.iter().map(|n| n.channel).collect();
        let should_split = distinct_channels.len() > 1;

        if should_split {
            let mut by_ch: BTreeMap<u8, Vec<ParsedMidiNote>> = BTreeMap::new();
            for n in raw.notes {
                let start_q = tick_to_q(n.on_tick);
                let dur_q = (tick_to_q(n.off_tick) - start_q).max(1.0 / subdiv);
                by_ch.entry(n.channel).or_default().push(ParsedMidiNote {
                    start_q,
                    dur_q,
                    pitch: n.pitch,
                    velocity: n.velocity,
                });
            }
            for (ch, mut notes) in by_ch {
                notes.sort_by(|a, b| {
                    a.start_q
                        .total_cmp(&b.start_q)
                        .then_with(|| a.pitch.cmp(&b.pitch))
                });
                let trk_name = if ch == 9 {
                    Some("drums".into())
                } else {
                    raw.name.clone().map(|n| format!("{n}_ch{}", ch + 1))
                };
                logical_tracks.push(ParsedMidiTrack {
                    name: trk_name,
                    channel: ch,
                    program: raw.programs.get(&ch).copied(),
                    notes,
                });
            }
        } else {
            let primary_ch = *distinct_channels.iter().next().unwrap_or(&0);
            let mut notes: Vec<ParsedMidiNote> = raw
                .notes
                .into_iter()
                .map(|n| {
                    let start_q = tick_to_q(n.on_tick);
                    let dur_q = (tick_to_q(n.off_tick) - start_q).max(1.0 / subdiv);
                    ParsedMidiNote {
                        start_q,
                        dur_q,
                        pitch: n.pitch,
                        velocity: n.velocity,
                    }
                })
                .collect();
            notes.sort_by(|a, b| {
                a.start_q
                    .total_cmp(&b.start_q)
                    .then_with(|| a.pitch.cmp(&b.pitch))
            });
            logical_tracks.push(ParsedMidiTrack {
                name: raw.name,
                channel: primary_ch,
                program: raw.programs.get(&primary_ch).copied(),
                notes,
            });
        }
    }

    if logical_tracks.is_empty() {
        return Err("MIDI file contains no note events".into());
    }

    Ok(ParsedMidiFile {
        initial_bpm,
        tempo_changes,
        meter_num,
        meter_den,
        tracks: logical_tracks,
    })
}

fn read_vlq(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    for _ in 0..4 {
        let b = *bytes.get(*cursor)?;
        *cursor += 1;
        val = (val << 7) | u64::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Some(val);
        }
    }
    None
}

#[derive(Clone, Copy)]
struct MappedInstrument {
    builtin: &'static str,
    alias: &'static str,
    instrument: &'static str,
    default_id: &'static str,
    is_kit: bool,
}

fn map_midi_track_to_stdlib(track: &ParsedMidiTrack) -> MappedInstrument {
    if track.channel == 9 {
        return MappedInstrument {
            builtin: "std/studio/1.2.0",
            alias: "studio",
            instrument: "drums",
            default_id: "drums",
            is_kit: true,
        };
    }

    if let Some(prog) = track.program {
        return match prog {
            4 | 5 => MappedInstrument {
                builtin: "std/studio/1.2.0",
                alias: "studio",
                instrument: "electric_piano",
                default_id: "epiano",
                is_kit: false,
            },
            24 => MappedInstrument {
                builtin: "std/acoustic/1.0.0",
                alias: "acoustic",
                instrument: "nylon_guitar",
                default_id: "nylon_gtr",
                is_kit: false,
            },
            25 => MappedInstrument {
                builtin: "std/acoustic/1.0.0",
                alias: "acoustic",
                instrument: "steel_guitar",
                default_id: "steel_gtr",
                is_kit: false,
            },
            28 => MappedInstrument {
                builtin: "std/acoustic/1.0.0",
                alias: "acoustic",
                instrument: "muted_guitar",
                default_id: "muted_gtr",
                is_kit: false,
            },
            26..=31 => MappedInstrument {
                builtin: "std/studio/1.2.0",
                alias: "studio",
                instrument: "electric_guitar",
                default_id: "eguitar",
                is_kit: false,
            },
            32..=39 => MappedInstrument {
                builtin: "std/studio/1.2.0",
                alias: "studio",
                instrument: "bass",
                default_id: "bass",
                is_kit: false,
            },
            40 | 48..=51 => MappedInstrument {
                builtin: "std/orchestra/1.0.0",
                alias: "orchestra",
                instrument: "violins",
                default_id: "violins",
                is_kit: false,
            },
            41 => MappedInstrument {
                builtin: "std/orchestra/1.0.0",
                alias: "orchestra",
                instrument: "violas",
                default_id: "violas",
                is_kit: false,
            },
            42 => MappedInstrument {
                builtin: "std/orchestra/1.0.0",
                alias: "orchestra",
                instrument: "cellos",
                default_id: "cellos",
                is_kit: false,
            },
            43 => MappedInstrument {
                builtin: "std/orchestra/1.0.0",
                alias: "orchestra",
                instrument: "basses",
                default_id: "cbass",
                is_kit: false,
            },
            46 => MappedInstrument {
                builtin: "std/orchestra/1.0.0",
                alias: "orchestra",
                instrument: "concert_harp",
                default_id: "harp",
                is_kit: false,
            },
            80..=95 => MappedInstrument {
                builtin: "std/studio/1.2.0",
                alias: "studio",
                instrument: "pad",
                default_id: "pad",
                is_kit: false,
            },
            _ => MappedInstrument {
                builtin: "std/studio/1.2.0",
                alias: "studio",
                instrument: "piano",
                default_id: "piano",
                is_kit: false,
            },
        };
    }

    let lower = track.name.as_deref().unwrap_or("").to_ascii_lowercase();
    if lower.contains("drum") || lower.contains("kit") || lower.contains("perc") {
        MappedInstrument {
            builtin: "std/studio/1.2.0",
            alias: "studio",
            instrument: "drums",
            default_id: "drums",
            is_kit: true,
        }
    } else if lower.contains("bass") {
        MappedInstrument {
            builtin: "std/studio/1.2.0",
            alias: "studio",
            instrument: "bass",
            default_id: "bass",
            is_kit: false,
        }
    } else if lower.contains("violin") || lower.contains("string") {
        MappedInstrument {
            builtin: "std/orchestra/1.0.0",
            alias: "orchestra",
            instrument: "violins",
            default_id: "violins",
            is_kit: false,
        }
    } else if lower.contains("cello") {
        MappedInstrument {
            builtin: "std/orchestra/1.0.0",
            alias: "orchestra",
            instrument: "cellos",
            default_id: "cellos",
            is_kit: false,
        }
    } else if lower.contains("guitar") || lower.contains("gtr") {
        MappedInstrument {
            builtin: "std/acoustic/1.0.0",
            alias: "acoustic",
            instrument: "steel_guitar",
            default_id: "guitar",
            is_kit: false,
        }
    } else if lower.contains("pad") || lower.contains("synth") {
        MappedInstrument {
            builtin: "std/studio/1.2.0",
            alias: "studio",
            instrument: "pad",
            default_id: "pad",
            is_kit: false,
        }
    } else {
        MappedInstrument {
            builtin: "std/studio/1.2.0",
            alias: "studio",
            instrument: "piano",
            default_id: "piano",
            is_kit: false,
        }
    }
}

pub fn gm_drum_note_to_studio_key(midi: u8) -> &'static str {
    match midi {
        35 | 36 => "kick",
        38 | 40 => "snare",
        37 | 39 => "clap",
        42 | 44 => "hat",
        46 => "open_hat",
        41 | 43 | 45 => "low_tom",
        47 | 48 | 50 => "high_tom",
        49 | 51 | 52 | 55 | 57 | 59 => "crash",
        _ => "hat",
    }
}

pub fn studio_drum_key_to_gm_note(key: &str) -> u8 {
    match key {
        "kick" => 36,
        "snare" => 38,
        "clap" => 39,
        "hat" | "closed_hat" => 42,
        "open_hat" => 46,
        "low_tom" => 45,
        "high_tom" => 50,
        "crash" => 49,
        _ => 38,
    }
}

const MAX_SLUG_BYTES: usize = 64;

fn sanitize_ident_chars(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn is_maac_reserved_ident(ident: &str) -> bool {
    matches!(
        ident,
        "maac"
            | "true"
            | "false"
            | "project"
            | "library"
            | "tempo"
            | "meter"
            | "tuning"
            | "import"
            | "node"
            | "connect"
            | "pattern"
            | "track"
            | "place"
            | "note"
            | "hit"
            | "chord"
            | "region"
            | "automation"
            | "curve"
            | "instrument"
            | "kit"
            | "sample"
            | "impulse"
            | "wavetable"
            | "asset"
            | "audio"
            | "clip"
            | "voice"
            | "shared"
            | "control"
            | "articulation"
            | "piece"
            | "preset"
            | "harmony"
            | "voicing"
            | "voicings"
            | "groove"
            | "vary"
            | "vibrato"
            | "phrase"
            | "use"
            | "override"
            | "insert"
            | "modulate"
            | "extension"
            | "message"
            | "expression"
            | "delivery"
            | "target"
            | "clock"
            | "metre"
            | "mix"
    )
}

pub fn slugify_ident(raw: &str, fallback: &str) -> String {
    const _: () = assert!(MAX_SLUG_BYTES + 32 <= MAX_IDENTIFIER_BYTES);
    let mut out = sanitize_ident_chars(raw);
    if out.is_empty() || !out.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        let fb = sanitize_ident_chars(fallback);
        let prefix = if fb.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            fb
        } else {
            "trk".to_owned()
        };
        out = if out.is_empty() {
            prefix
        } else {
            format!("{prefix}_{out}")
        };
    }
    if out.len() > MAX_SLUG_BYTES {
        out.truncate(MAX_SLUG_BYTES);
        while out.ends_with('_') {
            out.pop();
        }
    }
    if is_maac_reserved_ident(&out) {
        out.push_str("_trk");
    }
    out
}

fn reserve_unique_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
    if reserved.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut idx = 2usize;
    loop {
        let cand = format!("{base}_{idx}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
        idx += 1;
    }
}

/// Convert raw `.mid` bytes into a complete, ready-to-compile `.maac` project
/// source using default options (`subdiv_per_q = 48`).
pub fn midi_bytes_to_maac_source(
    bytes: &[u8],
    project_name: &str,
) -> Result<MidiImportResult, String> {
    midi_bytes_to_maac_source_with_options(bytes, project_name, &MidiImportOptions::default())
}

/// Convert raw `.mid` bytes into a complete, ready-to-compile `.maac` project
/// source with explicit quantization options.
pub fn midi_bytes_to_maac_source_with_options(
    bytes: &[u8],
    project_name: &str,
    options: &MidiImportOptions,
) -> Result<MidiImportResult, String> {
    if options.subdiv_per_q == 0 || options.subdiv_per_q > 192 {
        return Err("subdiv_per_q must be between 1 and 192".into());
    }
    let subdiv_i64 = i64::from(options.subdiv_per_q);
    let subdiv_f64 = f64::from(options.subdiv_per_q);
    let parsed = parse_smf_with_subdiv(bytes, options.subdiv_per_q)?;
    let proj_id = slugify_ident(project_name, "midi_song");

    let bar_q = f64::from(parsed.meter_num) * (4.0 / f64::from(parsed.meter_den));
    let max_end_q = parsed
        .tracks
        .iter()
        .flat_map(|t| t.notes.iter())
        .map(|n| n.start_q + n.dur_q)
        .fold(bar_q, f64::max);
    let total_bars = (max_end_q / bar_q).ceil().max(1.0);
    let total_q_ticks = ((total_bars * bar_q) * subdiv_f64).ceil() as i64;
    let total_q_str = format_q(total_q_ticks.max(subdiv_i64), subdiv_i64);

    let mapped: Vec<(MappedInstrument, &ParsedMidiTrack)> = parsed
        .tracks
        .iter()
        .map(|t| (map_midi_track_to_stdlib(t), t))
        .collect();
    let mut imports: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for (inst, _) in &mapped {
        imports.insert(inst.alias, inst.builtin);
    }

    let mut reserved: BTreeSet<String> = [
        proj_id.clone(),
        "clock".into(),
        "metre".into(),
        "mix".into(),
    ]
    .into_iter()
    .collect();
    for alias in imports.keys() {
        reserved.insert((*alias).to_owned());
    }

    let mut src = String::with_capacity(4096);
    src.push_str("// Imported from Standard MIDI File (.mid) by MaaC\n");
    src.push_str("maac 1;\n\n");
    src.push_str(&format!(
        "project {proj_id} {{\n  score = [0q, {total_q_str}];\n  rate = 48000Hz;\n  tail = 2s;\n  tempo = &clock;\n  meter = &metre;\n  output = &mix:out;\n}}\n\n"
    ));

    let mut tempo_pts = Vec::new();
    for (q, bpm) in &parsed.tempo_changes {
        let q_ticks = (q.max(0.0) * subdiv_f64).round() as i64;
        let q_str = format_q(q_ticks, subdiv_i64);
        let bpm_i = (bpm.round() as i64).clamp(20, 360);
        tempo_pts.push(format!("({q_str}, {bpm_i}bpm, step)"));
    }
    src.push_str(&format!(
        "tempo clock {{ points = [{}]; }}\n",
        tempo_pts.join(", ")
    ));
    src.push_str(&format!(
        "meter metre {{ points = [(0q, {}, {})]; }}\n\n",
        parsed.meter_num, parsed.meter_den
    ));

    for (alias, builtin) in &imports {
        src.push_str(&format!("import {alias} {{ builtin = \"{builtin}\"; }}\n"));
    }
    src.push('\n');

    struct EmittedTrack {
        node_id: String,
        pat_id: String,
        trk_id: String,
        place_id: String,
        inst: MappedInstrument,
        track_idx: usize,
    }

    let mut emitted: Vec<EmittedTrack> = Vec::with_capacity(mapped.len());
    let mut track_summaries: Vec<ImportedMidiTrackSummary> = Vec::with_capacity(mapped.len());
    for (idx, (inst, trk)) in mapped.iter().enumerate() {
        let base_name = trk
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| slugify_ident(s, inst.default_id))
            .unwrap_or_else(|| inst.default_id.to_owned());
        let node_id = reserve_unique_id(&mut reserved, &base_name);
        let pat_id = reserve_unique_id(&mut reserved, &format!("{node_id}_part"));
        let trk_id = reserve_unique_id(&mut reserved, &format!("{node_id}_trk"));
        let place_id = reserve_unique_id(&mut reserved, &format!("{node_id}_place"));

        if inst.is_kit {
            src.push_str(&format!(
                "node {node_id} {{ instrument = &{}.{}; }}\n",
                inst.alias, inst.instrument
            ));
        } else {
            src.push_str(&format!(
                "node {node_id} {{ instrument = &{}.{}; config = {{ voices = 16; }}; }}\n",
                inst.alias, inst.instrument
            ));
        }

        track_summaries.push(ImportedMidiTrackSummary {
            node_id: node_id.clone(),
            channel: trk.channel + 1,
            gm_program: trk.program,
            library: inst.builtin,
            instrument: inst.instrument,
            is_drums: inst.is_kit,
            events: trk.notes.len(),
        });

        emitted.push(EmittedTrack {
            node_id,
            pat_id,
            trk_id,
            place_id,
            inst: *inst,
            track_idx: idx,
        });
    }
    src.push_str("node mix { type = \"core.sum/1\"; config = { channels = 2; }; }\n\n");

    for e in &emitted {
        let conn_id = reserve_unique_id(&mut reserved, &format!("{}_mix", e.node_id));
        src.push_str(&format!(
            "connect {conn_id} {{ from = &{}:out; to = &mix:in; }}\n",
            e.node_id
        ));
    }
    src.push('\n');

    let mut total_notes = 0usize;
    for e in &emitted {
        let trk = mapped[e.track_idx].1;
        src.push_str(&format!(
            "pattern {} {{ length = {total_q_str};\n",
            e.pat_id
        ));
        for (i, n) in trk.notes.iter().enumerate() {
            let at_ticks = (n.start_q.max(0.0) * subdiv_f64)
                .round()
                .clamp(0.0, (total_q_ticks - 1).max(0) as f64) as i64;
            let at_str = format_q(at_ticks, subdiv_i64);
            let vel_pct = ((n.velocity.clamp(0.05, 1.0) * 100.0).round() as i64).clamp(5, 100);
            if e.inst.is_kit {
                let key = gm_drum_note_to_studio_key(n.pitch);
                src.push_str(&format!(
                    "  hit h{} {{ at = {at_str}; key = \"{key}\"; velocity = {vel_pct}/100; }}\n",
                    i + 1
                ));
            } else {
                let max_dur = (total_q_ticks - at_ticks).max(1);
                let dur_ticks = ((n.dur_q * subdiv_f64).round() as i64).clamp(1, max_dur);
                let dur_str = format_q(dur_ticks, subdiv_i64);
                let sym = midi_to_pitch_symbol(i32::from(n.pitch));
                src.push_str(&format!(
                    "  note n{} {{ at = {at_str}; dur = {dur_str}; pitch = {sym}; velocity = {vel_pct}/100; }}\n",
                    i + 1
                ));
            }
            total_notes += 1;
        }
        src.push_str("}\n\n");
    }

    for e in &emitted {
        src.push_str(&format!(
            "track {} {{ target = &{}:events; }}\n",
            e.trk_id, e.node_id
        ));
    }
    src.push('\n');
    for e in &emitted {
        src.push_str(&format!(
            "place {} {{ pattern = &{}; track = &{}; at = 0q; count = 1; }}\n",
            e.place_id, e.pat_id, e.trk_id
        ));
    }

    Ok(MidiImportResult {
        source: src,
        track_count: emitted.len(),
        note_count: total_notes,
        bpm: parsed.initial_bpm,
        meter: (parsed.meter_num, parsed.meter_den),
        subdiv_per_q: options.subdiv_per_q,
        tracks: track_summaries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::SourceBundle;
    use crate::compiler::compile_bundle_artifact_with_limits;
    use crate::plan::PlanLimits;

    fn write_vlq(out: &mut Vec<u8>, mut value: u64) {
        let mut buf = [0u8; 10];
        let mut len = 0usize;
        buf[len] = (value & 0x7F) as u8;
        len += 1;
        value >>= 7;
        while value > 0 {
            buf[len] = ((value & 0x7F) as u8) | 0x80;
            len += 1;
            value >>= 7;
        }
        for i in (0..len).rev() {
            out.push(buf[i]);
        }
    }

    fn track_chunk(events: &[(u64, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut last = 0u64;
        for &(tick, msg) in events {
            write_vlq(&mut body, tick.saturating_sub(last));
            body.extend_from_slice(msg);
            last = tick;
        }
        body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
        let mut out = Vec::new();
        out.extend_from_slice(b"MTrk");
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn imports_multitrack_smf_with_triplets_meter_and_drums_into_compilable_maac() {
        let conductor = track_chunk(&[
            (0, &[0xFF, 0x58, 0x04, 3, 2, 24, 8]),
            (0, &[0xFF, 0x51, 0x03, 0x09, 0x89, 0x68]), // 96 BPM
        ]);
        let strings = track_chunk(&[
            (0, &[0xC0, 48]),
            (0, &[0x90, 67, 100]),
            (160, &[0x80, 67, 0]),
            (160, &[0x90, 69, 96]),
            (320, &[0x80, 69, 0]),
            (320, &[0x90, 71, 104]),
            (480, &[0x80, 71, 0]),
        ]);
        let drums = track_chunk(&[
            (0, &[0x99, 36, 110]),
            (120, &[0x89, 36, 0]),
            (480, &[0x99, 38, 100]),
            (600, &[0x89, 38, 0]),
        ]);
        let mut smf = Vec::new();
        smf.extend_from_slice(b"MThd");
        smf.extend_from_slice(&6u32.to_be_bytes());
        smf.extend_from_slice(&1u16.to_be_bytes());
        smf.extend_from_slice(&3u16.to_be_bytes());
        smf.extend_from_slice(&480u16.to_be_bytes());
        smf.extend_from_slice(&conductor);
        smf.extend_from_slice(&strings);
        smf.extend_from_slice(&drums);

        let res = midi_bytes_to_maac_source(&smf, "Waltz Study").expect("import SMF");
        assert_eq!(res.track_count, 2);
        assert_eq!(res.note_count, 5);
        assert_eq!(res.meter, (3, 4));
        assert!((res.bpm - 96.0).abs() < 0.2);
        assert!(res.source.contains("1/3q"));
        assert!(res.source.contains("std/orchestra/1.0.0"));
        assert!(res.source.contains("std/studio/1.2.0"));

        let mut sources = BTreeMap::new();
        sources.insert("main.maac".into(), res.source);
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources,
            assets: BTreeMap::new(),
        };
        let plan =
            compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default()).expect("compile");
        assert!(plan.output().total_frames > 0);
    }

    fn make_smf(format: u16, division: u16, tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut smf = Vec::new();
        smf.extend_from_slice(b"MThd");
        smf.extend_from_slice(&6u32.to_be_bytes());
        smf.extend_from_slice(&format.to_be_bytes());
        smf.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
        smf.extend_from_slice(&division.to_be_bytes());
        for t in tracks {
            smf.extend_from_slice(t);
        }
        smf
    }

    #[test]
    fn smpte_i8_min_division_does_not_panic() {
        let trk = track_chunk(&[(0, &[0x90, 60, 100]), (100, &[0x80, 60, 0])]);
        for raw_div in [0x8000u16, 0x8028u16] {
            let smf = make_smf(1, raw_div, std::slice::from_ref(&trk));
            let parsed =
                parse_smf(&smf).expect("SMPTE i8::MIN division should parse without panic");
            assert_eq!(parsed.tracks.len(), 1);
            assert_eq!(parsed.tracks[0].notes.len(), 1);
        }
    }

    #[test]
    fn rejects_overflowing_header_len_and_handles_huge_chunk_len() {
        for bad_len in [u32::MAX, u32::MAX - 7, u32::MAX - 1] {
            let mut smf = Vec::new();
            smf.extend_from_slice(b"MThd");
            smf.extend_from_slice(&bad_len.to_be_bytes());
            smf.extend_from_slice(&1u16.to_be_bytes());
            smf.extend_from_slice(&1u16.to_be_bytes());
            smf.extend_from_slice(&480u16.to_be_bytes());
            let err = parse_smf(&smf).unwrap_err();
            assert!(err.contains("truncated MIDI `MThd` header"), "got: {err}");
        }

        // Valid MThd + MTrk whose declared chunk_len is u32::MAX must clamp cleanly without wrap.
        let mut body = Vec::new();
        body.extend_from_slice(&[
            0x00, 0x90, 60, 100, 0x60, 0x80, 60, 0, 0x00, 0xFF, 0x2F, 0x00,
        ]);
        let mut smf = Vec::new();
        smf.extend_from_slice(b"MThd");
        smf.extend_from_slice(&6u32.to_be_bytes());
        smf.extend_from_slice(&1u16.to_be_bytes());
        smf.extend_from_slice(&1u16.to_be_bytes());
        smf.extend_from_slice(&480u16.to_be_bytes());
        smf.extend_from_slice(b"MTrk");
        smf.extend_from_slice(&u32::MAX.to_be_bytes());
        smf.extend_from_slice(&body);
        let parsed = parse_smf(&smf).expect("clamped huge MTrk len should still parse");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].notes.len(), 1);
    }

    #[test]
    fn read_vlq_rejects_overlong_vlq_and_avoids_desync() {
        let mut cursor = 0usize;
        assert_eq!(
            read_vlq(&[0xFF, 0xFF, 0xFF, 0x7F], &mut cursor),
            Some(0x0FFF_FFFF)
        );
        assert_eq!(cursor, 4);

        let mut bad_cursor = 0usize;
        assert_eq!(
            read_vlq(&[0x81, 0x82, 0x83, 0x84, 0x00], &mut bad_cursor),
            None
        );

        // Track containing one valid note followed by a 5-byte VLQ and a trailing Note On
        // must stop cleanly instead of misparsing byte 5 as a status byte.
        let mut body = Vec::new();
        body.extend_from_slice(&[0x00, 0x90, 60, 100]);
        body.extend_from_slice(&[0x60, 0x80, 60, 0]);
        body.extend_from_slice(&[
            0x81, 0x82, 0x83, 0x84, 0x00, 0x90, 64, 100, 0x60, 0x80, 64, 0,
        ]);
        let mut trk = Vec::new();
        trk.extend_from_slice(b"MTrk");
        trk.extend_from_slice(&(body.len() as u32).to_be_bytes());
        trk.extend_from_slice(&body);
        let smf = make_smf(1, 480, &[trk]);
        let parsed = parse_smf(&smf).expect("valid prefix before invalid VLQ");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].notes.len(), 1);
        assert_eq!(parsed.tracks[0].notes[0].pitch, 60);
    }

    #[test]
    fn slugify_ident_caps_length_and_escapes_maac_keywords() {
        let long_slug = slugify_ident(&"a".repeat(250), "piano");
        assert!(long_slug.len() <= MAX_SLUG_BYTES);
        assert!(long_slug.len() + "_place_9999".len() <= MAX_IDENTIFIER_BYTES);

        for kw in [
            "instrument",
            "sample",
            "library",
            "voice",
            "harmony",
            "clip",
            "maac",
            "true",
            "false",
            "kit",
            "asset",
            "audio",
            "wavetable",
            "curve",
            "voicing",
            "voicings",
            "groove",
            "vary",
            "vibrato",
            "phrase",
            "preset",
            "piece",
        ] {
            let slug = slugify_ident(kw, "piano");
            assert_ne!(slug, kw, "keyword `{kw}` must be escaped");
            assert!(
                slug.ends_with("_trk"),
                "unexpected slug `{slug}` for `{kw}`"
            );
        }

        // End-to-end compilation with keyword project/track names and >128-byte track name.
        let long_name = "verylongtrackname_".repeat(12);
        let mut name_meta_long = vec![0xFF, 0x03];
        write_vlq(&mut name_meta_long, long_name.len() as u64);
        name_meta_long.extend_from_slice(long_name.as_bytes());
        let trk1 = track_chunk(&[
            (
                0,
                &[
                    0xFF, 0x03, 10, b'i', b'n', b's', b't', b'r', b'u', b'm', b'e', b'n', b't',
                ],
            ),
            (0, &[0x90, 60, 100]),
            (480, &[0x80, 60, 0]),
        ]);
        let trk2 = track_chunk(&[
            (
                0,
                &[0xFF, 0x03, 7, b'h', b'a', b'r', b'm', b'o', b'n', b'y'],
            ),
            (0, &[0x91, 64, 100]),
            (480, &[0x81, 64, 0]),
        ]);
        let trk3 = track_chunk(&[
            (0, &name_meta_long),
            (0, &[0x92, 67, 100]),
            (480, &[0x82, 67, 0]),
        ]);
        let smf = make_smf(1, 480, &[trk1, trk2, trk3]);
        let res =
            midi_bytes_to_maac_source(&smf, "library").expect("import with keywords & long id");
        let bundle = SourceBundle::new("main.maac", res.source);
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default())
            .expect("emitted .maac with keywords and long track names must compile");
    }

    #[test]
    fn late_initial_tempo_preserves_smf_default_120_bpm_at_zero() {
        let conductor = track_chunk(&[
            (1920, &[0xFF, 0x51, 0x03, 0x0A, 0x2C, 0x2B]), // 90 BPM starting at 4q
        ]);
        let notes = track_chunk(&[
            (0, &[0x90, 60, 100]),
            (480, &[0x80, 60, 0]),
            (1920, &[0x90, 64, 100]),
            (2400, &[0x80, 64, 0]),
        ]);
        let smf = make_smf(1, 480, &[conductor, notes]);
        let parsed = parse_smf(&smf).expect("parse late tempo");
        assert!((parsed.initial_bpm - 120.0).abs() < 1e-6);
        assert_eq!(parsed.tempo_changes.len(), 2);
        assert!((parsed.tempo_changes[0].0 - 0.0).abs() < 1e-6);
        assert!((parsed.tempo_changes[0].1 - 120.0).abs() < 1e-6);
        assert!((parsed.tempo_changes[1].0 - 4.0).abs() < 1e-6);
        assert!((parsed.tempo_changes[1].1 - 90.0).abs() < 0.1);

        let res = midi_bytes_to_maac_source(&smf, "late_tempo").expect("import late tempo");
        assert!(res.source.contains("(0q, 120bpm, step), (4q, 90bpm, step)"));
        let bundle = SourceBundle::new("main.maac", res.source);
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default())
            .expect("late tempo score must compile");
    }

    #[test]
    fn decimates_continuous_tempo_curve_to_max_source_tempo_points() {
        let mut tempo_msgs: Vec<(u64, [u8; 6])> = Vec::new();
        for i in 0..5_000u64 {
            // Vary by >= 0.5 BPM each step so deduplication keeps > 4096 raw points before decimation.
            let step = (i % 200) as f64;
            let bpm = 60.0
                + if (i / 200) % 2 == 0 {
                    step
                } else {
                    200.0 - step
                } * 0.5;
            let us = (60_000_000.0 / bpm).round() as u32;
            tempo_msgs.push((
                i * 10, // every 1/48q at 480 TPQ
                [
                    0xFF,
                    0x51,
                    0x03,
                    ((us >> 16) & 0xFF) as u8,
                    ((us >> 8) & 0xFF) as u8,
                    (us & 0xFF) as u8,
                ],
            ));
        }
        let refs: Vec<(u64, &[u8])> = tempo_msgs.iter().map(|(t, b)| (*t, b.as_slice())).collect();
        let conductor = track_chunk(&refs);
        let notes = track_chunk(&[(0, &[0x90, 60, 100]), (480, &[0x80, 60, 0])]);
        let smf = make_smf(1, 480, &[conductor, notes]);

        let parsed = parse_smf(&smf).expect("parse dense tempo curve");
        assert!(parsed.tempo_changes.len() <= MAX_SOURCE_TEMPO_POINTS);
        assert_eq!(parsed.tempo_changes.len(), MAX_SOURCE_TEMPO_POINTS);
        assert!((parsed.tempo_changes[0].0 - 0.0).abs() < 1e-6);
        assert!(parsed.tempo_changes.windows(2).all(|w| w[1].0 > w[0].0));

        let res = midi_bytes_to_maac_source(&smf, "dense_tempo").expect("import dense tempo");
        let bundle = SourceBundle::new("main.maac", res.source);
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::song())
            .expect("decimated tempo score must compile within MAX_SOURCE_TEMPO_POINTS");
    }

    #[test]
    fn splits_format1_multichannel_non_drum_track_preserving_programs() {
        let multi = track_chunk(&[
            (0, &[0xFF, 0x03, 5, b'M', b'u', b'l', b't', b'i']),
            (0, &[0xC0, 48]), // ch 0 -> strings
            (0, &[0xC1, 33]), // ch 1 -> bass
            (0, &[0x90, 72, 100]),
            (480, &[0x80, 72, 0]),
            (0, &[0x91, 40, 100]),
            (480, &[0x81, 40, 0]),
        ]);
        let smf = make_smf(1, 480, &[multi]);
        let parsed = parse_smf(&smf).expect("parse format 1 multi-channel track");
        assert_eq!(parsed.tracks.len(), 2);
        assert_eq!(parsed.tracks[0].channel, 0);
        assert_eq!(parsed.tracks[0].program, Some(48));
        assert_eq!(parsed.tracks[0].notes.len(), 1);
        assert_eq!(parsed.tracks[0].notes[0].pitch, 72);
        assert_eq!(parsed.tracks[1].channel, 1);
        assert_eq!(parsed.tracks[1].program, Some(33));
        assert_eq!(parsed.tracks[1].notes.len(), 1);
        assert_eq!(parsed.tracks[1].notes[0].pitch, 40);

        let res = midi_bytes_to_maac_source(&smf, "multi_ch").expect("import multi-channel");
        assert_eq!(res.track_count, 2);
        assert_eq!(res.tracks[0].instrument, "violins");
        assert_eq!(res.tracks[1].instrument, "bass");
        let bundle = SourceBundle::new("main.maac", res.source);
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default())
            .expect("split multi-channel score must compile");
    }

    #[test]
    fn resets_running_status_on_meta_and_sysex_events() {
        for separator in [
            vec![0xFF, 0x01, 0x02, b'o', b'k'], // Meta event
            vec![0xF0, 0x02, 0x7E, 0xF7],       // SysEx F0
            vec![0xF7, 0x02, 0x7E, 0xF7],       // SysEx F7
        ] {
            let mut body = Vec::new();
            // Valid Note On + running-status Note Off (vel 0) on pitch 60.
            body.extend_from_slice(&[0x00, 0x90, 60, 100]);
            body.extend_from_slice(&[0x60, 60, 0]);
            // Meta or SysEx event cancels running status per SMF spec.
            body.push(0x00);
            body.extend_from_slice(&separator);
            // Bare data bytes with no status must NOT be parsed as Note On 64.
            body.extend_from_slice(&[0x60, 64, 100, 0x60, 64, 0, 0x00, 0xFF, 0x2F, 0x00]);
            let mut trk = Vec::new();
            trk.extend_from_slice(b"MTrk");
            trk.extend_from_slice(&(body.len() as u32).to_be_bytes());
            trk.extend_from_slice(&body);
            let smf = make_smf(1, 480, &[trk]);
            let parsed = parse_smf(&smf).expect("parse track with running status reset");
            assert_eq!(parsed.tracks.len(), 1);
            assert_eq!(parsed.tracks[0].notes.len(), 1);
            assert_eq!(parsed.tracks[0].notes[0].pitch, 60);
        }
    }
}
