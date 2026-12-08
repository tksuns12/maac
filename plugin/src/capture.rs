//! Zero-allocation live DAW MIDI input capture (`Capture MIDI -> melody`).
//!
//! The audio thread stamps incoming `NoteOn` / `NoteOff` events with exact host
//! quarter-note beat positions into a pre-allocated ring buffer using non-blocking
//! `try_lock`. The coordinator/GUI thread drains the ring, pairs NoteOn/NoteOff
//! into [`CapturedMidiNote`]s, and writes them into the `.maac` file via
//! Protocol-2 when capture stops.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use maac_workbench::score::CapturedMidiNote;

const CAPTURE_RING_CAP: usize = 2048;

#[derive(Clone, Copy, Debug)]
pub struct RawCapturedMidiEvent {
    pub beat_q: f64,
    pub note: u8,
    pub velocity: f32,
    pub is_note_on: bool,
}

struct RingState {
    buf: [RawCapturedMidiEvent; CAPTURE_RING_CAP],
    head: usize,
    tail: usize,
    len: usize,
}

impl RingState {
    fn new() -> Self {
        Self {
            buf: [RawCapturedMidiEvent {
                beat_q: 0.0,
                note: 0,
                velocity: 0.0,
                is_note_on: false,
            }; CAPTURE_RING_CAP],
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    fn push(&mut self, ev: RawCapturedMidiEvent) {
        if self.len == CAPTURE_RING_CAP {
            self.head = (self.head + 1) % CAPTURE_RING_CAP;
            self.len -= 1;
        }
        self.buf[self.tail] = ev;
        self.tail = (self.tail + 1) % CAPTURE_RING_CAP;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<RawCapturedMidiEvent> {
        if self.len == 0 {
            return None;
        }
        let ev = self.buf[self.head];
        self.head = (self.head + 1) % CAPTURE_RING_CAP;
        self.len -= 1;
        Some(ev)
    }

    fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.len = 0;
    }
}

/// Shared lock-free-friendly capture ring between audio thread and coordinator.
pub struct MidiCaptureBridge {
    armed: AtomicBool,
    captured_note_ons: AtomicUsize,
    ring: Mutex<RingState>,
}

impl Default for MidiCaptureBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl MidiCaptureBridge {
    pub fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            captured_note_ons: AtomicUsize::new(0),
            ring: Mutex::new(RingState::new()),
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    pub fn start(&self) {
        if let Ok(mut r) = self.ring.lock() {
            r.clear();
        }
        self.captured_note_ons.store(0, Ordering::Release);
        self.armed.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        self.armed.store(false, Ordering::Release);
    }

    pub fn live_note_on_count(&self) -> usize {
        self.captured_note_ons.load(Ordering::Relaxed)
    }

    /// Called from the audio thread (`process()`). Never allocates and never blocks.
    pub fn push_from_audio(&self, ev: RawCapturedMidiEvent) {
        if !self.armed.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut r) = self.ring.try_lock() {
            r.push(ev);
            if ev.is_note_on {
                self.captured_note_ons.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Drain all queued raw events into `out` from the coordinator/GUI thread.
    pub fn drain_into(&self, out: &mut Vec<RawCapturedMidiEvent>) {
        if let Ok(mut r) = self.ring.lock() {
            while let Some(ev) = r.pop() {
                out.push(ev);
            }
        }
    }
}

/// Pairs incoming raw `NoteOn`/`NoteOff` events into clean `CapturedMidiNote`s.
pub struct CaptureAssembler {
    /// Active held note per MIDI pitch `(start_q, velocity)`.
    held: [Option<(f64, f32)>; 128],
    completed: Vec<CapturedMidiNote>,
    last_beat_q: f64,
}

impl Default for CaptureAssembler {
    fn default() -> Self {
        Self {
            held: [None; 128],
            completed: Vec::new(),
            last_beat_q: 0.0,
        }
    }
}

impl CaptureAssembler {
    pub fn reset(&mut self) {
        self.held = [None; 128];
        self.completed.clear();
        self.last_beat_q = 0.0;
    }

    pub fn feed(&mut self, events: &[RawCapturedMidiEvent]) {
        for &ev in events {
            let pitch = usize::from(ev.note.min(127));
            let beat = ev.beat_q.max(0.0);
            if beat > self.last_beat_q {
                self.last_beat_q = beat;
            }
            if ev.is_note_on && ev.velocity > 0.0 {
                // Close any previously held note on the same pitch.
                if let Some((start_q, vel)) = self.held[pitch].take() {
                    let dur_q = (beat - start_q).max(0.125);
                    self.completed.push(CapturedMidiNote {
                        start_q,
                        dur_q,
                        midi: pitch as u8,
                        velocity: vel,
                    });
                }
                self.held[pitch] = Some((beat, ev.velocity.clamp(0.05, 1.0)));
            } else if let Some((start_q, vel)) = self.held[pitch].take() {
                let dur_q = (beat - start_q).max(0.125);
                self.completed.push(CapturedMidiNote {
                    start_q,
                    dur_q,
                    midi: pitch as u8,
                    velocity: vel,
                });
            }
        }
    }

    pub fn note_count(&self) -> usize {
        self.completed.len() + self.held.iter().filter(|h| h.is_some()).count()
    }

    /// Finish capture, closing any still-held notes at `last_beat + 0.5q`.
    pub fn finish(&mut self) -> Vec<CapturedMidiNote> {
        for (pitch, slot) in self.held.iter_mut().enumerate() {
            if let Some((start_q, vel)) = slot.take() {
                let end_q = self.last_beat_q.max(start_q + 0.5);
                self.completed.push(CapturedMidiNote {
                    start_q,
                    dur_q: (end_q - start_q).max(0.25),
                    midi: pitch as u8,
                    velocity: vel,
                });
            }
        }
        self.completed.sort_by(|a, b| {
            a.start_q
                .total_cmp(&b.start_q)
                .then_with(|| a.midi.cmp(&b.midi))
        });
        std::mem::take(&mut self.completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_notes_and_flushes_held_keys_cleanly() {
        let bridge = MidiCaptureBridge::new();
        bridge.start();
        bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 0.0,
            note: 60,
            velocity: 0.8,
            is_note_on: true,
        });
        bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 1.0,
            note: 60,
            velocity: 0.0,
            is_note_on: false,
        });
        bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 1.5,
            note: 64,
            velocity: 0.9,
            is_note_on: true,
        });
        bridge.stop();

        let mut raw = Vec::new();
        bridge.drain_into(&mut raw);
        let mut asm = CaptureAssembler::default();
        asm.feed(&raw);
        assert_eq!(asm.note_count(), 2);
        let notes = asm.finish();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].midi, 60);
        assert!((notes[0].dur_q - 1.0).abs() < 1e-6);
        assert_eq!(notes[1].midi, 64);
        assert!(notes[1].dur_q >= 0.25);
    }
}
