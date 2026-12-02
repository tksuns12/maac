//! Pure-Rust Standard MIDI File (`.mid`) import and export for MaaC Studio.
//!
//! - **Export (`export_project_to_midi`):** writes a DAW-friendly Format 1
//!   multi-track SMF (480 TPQ) with tempo, time signature, per-track names,
//!   GM program hints, and GM Channel 10 drum mapping, while also consulting
//!   `maac::interchange::export_midi1_smf` for the official MaaC/1 §25 loss count.
//! - **Import (`midi_bytes_to_maac_source`):** parses Format 0 / 1 / 2 SMF files
//!   (both PPQ and SMPTE timing divisions, including `export_midi1_smf`'s 1ms
//!   SMPTE output) and emits a clean, idiomatic, playable `.maac` project wired
//!   to `std/studio/1.2.0`, `std/orchestra/1.0.0`, and `std/acoustic/1.0.0`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[cfg(test)]
use maac::interchange::MidiExport;
use maac::interchange::{export_midi1_smf, AdapterPolicy};
#[cfg(test)]
use maac::PlanArtifact;

use crate::editor::{format_q, midi_to_pitch_symbol};
use crate::project::ProjectData;

const EXPORT_TPQ: u16 = 480;
/// Quantization grid for imported `.maac` note times: 1/48 of a quarter note
/// represents 1/16ths (`3/48`), 1/8ths (`6/48`), dotted values, AND 8th/16th
/// triplets (`16/48 = 1/3`, `8/48 = 1/6`) exactly without huge fractions.
const IMPORT_SUBDIV_PER_Q: f64 = 48.0;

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

#[derive(Clone, Debug)]
pub struct MidiImportResult {
    pub source: String,
    pub track_count: usize,
    pub note_count: usize,
    pub bpm: f64,
    pub meter: (u32, u32),
}

#[derive(Clone, Debug)]
pub struct MidiExportSummary {
    pub bytes: Vec<u8>,
    pub track_count: usize,
    pub note_count: usize,
    pub hit_count: usize,
    pub interchange_losses: usize,
}

#[derive(Clone, Copy, Debug)]
enum Division {
    Ppq(u16),
    Smpte { ticks_per_sec: f64 },
}

/// Export using MaaC core's official §25 MIDI 1.0 interchange adapter
/// (Format 0, 1ms SMPTE ticks, with certified `LossReport`).
#[cfg(test)]
pub fn export_project_to_interchange_smf(plan: &PlanArtifact) -> Result<MidiExport, String> {
    export_midi1_smf(plan, &AdapterPolicy::default()).map_err(|err| err.to_string())
}

/// Export a compiled Studio project to a DAW-friendly Format 1 multi-track SMF
/// (480 TPQ, tempo + time signature + named tracks + GM Channel 10 drums).
pub fn export_project_to_midi(project: &ProjectData) -> Result<MidiExportSummary, String> {
    let interchange_losses = export_midi1_smf(&project.plan, &AdapterPolicy::default())
        .map(|ex| ex.loss_report.losses.len())
        .unwrap_or(0);

    let bpm = (project.tempo_bpm as f64).clamp(20.0, 360.0);
    let us_per_quarter = ((60_000_000.0 / bpm).round() as u32).clamp(166_667, 3_000_000);
    let meter_num = project.beats_per_bar_at(0).clamp(1, 16) as u8;
    // Denom exponent: 2 => 4 (quarter note)
    let meter_den_exp: u8 = 2;

    let mut chunks: Vec<Vec<u8>> = Vec::new();

    // Track 0: Conductor track (title, time signature, tempo map)
    {
        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        let title_bytes = project.title.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, title_bytes.len() as u64);
        name_meta.extend_from_slice(title_bytes);
        events.push((0, 0, name_meta));

        events.push((
            0,
            1,
            vec![0xFF, 0x58, 0x04, meter_num, meter_den_exp, 24, 8],
        ));

        // Emit tempo points from plan_json if available, otherwise initial BPM.
        let mut tempo_points: Vec<(u64, u32)> = Vec::new();
        if let Some(pts) = project
            .plan_json
            .as_deref()
            .and_then(|j| j.pointer("/tempo/points"))
            .and_then(|v| v.as_array())
        {
            for pt in pts {
                let q = pt.get("at_q").and_then(parse_json_f64).unwrap_or(0.0);
                let pt_bpm = pt.get("bpm").and_then(parse_json_f64).unwrap_or(bpm);
                if pt_bpm > 1.0 {
                    let tick = (q.max(0.0) * EXPORT_TPQ as f64).round() as u64;
                    let us = ((60_000_000.0 / pt_bpm).round() as u32).clamp(166_667, 3_000_000);
                    tempo_points.push((tick, us));
                }
            }
        }
        if tempo_points.is_empty() {
            tempo_points.push((0, us_per_quarter));
        }
        for (tick, us) in tempo_points {
            events.push((
                tick,
                2,
                vec![
                    0xFF,
                    0x51,
                    0x03,
                    ((us >> 16) & 0xFF) as u8,
                    ((us >> 8) & 0xFF) as u8,
                    (us & 0xFF) as u8,
                ],
            ));
        }
        chunks.push(encode_track_chunk(events));
    }

    // Track 1..N: One MIDI track per non-empty MaaC track
    let mut next_melodic_ch: u8 = 0;
    let mut exported_tracks = 0usize;
    let mut exported_notes = 0usize;
    let mut exported_hits = 0usize;

    for (tidx, track) in project.tracks.iter().enumerate() {
        let track_notes: Vec<_> = project
            .notes
            .iter()
            .filter(|n| n.track_idx == tidx)
            .collect();
        let track_hits: Vec<_> = project
            .hits
            .iter()
            .filter(|h| h.track_idx == tidx)
            .collect();
        if track_notes.is_empty() && track_hits.is_empty() {
            continue;
        }

        let is_drum_track = !track_hits.is_empty() && track_notes.is_empty();
        let ch = if is_drum_track {
            9u8 // General MIDI Channel 10 (0-based 9)
        } else {
            let assigned = next_melodic_ch;
            next_melodic_ch = (next_melodic_ch + 1) % 16;
            if next_melodic_ch == 9 {
                next_melodic_ch = 10;
            }
            assigned
        };

        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        // Track Name Meta
        let name_bytes = track.name.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, name_bytes.len() as u64);
        name_meta.extend_from_slice(name_bytes);
        events.push((0, 0, name_meta));

        if !is_drum_track {
            let prog = guess_gm_program_from_track_name(&track.name);
            events.push((0, 1, vec![0xC0 | (ch & 0x0F), prog & 0x7F]));
        }

        for note in track_notes {
            let on_q = project.frame_to_score_q(note.on_frame).max(0.0);
            let off_q = project.frame_to_score_q(note.off_frame).max(on_q + 0.05);
            let on_tick = (on_q * EXPORT_TPQ as f64).round() as u64;
            let off_tick = ((off_q * EXPORT_TPQ as f64).round() as u64).max(on_tick + 1);
            let key = (note.midi_pitch.round() as i32).clamp(0, 127) as u8;
            let vel = ((note.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            events.push((on_tick, 3, vec![0x90 | (ch & 0x0F), key, vel]));
            events.push((off_tick, 2, vec![0x80 | (ch & 0x0F), key, 0]));
            exported_notes += 1;
        }

        for hit in track_hits {
            let on_q = project.frame_to_score_q(hit.on_frame).max(0.0);
            let on_tick = (on_q * EXPORT_TPQ as f64).round() as u64;
            let off_tick = on_tick + (EXPORT_TPQ as u64 / 4).max(1);
            let key = studio_drum_key_to_gm_note(&hit.key);
            let vel = ((hit.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            let drum_ch = 9u8;
            events.push((on_tick, 3, vec![0x90 | drum_ch, key, vel]));
            events.push((off_tick, 2, vec![0x80 | drum_ch, key, 0]));
            exported_hits += 1;
        }

        chunks.push(encode_track_chunk(events));
        exported_tracks += 1;
    }

    let ntrks = u16::try_from(chunks.len())
        .map_err(|_| "project has too many tracks for SMF header".to_string())?;
    let mut out = Vec::new();
    out.extend_from_slice(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // Format 1 (multi-track)
    out.extend_from_slice(&ntrks.to_be_bytes());
    out.extend_from_slice(&EXPORT_TPQ.to_be_bytes());
    for chunk in chunks {
        out.extend_from_slice(&chunk);
    }

    Ok(MidiExportSummary {
        bytes: out,
        track_count: exported_tracks,
        note_count: exported_notes,
        hit_count: exported_hits,
        interchange_losses,
    })
}

fn encode_track_chunk(mut events: Vec<(u64, u8, Vec<u8>)>) -> Vec<u8> {
    // Sort by (tick, priority) so Note Off (2) fires before Note On (3) at same tick.
    events.sort_by_key(|(tick, prio, _)| (*tick, *prio));
    let mut body = Vec::new();
    let mut last_tick = 0u64;
    for (tick, _, bytes) in events {
        let delta = tick.saturating_sub(last_tick);
        write_vlq(&mut body, delta);
        body.extend_from_slice(&bytes);
        last_tick = tick;
    }
    // End of Track meta event
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let mut chunk = Vec::with_capacity(8 + body.len());
    chunk.extend_from_slice(b"MTrk");
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(&body);
    chunk
}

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

/// Parse a Standard MIDI File (`.mid`) into musical quarter-note tracks.
pub fn parse_smf(bytes: &[u8]) -> Result<ParsedMidiFile, String> {
    if bytes.len() < 14 {
        return Err("file is too short to be a Standard MIDI File".into());
    }
    if &bytes[0..4] != b"MThd" {
        return Err("invalid MIDI header (missing `MThd`)".into());
    }
    let header_len = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if header_len < 6 || 8 + header_len > bytes.len() {
        return Err("truncated MIDI `MThd` header".into());
    }
    let format = u16::from_be_bytes([bytes[8], bytes[9]]);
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
        let fps = match -fps_i8 {
            24 => 24.0,
            25 => 25.0,
            29 => 29.97,
            30 => 30.0,
            other if other > 0 => other as f64,
            _ => 25.0,
        };
        let tpf = (raw_div & 0x00FF).max(1) as f64;
        Division::Smpte {
            ticks_per_sec: fps * tpf,
        }
    };

    let mut pos = 8 + header_len;
    let mut raw_tracks: Vec<&[u8]> = Vec::with_capacity(declared_tracks);
    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(chunk_len).min(bytes.len());
        if chunk_id == b"MTrk" {
            raw_tracks.push(&bytes[pos..end]);
        }
        pos = end;
    }
    if raw_tracks.is_empty() {
        return Err("MIDI file contains no `MTrk` track chunks".into());
    }

    // Raw event collection across all tracks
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
        let mut running_status: u8 = 0;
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
                if peek < 0xF0 {
                    running_status = peek;
                }
                peek
            } else {
                if running_status < 0x80 {
                    break;
                }
                running_status
            };

            match status {
                0xFF => {
                    // Meta event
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
                            let us = ((data[0] as u32) << 16)
                                | ((data[1] as u32) << 8)
                                | (data[2] as u32);
                            if us > 0 {
                                let bpm = (60_000_000.0 / us as f64).clamp(20.0, 360.0);
                                tempo_events.push((tick, bpm));
                            }
                        }
                        0x58 if data.len() >= 2 => {
                            if meter.is_none() {
                                let num = (data[0] as u32).clamp(1, 16);
                                let den_pow = (data[1] as u32).min(5);
                                let den = 1u32 << den_pow;
                                meter = Some((num, den));
                            }
                        }
                        0x2F => break,
                        _ => {}
                    }
                }
                0xF0 | 0xF7 => {
                    // SysEx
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
                            if cursor + 2 > track_bytes.len() {
                                break;
                            }
                            let d1 = track_bytes[cursor] & 0x7F;
                            let d2 = track_bytes[cursor + 1] & 0x7F;
                            cursor += 2;
                            if msg_type == 0x90 && d2 > 0 {
                                let vel = (d2 as f32 / 127.0).clamp(0.05, 1.0);
                                active.entry((ch, d1)).or_default().push_back((tick, vel));
                            } else if msg_type == 0x80 || (msg_type == 0x90 && d2 == 0) {
                                if let Some(queue) = active.get_mut(&(ch, d1)) {
                                    if let Some((on_tick, vel)) = queue.pop_front() {
                                        notes.push(RawNote {
                                            on_tick,
                                            off_tick: tick.max(on_tick + 1),
                                            pitch: d1,
                                            velocity: vel,
                                            channel: ch,
                                        });
                                    }
                                }
                            }
                        }
                        0xC0 | 0xD0 => {
                            if cursor + 1 > track_bytes.len() {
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
                _ => {
                    // System common/realtime — advance safely
                    match status {
                        0xF1 | 0xF3 => cursor = (cursor + 1).min(track_bytes.len()),
                        0xF2 => cursor = (cursor + 2).min(track_bytes.len()),
                        _ => {}
                    }
                }
            }
        }

        // Close any hanging notes at track end
        for ((ch, pitch), queue) in active {
            for (on_tick, vel) in queue {
                let fallback_dur = match division {
                    Division::Ppq(ppq) => (ppq as u64 / 2).max(1),
                    Division::Smpte { ticks_per_sec } => (ticks_per_sec * 0.25).round() as u64,
                };
                let off_tick = tick.max(on_tick + fallback_dur.max(1));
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

    // Normalize tempo map
    tempo_events.sort_by_key(|(t, _)| *t);
    let initial_bpm = tempo_events.first().map(|(_, b)| *b).unwrap_or(120.0);
    let tick_to_q = |t: u64| -> f64 {
        match division {
            Division::Ppq(ppq) => t as f64 / ppq as f64,
            Division::Smpte { ticks_per_sec } => {
                let secs = t as f64 / ticks_per_sec.max(1.0);
                secs * (initial_bpm / 60.0)
            }
        }
    };

    let mut tempo_changes: Vec<(f64, f64)> = Vec::new();
    for (t, b) in tempo_events {
        let q = (tick_to_q(t) * IMPORT_SUBDIV_PER_Q).round() / IMPORT_SUBDIV_PER_Q;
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
    if tempo_changes.is_empty() {
        tempo_changes.push((0.0, initial_bpm));
    } else if tempo_changes[0].0 > 1e-6 {
        tempo_changes.insert(0, (0.0, initial_bpm));
    }

    let (meter_num, meter_den) = meter.unwrap_or((4, 4));

    // Convert raw tracks into logical musical tracks (splitting Format 0 channels
    // or mixed drum/melodic tracks cleanly).
    let mut logical_tracks: Vec<ParsedMidiTrack> = Vec::new();
    for raw in parsed_raw_tracks {
        if raw.notes.is_empty() {
            continue;
        }
        let distinct_channels: BTreeSet<u8> = raw.notes.iter().map(|n| n.channel).collect();
        let should_split = (format == 0 && distinct_channels.len() > 1)
            || (distinct_channels.contains(&9) && distinct_channels.len() > 1);

        if should_split {
            let mut by_ch: BTreeMap<u8, Vec<ParsedMidiNote>> = BTreeMap::new();
            for n in raw.notes {
                let start_q = tick_to_q(n.on_tick);
                let dur_q = (tick_to_q(n.off_tick) - start_q).max(1.0 / IMPORT_SUBDIV_PER_Q);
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
                    let dur_q = (tick_to_q(n.off_tick) - start_q).max(1.0 / IMPORT_SUBDIV_PER_Q);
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
        val = (val << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            return Some(val);
        }
    }
    Some(val)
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

    // Check GM Program Change first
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

    // Fallback: inspect track name hint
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

fn guess_gm_program_from_track_name(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("epiano") || lower.contains("rhodes") || lower.contains("electric_piano") {
        4
    } else if lower.contains("nylon") {
        24
    } else if lower.contains("steel") {
        25
    } else if lower.contains("muted") {
        28
    } else if lower.contains("guitar") || lower.contains("gtr") {
        27
    } else if lower.contains("bass") {
        33
    } else if lower.contains("violin") || lower.contains("string") {
        48
    } else if lower.contains("viola") {
        41
    } else if lower.contains("cello") {
        42
    } else if lower.contains("harp") {
        46
    } else if lower.contains("pad") {
        89
    } else {
        0 // Acoustic Grand Piano
    }
}

fn gm_drum_note_to_studio_key(midi: u8) -> &'static str {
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

fn studio_drum_key_to_gm_note(key: &str) -> u8 {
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

fn slugify_ident(raw: &str, fallback: &str) -> String {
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
    if out.is_empty() || !out.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        out = format!("{fallback}_{out}");
        while out.ends_with('_') {
            out.pop();
        }
    }
    // Avoid MaaC reserved keywords
    if matches!(
        out.as_str(),
        "project"
            | "tempo"
            | "meter"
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
            | "clock"
            | "metre"
            | "mix"
    ) {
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

/// Convert raw `.mid` bytes into a complete, ready-to-compile `.maac` project source.
pub fn midi_bytes_to_maac_source(
    bytes: &[u8],
    project_name: &str,
) -> Result<MidiImportResult, String> {
    let parsed = parse_smf(bytes)?;
    let proj_id = slugify_ident(project_name, "midi_song");

    // Compute total score length in quarter notes, rounded up to a whole bar.
    let bar_q = (parsed.meter_num as f64) * (4.0 / parsed.meter_den as f64);
    let max_end_q = parsed
        .tracks
        .iter()
        .flat_map(|t| t.notes.iter())
        .map(|n| n.start_q + n.dur_q)
        .fold(bar_q, f64::max);
    let total_bars = (max_end_q / bar_q).ceil().max(1.0);
    let total_q_ticks = ((total_bars * bar_q) * IMPORT_SUBDIV_PER_Q).ceil() as i64;
    let total_q_str = format_q(total_q_ticks.max(48), IMPORT_SUBDIV_PER_Q as i64);

    // Map tracks to stdlib instruments and collect required imports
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
    src.push_str("// Imported from Standard MIDI File (.mid) by MaaC Studio\n");
    src.push_str("maac 1;\n\n");
    src.push_str(&format!(
        "project {proj_id} {{\n  score = [0q, {total_q_str}];\n  rate = 48000Hz;\n  tail = 2s;\n  tempo = &clock;\n  meter = &metre;\n  output = &mix:out;\n}}\n\n"
    ));

    // Tempo points
    let mut tempo_pts = Vec::new();
    for (q, bpm) in &parsed.tempo_changes {
        let q_ticks = (q.max(0.0) * IMPORT_SUBDIV_PER_Q).round() as i64;
        let q_str = format_q(q_ticks, IMPORT_SUBDIV_PER_Q as i64);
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
            let at_ticks = (n.start_q.max(0.0) * IMPORT_SUBDIV_PER_Q)
                .round()
                .clamp(0.0, (total_q_ticks - 1).max(0) as f64) as i64;
            let at_str = format_q(at_ticks, IMPORT_SUBDIV_PER_Q as i64);
            let vel_pct = ((n.velocity.clamp(0.05, 1.0) * 100.0).round() as i64).clamp(5, 100);
            if e.inst.is_kit {
                let key = gm_drum_note_to_studio_key(n.pitch);
                src.push_str(&format!(
                    "  hit h{} {{ at = {at_str}; key = \"{key}\"; velocity = {vel_pct}/100; }}\n",
                    i + 1
                ));
            } else {
                let max_dur = (total_q_ticks - at_ticks).max(1);
                let dur_ticks = ((n.dur_q * IMPORT_SUBDIV_PER_Q).round() as i64).clamp(1, max_dur);
                let dur_str = format_q(dur_ticks, IMPORT_SUBDIV_PER_Q as i64);
                let sym = midi_to_pitch_symbol(n.pitch as i32);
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
    })
}

fn parse_json_f64(value: &serde_json::Value) -> Option<f64> {
    if let Some(f) = value.as_f64() {
        return Some(f);
    }
    let s = value.as_str()?;
    if let Some((n, d)) = s.split_once('/') {
        let num: f64 = n.trim().parse().ok()?;
        let den: f64 = d.trim().parse().ok()?;
        (den != 0.0).then_some(num / den)
    } else {
        s.trim().parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;
    use maac::bundle::SourceBundle;
    use maac::compiler::compile_bundle_artifact_with_limits;
    use maac::plan::PlanLimits;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn compile_generated_maac(src: &str) -> PlanArtifact {
        let mut sources = BTreeMap::new();
        sources.insert("imported.maac".into(), src.to_owned());
        let bundle = SourceBundle {
            entry: "imported.maac".into(),
            sources,
            assets: BTreeMap::new(),
        };
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default())
            .expect("generated .maac from MIDI must compile cleanly")
    }

    #[test]
    fn round_trips_hello_via_format1_and_interchange_smf() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello.maac");

        // 1. Export DAW-friendly Format 1 multi-track PPQ MIDI
        let f1 = export_project_to_midi(&proj).expect("export Format 1 MIDI");
        assert!(f1.bytes.starts_with(b"MThd"));
        assert_eq!(f1.track_count, 2, "hello has piano + drums");
        assert!(f1.note_count > 0 && f1.hit_count > 0);

        let reimported =
            midi_bytes_to_maac_source(&f1.bytes, "Hello From MIDI").expect("import Format 1 MIDI");
        assert_eq!(reimported.track_count, 2);
        assert_eq!(reimported.note_count, f1.note_count + f1.hit_count);
        assert!((reimported.bpm - 84.0).abs() < 0.5);
        assert!(reimported.source.contains("studio.drums"));
        assert!(reimported.source.contains("studio.piano"));
        let plan_f1 = compile_generated_maac(&reimported.source);
        assert!(plan_f1.output().total_frames > 0);

        // 2. Also verify importing MaaC core's official §25 Format 0 SMPTE 1ms export
        let official =
            export_project_to_interchange_smf(&proj.plan).expect("export official §25 SMF");
        assert!(official.bytes.starts_with(b"MThd"));
        let reimported_f0 = midi_bytes_to_maac_source(&official.bytes, "Hello Official SMF")
            .expect("import Format 0 SMPTE SMF");
        assert!(reimported_f0.note_count >= f1.note_count);
        let plan_f0 = compile_generated_maac(&reimported_f0.source);
        assert!(plan_f0.output().total_frames > 0);
    }

    #[test]
    fn imports_synthetic_multitrack_smf_with_triplets_meter_and_gm_programs() {
        // Build a synthetic Format 1 SMF: 480 TPQ, 3/4 meter, 96 BPM,
        // Track 1 = GM 48 (Strings -> orchestra.violins) with triplets,
        // Track 2 = GM 24 (Nylon Guitar -> acoustic.nylon_guitar),
        // Track 3 = Ch 10 Drums (kick + snare + hat).
        let conductor = encode_track_chunk(vec![
            (0, 0, vec![0xFF, 0x58, 0x04, 3, 2, 24, 8]),      // 3/4
            (0, 1, vec![0xFF, 0x51, 0x03, 0x09, 0x89, 0x68]), // 625000 us = 96 BPM
        ]);
        let strings_trk = encode_track_chunk(vec![
            (0, 0, vec![0xC0, 48]),       // GM Strings
            (0, 1, vec![0x90, 67, 100]),  // G4 @ 0
            (160, 1, vec![0x80, 67, 0]),  // 1/3q triplet
            (160, 2, vec![0x90, 69, 96]), // A4 @ 1/3q
            (320, 1, vec![0x80, 69, 0]),
            (320, 2, vec![0x90, 71, 104]), // B4 @ 2/3q
            (480, 1, vec![0x80, 71, 0]),
        ]);
        let guitar_trk = encode_track_chunk(vec![
            (0, 0, vec![0xC1, 24]), // GM Nylon Guitar
            (0, 1, vec![0x91, 55, 90]),
            (1440, 1, vec![0x81, 55, 0]), // full 3/4 bar
        ]);
        let drums_trk = encode_track_chunk(vec![
            (0, 1, vec![0x99, 36, 110]), // kick
            (120, 1, vec![0x89, 36, 0]),
            (480, 1, vec![0x99, 42, 80]), // hat
            (600, 1, vec![0x89, 42, 0]),
            (960, 1, vec![0x99, 38, 100]), // snare
            (1080, 1, vec![0x89, 38, 0]),
        ]);

        let mut smf = Vec::new();
        smf.extend_from_slice(b"MThd");
        smf.extend_from_slice(&6u32.to_be_bytes());
        smf.extend_from_slice(&1u16.to_be_bytes());
        smf.extend_from_slice(&4u16.to_be_bytes());
        smf.extend_from_slice(&480u16.to_be_bytes());
        smf.extend_from_slice(&conductor);
        smf.extend_from_slice(&strings_trk);
        smf.extend_from_slice(&guitar_trk);
        smf.extend_from_slice(&drums_trk);

        let res = midi_bytes_to_maac_source(&smf, "Waltz Study").expect("import synthetic SMF");
        assert_eq!(res.track_count, 3);
        assert_eq!(res.note_count, 7);
        assert_eq!(res.meter, (3, 4));
        assert!((res.bpm - 96.0).abs() < 0.2);
        assert!(res.source.contains("std/orchestra/1.0.0"));
        assert!(res.source.contains("std/acoustic/1.0.0"));
        assert!(res.source.contains("std/studio/1.2.0"));
        assert!(
            res.source.contains("1/3q"),
            "triplet timing must be preserved"
        );
        let plan = compile_generated_maac(&res.source);
        assert!(plan.output().total_frames > 0);
    }
}
