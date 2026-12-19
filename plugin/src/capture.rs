//! Zero-allocation live DAW MIDI input capture (`Capture MIDI -> melody`).
//!
//! The audio thread stamps incoming `NoteOn` / `NoteOff` events with exact host
//! quarter-note beat positions into a pre-allocated lock-free ring buffer.
//! The coordinator/GUI thread drains the ring concurrently without blocking or
//! contending with the audio thread, pairs NoteOn/NoteOff into
//! [`CapturedMidiNote`]s, and writes them into the `.maac` file via Protocol-2
//! when capture stops.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use maac_workbench::score::CapturedMidiNote;

use crate::audio_engine::BoundedQueue;

const CAPTURE_RING_CAP: usize = 4096;

#[derive(Clone, Copy, Debug)]
pub struct RawCapturedMidiEvent {
    pub beat_q: f64,
    pub note: u8,
    pub velocity: f32,
    pub is_note_on: bool,
}

/// Shared lock-free capture ring between audio thread and coordinator.
pub struct MidiCaptureBridge {
    armed: AtomicBool,
    captured_note_ons: AtomicUsize,
    dropped_events: AtomicUsize,
    ring: BoundedQueue<RawCapturedMidiEvent>,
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
            dropped_events: AtomicUsize::new(0),
            ring: BoundedQueue::new(CAPTURE_RING_CAP),
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    pub fn start(&self) {
        self.armed.store(false, Ordering::Release);
        while self.ring.pop().is_some() {}
        self.captured_note_ons.store(0, Ordering::Release);
        self.dropped_events.store(0, Ordering::Release);
        self.armed.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        self.armed.store(false, Ordering::Release);
    }

    pub fn live_note_on_count(&self) -> usize {
        self.captured_note_ons.load(Ordering::Relaxed)
    }

    pub fn dropped_event_count(&self) -> usize {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Called from the audio thread (`process()`). Lock-free, never allocates,
    /// and never drops events due to concurrent coordinator drains.
    pub fn push_from_audio(&self, ev: RawCapturedMidiEvent) {
        if !self.armed.load(Ordering::Acquire) {
            return;
        }
        if self.ring.push(ev).is_ok() {
            if ev.is_note_on {
                self.captured_note_ons.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Drain all queued raw events into `out` from the coordinator/GUI thread.
    pub fn drain_into(&self, out: &mut Vec<RawCapturedMidiEvent>) {
        while let Some(ev) = self.ring.pop() {
            out.push(ev);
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

    #[test]
    fn lock_free_capture_bridge_never_drops_under_concurrent_stress() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        const NOTE_PAIRS: usize = 10_000;
        const TOTAL_EVENTS: usize = NOTE_PAIRS * 2;

        let bridge = Arc::new(MidiCaptureBridge::new());
        bridge.start();

        let done = Arc::new(AtomicBool::new(false));
        let consumed = Arc::new(AtomicUsize::new(0));
        let consumer_bridge = Arc::clone(&bridge);
        let consumer_done = Arc::clone(&done);
        let consumer_count = Arc::clone(&consumed);
        let consumer = std::thread::spawn(move || {
            let mut received = Vec::with_capacity(TOTAL_EVENTS);
            loop {
                let prev = received.len();
                consumer_bridge.drain_into(&mut received);
                if received.len() != prev {
                    consumer_count.store(received.len(), Ordering::Release);
                }
                if consumer_done.load(Ordering::Acquire) {
                    consumer_bridge.drain_into(&mut received);
                    consumer_count.store(received.len(), Ordering::Release);
                    break;
                }
                std::thread::yield_now();
            }
            received
        });

        for i in 0..NOTE_PAIRS {
            let sent = i * 2;
            while sent.saturating_sub(consumed.load(Ordering::Acquire)) >= CAPTURE_RING_CAP / 2 {
                std::thread::yield_now();
            }
            let note = 48 + (i % 36) as u8;
            let start_q = i as f64 * 0.5;
            bridge.push_from_audio(RawCapturedMidiEvent {
                beat_q: start_q,
                note,
                velocity: 0.85,
                is_note_on: true,
            });
            bridge.push_from_audio(RawCapturedMidiEvent {
                beat_q: start_q + 0.25,
                note,
                velocity: 0.0,
                is_note_on: false,
            });
        }
        bridge.stop();
        done.store(true, Ordering::Release);

        let received = consumer.join().unwrap();
        assert_eq!(
            bridge.dropped_event_count(),
            0,
            "lock-free capture ring must not drop events under concurrent drain"
        );
        assert_eq!(bridge.live_note_on_count(), NOTE_PAIRS);
        assert_eq!(received.len(), TOTAL_EVENTS);

        for i in 0..NOTE_PAIRS {
            let on = received[i * 2];
            let off = received[i * 2 + 1];
            let expected_note = 48 + (i % 36) as u8;
            let expected_beat = i as f64 * 0.5;
            assert!(on.is_note_on);
            assert_eq!(on.note, expected_note);
            assert!((on.beat_q - expected_beat).abs() < 1e-9);
            assert!(!off.is_note_on);
            assert_eq!(off.note, expected_note);
            assert!((off.beat_q - (expected_beat + 0.25)).abs() < 1e-9);
        }

        let mut asm = CaptureAssembler::default();
        asm.feed(&received);
        let notes = asm.finish();
        assert_eq!(notes.len(), NOTE_PAIRS);
    }
}
