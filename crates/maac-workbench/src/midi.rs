//! Pure-Rust Standard MIDI File (`.mid`) Format 1 multi-track / single-track
//! export shared by MaaC Studio and MaaC Arranger, plus re-exports of core
//! `maac::midi_import` for `.mid` -> `.maac` parsing and conversion.

pub use maac::midi_import::{
    format_q, gcd_i64, gm_drum_note_to_studio_key, midi_bytes_to_maac_source,
    midi_bytes_to_maac_source_with_options, midi_to_pitch_symbol, parse_smf, pitch_symbol_to_midi,
    reduce_frac, slugify_ident, studio_drum_key_to_gm_note, ImportedMidiTrackSummary,
    MidiImportOptions, MidiImportResult, ParsedMidiFile, ParsedMidiNote, ParsedMidiTrack,
};

const EXPORT_TPQ: u16 = 480;

#[derive(Clone, Debug)]
pub struct MidiExportNote {
    pub start_q: f64,
    pub end_q: f64,
    pub midi_pitch: u8,
    pub velocity: f32,
}

#[derive(Clone, Debug)]
pub struct MidiExportHit {
    pub start_q: f64,
    pub key: String,
    pub velocity: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MidiExportControlKind {
    /// Standard 7-bit MIDI Control Change (`cc`: `0..=127`, `value`: `0.0..=1.0`).
    /// Standard orchestra/synth bindings:
    /// - CC1  = Modulation / Dynamics (`pressure` expression)
    /// - CC11 = Expression (`pressure` / `gain` expression & track `level` automation)
    /// - CC74 = Brightness / Timbre (`timbre` expression)
    Cc { cc: u8, value: f32 },
    /// 14-bit MIDI Pitch Bend normalized to `0.0..=1.0` (`0.5` = center / 0 cents,
    /// using standard ±2 semitones / ±200 cents bend range).
    PitchBend { value: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MidiExportControl {
    pub at_q: f64,
    pub kind: MidiExportControlKind,
}

#[derive(Clone, Debug)]
pub struct MidiExportTrack {
    pub name: String,
    /// Optional explicit 0-based MIDI channel (`0..=15`); `None` auto-assigns
    /// (channel 9 for drum tracks, sequential non-9 channels for melodic tracks).
    pub channel: Option<u8>,
    pub notes: Vec<MidiExportNote>,
    /// Optional momentary keyswitch notes emitted strictly before musical NoteOn at equal ticks.
    pub keyswitches: Vec<MidiExportNote>,
    pub hits: Vec<MidiExportHit>,
    /// Optional time-ordered MIDI CC / Pitch Bend expression events for this track.
    pub controls: Vec<MidiExportControl>,
}

#[derive(Clone, Debug)]
pub struct MidiExportRequest {
    pub title: String,
    pub initial_bpm: f64,
    /// Optional `(at_q, bpm)` tempo points; falls back to `(0.0, initial_bpm)` if empty.
    pub tempo_points: Vec<(f64, f64)>,
    pub meter_num: u8,
    pub meter_den_exp: u8,
    pub tracks: Vec<MidiExportTrack>,
    pub interchange_losses: usize,
}

#[derive(Clone, Debug)]
pub struct MidiExportSummary {
    pub bytes: Vec<u8>,
    pub track_count: usize,
    pub note_count: usize,
    pub hit_count: usize,
    pub control_count: usize,
    pub keyswitch_count: usize,
    pub interchange_losses: usize,
}

/// Export one or more tracks into a DAW-friendly Format 1 SMF (480 TPQ) with
/// conductor tempo/meter track, named tracks, GM programs, and Ch 10 drums.
pub fn export_smf_format1(req: &MidiExportRequest) -> Result<MidiExportSummary, String> {
    let bpm = req.initial_bpm.clamp(20.0, 360.0);
    let us_per_quarter = ((60_000_000.0 / bpm).round() as u32).clamp(166_667, 3_000_000);
    let meter_num = req.meter_num.clamp(1, 16);
    let meter_den_exp = req.meter_den_exp.min(5);

    let mut chunks: Vec<Vec<u8>> = Vec::new();

    // Track 0: Conductor track (title, time signature, tempo map)
    {
        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        let title_bytes = req.title.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, title_bytes.len() as u64);
        name_meta.extend_from_slice(title_bytes);
        events.push((0, 0, name_meta));

        events.push((
            0,
            1,
            vec![0xFF, 0x58, 0x04, meter_num, meter_den_exp, 24, 8],
        ));

        let mut tempo_points: Vec<(u64, u32)> = Vec::new();
        for &(q, pt_bpm) in &req.tempo_points {
            if pt_bpm.is_finite() && pt_bpm > 1.0 {
                let tick = (q.max(0.0) * f64::from(EXPORT_TPQ)).round() as u64;
                let us = ((60_000_000.0 / pt_bpm).round() as u32).clamp(166_667, 3_000_000);
                tempo_points.push((tick, us));
            }
        }
        if tempo_points.is_empty() {
            tempo_points.push((0, us_per_quarter));
        }
        tempo_points.sort_by_key(|&(tick, _)| tick);
        let mut dedup_tempo: Vec<(u64, u32)> = Vec::with_capacity(tempo_points.len());
        for (tick, us) in tempo_points {
            if let Some(last) = dedup_tempo.last_mut() {
                if last.0 == tick {
                    last.1 = us;
                    continue;
                }
                if last.1 == us {
                    continue;
                }
            }
            dedup_tempo.push((tick, us));
        }
        for (tick, us) in dedup_tempo {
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

    // Track 1..N: One MIDI track per non-empty track
    let mut next_melodic_ch: u8 = 0;
    let mut exported_tracks = 0usize;
    let mut exported_notes = 0usize;
    let mut exported_hits = 0usize;
    let mut exported_controls = 0usize;
    let mut exported_keyswitches = 0usize;

    for track in &req.tracks {
        if track.notes.is_empty() && track.hits.is_empty() {
            continue;
        }
        let is_drum_track = !track.hits.is_empty() && track.notes.is_empty();
        let ch = if let Some(explicit) = track.channel {
            explicit.min(15)
        } else if is_drum_track {
            9u8
        } else {
            let assigned = next_melodic_ch;
            next_melodic_ch = (next_melodic_ch + 1) % 16;
            if next_melodic_ch == 9 {
                next_melodic_ch = 10;
            }
            assigned
        };

        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        let name_bytes = track.name.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, name_bytes.len() as u64);
        name_meta.extend_from_slice(name_bytes);
        events.push((0, 0, name_meta));

        if !is_drum_track {
            let prog = guess_gm_program_from_track_name(&track.name);
            events.push((0, 1, vec![0xC0 | (ch & 0x0F), prog & 0x7F]));
        }

        // Priority order at identical ticks:
        //   0 = Track name meta
        //   1 = Program change
        //   2 = Note Off (release previous note before new CC/NoteOn)
        //   3 = Control Change / Pitch Bend (expression & UACC CC32 arrive right before Keyswitch/NoteOn)
        //   4 = Keyswitch Note On (arrives strictly before musical Note On at equal ticks)
        //   5 = Musical Note On / Drum Hit Note On
        for ctrl in &track.controls {
            let tick = (ctrl.at_q.max(0.0) * f64::from(EXPORT_TPQ)).round() as u64;
            let bytes = match ctrl.kind {
                MidiExportControlKind::Cc { cc, value } => {
                    let v7 = ((value.clamp(0.0, 1.0) * 127.0).round() as u8).min(127);
                    vec![0xB0 | (ch & 0x0F), cc & 0x7F, v7]
                }
                MidiExportControlKind::PitchBend { value } => {
                    let bend14 = ((value.clamp(0.0, 1.0) * 16_383.0).round() as u16).min(16_383);
                    let lsb = (bend14 & 0x7F) as u8;
                    let msb = ((bend14 >> 7) & 0x7F) as u8;
                    vec![0xE0 | (ch & 0x0F), lsb, msb]
                }
            };
            events.push((tick, 3, bytes));
            exported_controls += 1;
        }

        for ks in &track.keyswitches {
            let on_q = ks.start_q.max(0.0);
            let off_q = ks.end_q.max(on_q + 0.02);
            let on_tick = (on_q * f64::from(EXPORT_TPQ)).round() as u64;
            let off_tick = ((off_q * f64::from(EXPORT_TPQ)).round() as u64).max(on_tick + 1);
            let key = ks.midi_pitch.min(127);
            let vel = ((ks.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            events.push((on_tick, 4, vec![0x90 | (ch & 0x0F), key, vel]));
            events.push((off_tick, 2, vec![0x80 | (ch & 0x0F), key, 0]));
            exported_keyswitches += 1;
        }

        for note in &track.notes {
            let on_q = note.start_q.max(0.0);
            let off_q = note.end_q.max(on_q + 0.02);
            let on_tick = (on_q * f64::from(EXPORT_TPQ)).round() as u64;
            let off_tick = ((off_q * f64::from(EXPORT_TPQ)).round() as u64).max(on_tick + 1);
            let key = note.midi_pitch.min(127);
            let vel = ((note.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            events.push((on_tick, 5, vec![0x90 | (ch & 0x0F), key, vel]));
            events.push((off_tick, 2, vec![0x80 | (ch & 0x0F), key, 0]));
            exported_notes += 1;
        }

        for hit in &track.hits {
            let on_q = hit.start_q.max(0.0);
            let on_tick = (on_q * f64::from(EXPORT_TPQ)).round() as u64;
            let off_tick = on_tick + (u64::from(EXPORT_TPQ) / 4).max(1);
            let key = studio_drum_key_to_gm_note(&hit.key);
            let vel = ((hit.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            let drum_ch = track.channel.unwrap_or(9).min(15);
            events.push((on_tick, 5, vec![0x90 | drum_ch, key, vel]));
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
        control_count: exported_controls,
        keyswitch_count: exported_keyswitches,
        interchange_losses: req.interchange_losses,
    })
}

pub fn encode_track_chunk(mut events: Vec<(u64, u8, Vec<u8>)>) -> Vec<u8> {
    // Sort by (tick, priority) so Note Off (2) fires before Note On (5) at same tick.
    events.sort_by_key(|(tick, prio, _)| (*tick, *prio));
    let mut body = Vec::new();
    let mut last_tick = 0u64;
    for (tick, _, bytes) in events {
        let delta = tick.saturating_sub(last_tick);
        write_vlq(&mut body, delta);
        body.extend_from_slice(&bytes);
        last_tick = tick;
    }
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let mut chunk = Vec::with_capacity(8 + body.len());
    chunk.extend_from_slice(b"MTrk");
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(&body);
    chunk
}

pub fn write_vlq(out: &mut Vec<u8>, mut value: u64) {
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

pub fn guess_gm_program_from_track_name(name: &str) -> u8 {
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
