//! Real-time MIDI keyboard input (`midir`) for live preview playing and
//! step-input note authoring in MaaC Studio.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::audio::PreviewHandle;

const MAX_QUEUED_MIDI_EVENTS: usize = 256;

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
    events: Arc<Mutex<VecDeque<MidiEvent>>>,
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
    /// Incoming notes trigger `audio`'s preview synth immediately on the MIDI thread
    /// for low-latency live play and are queued for UI / step-input handling.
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
                        match ev {
                            MidiEvent::NoteOn { midi, velocity, .. } => {
                                preview.midi_note_on(midi, velocity);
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
                            q.push_back(ev);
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

    pub fn drain_events(&self) -> Vec<MidiEvent> {
        let Ok(mut q) = self.events.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }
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
        // Note On with velocity 0 is MIDI Note Off.
        assert_eq!(
            parse_midi_message(&[0x92, 64, 0]),
            Some(MidiEvent::NoteOff {
                channel: 2,
                midi: 64,
            })
        );
        // Explicit Note Off.
        assert_eq!(
            parse_midi_message(&[0x85, 67, 64]),
            Some(MidiEvent::NoteOff {
                channel: 5,
                midi: 67,
            })
        );
        // CC 123 (All Notes Off) & CC 120 (All Sound Off).
        assert_eq!(
            parse_midi_message(&[0xB0, 123, 0]),
            Some(MidiEvent::AllNotesOff)
        );
        assert_eq!(
            parse_midi_message(&[0xB3, 120, 0]),
            Some(MidiEvent::AllNotesOff)
        );
        // Unrelated CC, SysEx, clock, and truncated messages return None cleanly.
        assert_eq!(parse_midi_message(&[0xB0, 1, 64]), None);
        assert_eq!(parse_midi_message(&[0xF8]), None);
        assert_eq!(parse_midi_message(&[0xF0, 0x7E, 0xF7]), None);
        assert_eq!(parse_midi_message(&[0x90, 60]), None);
        assert_eq!(parse_midi_message(&[]), None);
    }
}
