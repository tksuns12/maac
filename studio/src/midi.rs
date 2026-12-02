//! Real-time MIDI keyboard input (`midir`) for live preview playing,
//! step-input note authoring, and real-time overdub MIDI recording in MaaC Studio.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::audio::PreviewHandle;

const MAX_QUEUED_MIDI_EVENTS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MidiEvent {
    NoteOn {
        channel: u8,
        midi: u8,
        velocity: f32,
    },
    NoteOff {
        channel: u8,
        midi: u8,
    },
    AllNotesOff,
}

/// A MIDI event stamped with the audio callback's exact frame clock at arrival.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimedMidiEvent {
    pub event: MidiEvent,
    pub audio_frame: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MidiRecordMode {
    Off,
    Step,
    Live,
}

impl MidiRecordMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Step,
            Self::Step => Self::Live,
            Self::Live => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Rec",
            Self::Step => "Step ●",
            Self::Live => "Live ●",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantizeGrid {
    Sixteenth,
    Eighth,
    Quarter,
    Free,
}

impl QuantizeGrid {
    pub fn next(self) -> Self {
        match self {
            Self::Sixteenth => Self::Eighth,
            Self::Eighth => Self::Quarter,
            Self::Quarter => Self::Free,
            Self::Free => Self::Sixteenth,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sixteenth => "1/16",
            Self::Eighth => "1/8",
            Self::Quarter => "1/4",
            Self::Free => "Free",
        }
    }

    /// Quantize a score quarter-note offset to the active grid (`Free` snaps to 1/32q = 1/8 beat).
    pub fn snap_score_q(self, score_q: f64) -> f64 {
        let step = match self {
            Self::Sixteenth => 0.25,
            Self::Eighth => 0.5,
            Self::Quarter => 1.0,
            Self::Free => 0.125,
        };
        ((score_q / step).round() * step).max(0.0)
    }

    pub fn min_dur_q(self) -> f64 {
        match self {
            Self::Sixteenth => 0.25,
            Self::Eighth => 0.25,
            Self::Quarter => 0.5,
            Self::Free => 0.125,
        }
    }
}

/// One captured note from a real-time MIDI overdub pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordedNote {
    pub midi: u8,
    pub velocity: f32,
    pub start_frame: u64,
    pub end_frame: u64,
}

#[derive(Clone, Copy, Debug)]
struct ActiveHeldNote {
    midi: u8,
    velocity: f32,
    start_frame: u64,
}

/// Pure state machine capturing polyphonic NoteOn/NoteOff pairs during real-time playback.
#[derive(Default)]
pub struct LiveRecorder {
    active: Vec<ActiveHeldNote>,
    completed: Vec<RecordedNote>,
}

impl LiveRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_note_on(&mut self, midi: u8, velocity: f32, frame: u64) {
        // If same pitch was still held, close it cleanly before re-opening.
        self.on_note_off(midi, frame);
        self.active.push(ActiveHeldNote {
            midi,
            velocity: velocity.clamp(0.05, 1.0),
            start_frame: frame,
        });
    }

    pub fn on_note_off(&mut self, midi: u8, frame: u64) {
        if let Some(pos) = self.active.iter().position(|n| n.midi == midi) {
            let held = self.active.remove(pos);
            // If playback wrapped around a loop before NoteOff arrived, give a short clean note.
            let end_frame = if frame > held.start_frame {
                frame
            } else {
                held.start_frame.saturating_add(12_000)
            };
            self.completed.push(RecordedNote {
                midi: held.midi,
                velocity: held.velocity,
                start_frame: held.start_frame,
                end_frame,
            });
        }
    }

    pub fn on_all_notes_off(&mut self, frame: u64) {
        let held = std::mem::take(&mut self.active);
        for n in held {
            let end_frame = if frame > n.start_frame {
                frame
            } else {
                n.start_frame.saturating_add(12_000)
            };
            self.completed.push(RecordedNote {
                midi: n.midi,
                velocity: n.velocity,
                start_frame: n.start_frame,
                end_frame,
            });
        }
    }

    /// Close all still-held notes at `end_frame` and take all captured notes sorted by onset.
    pub fn flush(&mut self, end_frame: u64) -> Vec<RecordedNote> {
        self.on_all_notes_off(end_frame);
        let mut notes = std::mem::take(&mut self.completed);
        notes.sort_by_key(|n| (n.start_frame, n.midi));
        notes
    }

    /// Snapshot of all notes captured so far (including currently held keys) for live canvas overlay.
    pub fn preview_notes(&self, playhead_frame: u64) -> Vec<RecordedNote> {
        let mut out = self.completed.clone();
        for n in &self.active {
            let end = playhead_frame.max(n.start_frame.saturating_add(4_000));
            out.push(RecordedNote {
                midi: n.midi,
                velocity: n.velocity,
                start_frame: n.start_frame,
                end_frame: end,
            });
        }
        out
    }

    pub fn has_notes(&self) -> bool {
        !self.active.is_empty() || !self.completed.is_empty()
    }

    pub fn clear(&mut self) {
        self.active.clear();
        self.completed.clear();
    }
}

/// Parse a raw MIDI 1.0 channel message into a `MidiEvent`.
pub fn parse_midi_message(bytes: &[u8]) -> Option<MidiEvent> {
    let status = *bytes.first()?;
    // Ignore system realtime / SysEx messages.
    if status >= 0xF0 {
        return None;
    }
    let kind = status & 0xF0;
    let channel = status & 0x0F;
    match kind {
        0x90 => {
            let midi = (*bytes.get(1)?) & 0x7F;
            let vel_raw = (*bytes.get(2)?) & 0x7F;
            if vel_raw == 0 {
                Some(MidiEvent::NoteOff { channel, midi })
            } else {
                Some(MidiEvent::NoteOn {
                    channel,
                    midi,
                    velocity: (vel_raw as f32 / 127.0).clamp(0.05, 1.0),
                })
            }
        }
        0x80 => {
            let midi = (*bytes.get(1)?) & 0x7F;
            let _vel = *bytes.get(2)?;
            Some(MidiEvent::NoteOff { channel, midi })
        }
        0xB0 => {
            let cc = (*bytes.get(1)?) & 0x7F;
            let _val = *bytes.get(2)?;
            // CC 120 = All Sound Off, CC 123 = All Notes Off.
            if cc == 120 || cc == 123 {
                Some(MidiEvent::AllNotesOff)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub struct MidiInputManager {
    connection: Option<MidiInputConnection<()>>,
    connected_port: Option<String>,
    events: Arc<Mutex<VecDeque<TimedMidiEvent>>>,
}

impl MidiInputManager {
    pub fn new() -> Self {
        Self {
            connection: None,
            connected_port: None,
            events: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
        }
    }

    pub fn list_ports() -> Result<Vec<String>, String> {
        let mut midi_in =
            MidiInput::new("MaaC Studio Scan").map_err(|e| format!("MIDI init failed: {e}"))?;
        midi_in.ignore(Ignore::SysexAndTime);
        let ports = midi_in.ports();
        let mut names = Vec::with_capacity(ports.len());
        for (idx, p) in ports.iter().enumerate() {
            let name = midi_in
                .port_name(p)
                .unwrap_or_else(|_| format!("MIDI Port {}", idx + 1));
            names.push(name);
        }
        Ok(names)
    }

    pub fn connected_port_name(&self) -> Option<&str> {
        self.connected_port.as_deref()
    }

    pub fn disconnect(&mut self) {
        self.connection = None;
        self.connected_port = None;
    }

    /// Connect to a MIDI input port by index (or the first available port if `None`).
    /// Incoming notes fire the zero-latency preview synth immediately when
    /// `midi_direct_synth` is enabled, release voices on NoteOff, and queue
    /// audio-clock-stamped events for track-timbre preview, step input, and
    /// real-time MIDI overdub recording.
    pub fn connect(
        &mut self,
        port_index: Option<usize>,
        preview: PreviewHandle,
    ) -> Result<String, String> {
        self.disconnect();
        let mut midi_in =
            MidiInput::new("MaaC Studio").map_err(|e| format!("MIDI init failed: {e}"))?;
        midi_in.ignore(Ignore::SysexAndTime);
        let ports = midi_in.ports();
        if ports.is_empty() {
            return Err("No MIDI input devices found".into());
        }
        let idx = port_index.unwrap_or(0);
        let port = ports
            .get(idx)
            .ok_or_else(|| format!("MIDI port index {idx} out of range"))?;
        let name = midi_in
            .port_name(port)
            .unwrap_or_else(|_| format!("MIDI Port {}", idx + 1));

        let queue = Arc::clone(&self.events);
        let conn = midi_in
            .connect(
                port,
                "maac-studio-in",
                move |_stamp, msg, _| {
                    if let Some(ev) = parse_midi_message(msg) {
                        let audio_frame = preview.audio_frame();
                        match ev {
                            MidiEvent::NoteOn { midi, velocity, .. } => {
                                if preview.midi_direct_synth() {
                                    preview.midi_note_on(midi, velocity);
                                }
                            }
                            MidiEvent::NoteOff { midi, .. } => {
                                preview.midi_note_off(midi);
                            }
                            MidiEvent::AllNotesOff => {
                                preview.midi_all_notes_off();
                            }
                        }
                        if let Ok(mut q) = queue.lock() {
                            if q.len() >= MAX_QUEUED_MIDI_EVENTS {
                                q.pop_front();
                            }
                            q.push_back(TimedMidiEvent {
                                event: ev,
                                audio_frame,
                            });
                        }
                    }
                },
                (),
            )
            .map_err(|e| format!("Failed to open MIDI port '{name}': {e}"))?;

        self.connection = Some(conn);
        self.connected_port = Some(name.clone());
        Ok(name)
    }

    pub fn drain_events(&self) -> Vec<TimedMidiEvent> {
        let Ok(mut q) = self.events.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }
}

/// Standard DAW QWERTY-to-MIDI musical typing layout (1.5 octaves):
/// - White keys: `A`(C), `S`(D), `D`(E), `F`(F), `G`(G), `H`(A), `J`(B), `K`(C+1), `L`(D+1), `;`(E+1)
/// - Black keys: `W`(C#), `E`(D#), `T`(F#), `Y`(G#), `U`(A#), `O`(C#+1), `P`(D#+1)
pub fn musical_typing_key_to_midi(key: char, base_octave: i32) -> Option<u8> {
    let offset: i32 = match key.to_ascii_lowercase() {
        'a' => 0,
        'w' => 1,
        's' => 2,
        'e' => 3,
        'd' => 4,
        'f' => 5,
        't' => 6,
        'g' => 7,
        'y' => 8,
        'h' => 9,
        'u' => 10,
        'j' => 11,
        'k' => 12,
        'o' => 13,
        'l' => 14,
        'p' => 15,
        ';' => 16,
        _ => return None,
    };
    let base_c = (base_octave.clamp(1, 6) + 1) * 12; // octave 4 => C4 = 60
    let midi = base_c + offset;
    (12..=119).contains(&midi).then_some(midi as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_note_on_note_off_and_all_notes_off() {
        assert_eq!(
            parse_midi_message(&[0x90, 60, 127]),
            Some(MidiEvent::NoteOn {
                channel: 0,
                midi: 60,
                velocity: 1.0,
            })
        );
        assert_eq!(
            parse_midi_message(&[0x92, 64, 0]),
            Some(MidiEvent::NoteOff {
                channel: 2,
                midi: 64,
            })
        );
        assert_eq!(
            parse_midi_message(&[0x85, 67, 64]),
            Some(MidiEvent::NoteOff {
                channel: 5,
                midi: 67,
            })
        );
        assert_eq!(
            parse_midi_message(&[0xB0, 123, 0]),
            Some(MidiEvent::AllNotesOff)
        );
        assert_eq!(
            parse_midi_message(&[0xB3, 120, 0]),
            Some(MidiEvent::AllNotesOff)
        );
        assert_eq!(parse_midi_message(&[0xB0, 1, 64]), None);
        assert_eq!(parse_midi_message(&[0xF8]), None);
        assert_eq!(parse_midi_message(&[0xF0, 0x7E, 0xF7]), None);
        assert_eq!(parse_midi_message(&[0x90, 60]), None);
        assert_eq!(parse_midi_message(&[]), None);
    }

    #[test]
    fn live_recorder_captures_polyphonic_chords_wraps_and_flushes() {
        let mut rec = LiveRecorder::new();
        rec.on_note_on(60, 0.8, 10_000);
        rec.on_note_on(64, 0.7, 10_500);
        rec.on_note_off(60, 22_000);
        // Simulate a loop wrap where NoteOff arrives at an earlier frame than NoteOn.
        rec.on_note_off(64, 2_000);
        // Leave one note held until flush.
        rec.on_note_on(67, 0.9, 30_000);

        let preview = rec.preview_notes(36_000);
        assert_eq!(preview.len(), 3);

        let notes = rec.flush(40_000);
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0].midi, 60);
        assert_eq!(notes[0].start_frame, 10_000);
        assert_eq!(notes[0].end_frame, 22_000);
        assert_eq!(notes[1].midi, 64);
        assert!(notes[1].end_frame > notes[1].start_frame);
        assert_eq!(notes[2].midi, 67);
        assert_eq!(notes[2].end_frame, 40_000);
        assert!(!rec.has_notes());
    }

    #[test]
    fn quantize_grid_snaps_score_quarters_cleanly() {
        assert!((QuantizeGrid::Sixteenth.snap_score_q(0.24) - 0.25).abs() < 1e-6);
        assert!((QuantizeGrid::Eighth.snap_score_q(0.62) - 0.5).abs() < 1e-6);
        assert!((QuantizeGrid::Quarter.snap_score_q(1.7) - 2.0).abs() < 1e-6);
        assert!((QuantizeGrid::Free.snap_score_q(0.36) - 0.375).abs() < 1e-6);
    }

    #[test]
    fn musical_typing_maps_qwerty_keys_and_octaves() {
        assert_eq!(musical_typing_key_to_midi('a', 4), Some(60)); // C4
        assert_eq!(musical_typing_key_to_midi('w', 4), Some(61)); // C#4
        assert_eq!(musical_typing_key_to_midi('k', 4), Some(72)); // C5
        assert_eq!(musical_typing_key_to_midi(';', 4), Some(76)); // E5
        assert_eq!(musical_typing_key_to_midi('A', 3), Some(48)); // C3
        assert_eq!(musical_typing_key_to_midi('z', 4), None);
    }
}
