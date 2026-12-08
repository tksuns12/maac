//! Sample-accurate, zero-allocation host-beat MIDI Out scheduler.
//!
//! Reads an immutable pre-baked [`MidiTimeline`] (published by the background
//! coordinator whenever the `.maac` score or track routing changes) and emits
//! exact sample-offset `NoteOn` / `NoteOff` events into the DAW's MIDI output.

use std::sync::Arc;

use maac_workbench::score::CompiledScore;
use nih_plug::midi::NoteEvent;

use crate::state::PluginSessionState;

#[derive(Clone, Copy, Debug)]
pub struct ScheduledMidiNote {
    pub start_q: f64,
    pub end_q: f64,
    pub midi_note: u8,
    pub velocity: f32,
    pub channel: u8,
}

/// Immutable, pre-filtered, start-beat-sorted MIDI timeline handed to the audio thread.
#[derive(Clone, Debug, Default)]
pub struct MidiTimeline {
    pub generation: u64,
    pub score_end_q: f64,
    pub events: Vec<ScheduledMidiNote>,
}

impl MidiTimeline {
    pub fn build(score: &CompiledScore, session: &PluginSessionState, generation: u64) -> Self {
        let mut events = Vec::with_capacity(score.events.len());
        for ev in &score.events {
            let Some(tr) = score.tracks.get(ev.track_idx) else {
                continue;
            };
            if !session.is_track_audible(&tr.name) {
                continue;
            }
            let Some(channel) = session.channel_for_track(tr) else {
                continue;
            };
            let start_q = ev.start_q.max(0.0);
            let end_q = ev.end_q.max(start_q + 0.02);
            events.push(ScheduledMidiNote {
                start_q,
                end_q,
                midi_note: ev.midi_note.min(127),
                velocity: ev.velocity.clamp(0.01, 1.0),
                channel: channel.min(15),
            });
        }
        events.sort_by(|a, b| {
            a.start_q
                .total_cmp(&b.start_q)
                .then_with(|| a.channel.cmp(&b.channel))
                .then_with(|| a.midi_note.cmp(&b.midi_note))
        });
        Self {
            generation,
            score_end_q: score.score_end_q.max(0.0),
            events,
        }
    }
}

/// Audio-thread MIDI Out state machine. Performs zero heap allocations in `process_block`.
pub struct MidiOutScheduler {
    timeline: Option<Arc<MidiTimeline>>,
    active_mask: [u128; 16],
    active_end_q: [[f64; 128]; 16],
    was_playing: bool,
    last_end_beat: Option<f64>,
}

impl Default for MidiOutScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl MidiOutScheduler {
    pub fn new() -> Self {
        Self {
            timeline: None,
            active_mask: [0u128; 16],
            active_end_q: [[0.0; 128]; 16],
            was_playing: false,
            last_end_beat: None,
        }
    }

    /// Replace the active timeline on the audio thread. Any currently sounding
    /// notes are NOT dropped abruptly unless `flush` is requested; instead they
    /// retain their scheduled `active_end_q` so live A/B or AI reloads never
    /// produce stuck notes or choppy cutoffs.
    pub fn set_timeline(&mut self, timeline: Option<Arc<MidiTimeline>>) {
        self.timeline = timeline;
    }

    pub fn current_generation(&self) -> u64 {
        self.timeline.as_ref().map_or(0, |t| t.generation)
    }

    pub fn has_active_notes(&self) -> bool {
        self.active_mask.iter().any(|&m| m != 0)
    }

    /// Flush all currently sounding notes cleanly at sample offset `timing`.
    pub fn flush_all<F>(&mut self, timing: u32, mut emit: F)
    where
        F: FnMut(NoteEvent<()>),
    {
        for (ch, slot) in self.active_mask.iter_mut().enumerate() {
            let mut mask = *slot;
            while mask != 0 {
                let note = mask.trailing_zeros() as u8;
                mask &= !(1u128 << note);
                emit(NoteEvent::NoteOff {
                    timing,
                    voice_id: None,
                    channel: ch as u8,
                    note,
                    velocity: 0.0,
                });
            }
            *slot = 0;
        }
    }

    pub fn reset_transport(&mut self) {
        self.active_mask = [0u128; 16];
        self.was_playing = false;
        self.last_end_beat = None;
    }

    /// Emit all `NoteOn` and `NoteOff` events occurring in `[block_start_q, block_end_q)`.
    ///
    /// Strictly zero-allocation and O(log N + K) where K is the number of events
    /// firing inside the current audio block.
    pub fn process_block<F>(
        &mut self,
        playing: bool,
        block_start_q: f64,
        block_end_q: f64,
        num_samples: usize,
        mut emit: F,
    ) where
        F: FnMut(NoteEvent<()>),
    {
        if !playing || num_samples == 0 || !block_start_q.is_finite() || !block_end_q.is_finite() {
            if self.was_playing || self.has_active_notes() {
                self.flush_all(0, &mut emit);
            }
            self.was_playing = false;
            self.last_end_beat = None;
            return;
        }

        let beat_span = block_end_q - block_start_q;
        if beat_span <= 1e-12 {
            return;
        }

        // Detect seek or loop wrap (either backward jump or discontinuity > 0.05 beat).
        let jumped = match self.last_end_beat {
            Some(prev_end) => {
                block_start_q + 1e-6 < prev_end || (block_start_q - prev_end).abs() > 0.05
            }
            None => !self.was_playing,
        };
        if jumped && self.has_active_notes() {
            self.flush_all(0, &mut emit);
        }

        let max_sample = (num_samples - 1) as u32;
        let beat_to_timing = |q: f64| -> u32 {
            let frac = ((q - block_start_q) / beat_span).clamp(0.0, 1.0);
            ((frac * (num_samples as f64)).floor() as u32).min(max_sample)
        };

        // 1. Finish any currently sounding notes whose end falls before `block_end_q`.
        for ch in 0..16usize {
            let mut mask = self.active_mask[ch];
            while mask != 0 {
                let note = mask.trailing_zeros() as usize;
                mask &= !(1u128 << note);
                let end_q = self.active_end_q[ch][note];
                if end_q < block_end_q {
                    let timing = if end_q <= block_start_q {
                        0
                    } else {
                        beat_to_timing(end_q)
                    };
                    emit(NoteEvent::NoteOff {
                        timing,
                        voice_id: None,
                        channel: ch as u8,
                        note: note as u8,
                        velocity: 0.0,
                    });
                    self.active_mask[ch] &= !(1u128 << note);
                }
            }
        }

        // 2. Trigger notes whose `start_q` lies in `[block_start_q, block_end_q)`.
        // Use a tiny epsilon on the lower bound so beat 0.0 never drops due to float rounding.
        let lower_bound = (block_start_q - 1e-9).max(0.0);
        if let Some(tl) = &self.timeline {
            let idx = tl.events.partition_point(|e| e.start_q < lower_bound);
            for ev in &tl.events[idx..] {
                if ev.start_q >= block_end_q {
                    break;
                }
                // Avoid double-triggering an event right on the previous block's boundary.
                if let Some(prev_end) = self.last_end_beat {
                    if !jumped && ev.start_q < prev_end - 1e-9 {
                        continue;
                    }
                }
                let timing = beat_to_timing(ev.start_q);
                let ch = ev.channel as usize;
                let note = ev.midi_note as usize;
                let bit = 1u128 << note;

                // Retrigger cleanly if the same key is still active on this channel.
                if (self.active_mask[ch] & bit) != 0 {
                    emit(NoteEvent::NoteOff {
                        timing,
                        voice_id: None,
                        channel: ev.channel,
                        note: ev.midi_note,
                        velocity: 0.0,
                    });
                    self.active_mask[ch] &= !bit;
                }

                emit(NoteEvent::NoteOn {
                    timing,
                    voice_id: None,
                    channel: ev.channel,
                    note: ev.midi_note,
                    velocity: ev.velocity,
                });

                if ev.end_q < block_end_q {
                    let off_timing = beat_to_timing(ev.end_q).max(timing);
                    emit(NoteEvent::NoteOff {
                        timing: off_timing,
                        voice_id: None,
                        channel: ev.channel,
                        note: ev.midi_note,
                        velocity: 0.0,
                    });
                } else {
                    self.active_mask[ch] |= bit;
                    self.active_end_q[ch][note] = ev.end_q;
                }
            }
        }

        self.was_playing = true;
        self.last_end_beat = Some(block_end_q);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_timeline() -> Arc<MidiTimeline> {
        Arc::new(MidiTimeline {
            generation: 1,
            score_end_q: 4.0,
            events: vec![
                ScheduledMidiNote {
                    start_q: 0.0,
                    end_q: 1.0,
                    midi_note: 60,
                    velocity: 0.8,
                    channel: 0,
                },
                ScheduledMidiNote {
                    start_q: 0.5,
                    end_q: 0.75,
                    midi_note: 36,
                    velocity: 0.9,
                    channel: 9,
                },
                ScheduledMidiNote {
                    start_q: 1.0,
                    end_q: 2.0,
                    midi_note: 60,
                    velocity: 0.75,
                    channel: 0,
                },
            ],
        })
    }

    #[test]
    fn emits_exact_sample_offsets_and_flushes_on_loop_and_stop() {
        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(sample_timeline()));

        // At 120 BPM, 1 beat = 0.5s = 24000 samples @ 48 kHz.
        // Run blocks of 512 samples across 0.0 .. 1.25 beats.
        let sr = 48_000.0;
        let bpm = 120.0;
        let beats_per_sample = bpm / (60.0 * sr);
        let block = 512usize;

        let mut log: Vec<(u64, NoteEvent<()>)> = Vec::new();
        let mut sample_cursor = 0u64;
        for _ in 0..60 {
            let b0 = sample_cursor as f64 * beats_per_sample;
            let b1 = (sample_cursor + block as u64) as f64 * beats_per_sample;
            sched.process_block(true, b0, b1, block, |ev| {
                let abs_sample = sample_cursor + u64::from(ev.timing());
                log.push((abs_sample, ev));
            });
            sample_cursor += block as u64;
        }

        // Note 60 @ beat 0 -> sample 0
        assert!(log.iter().any(|(s, ev)| {
            *s == 0
                && matches!(
                    ev,
                    NoteEvent::NoteOn {
                        channel: 0,
                        note: 60,
                        ..
                    }
                )
        }));
        // Drum hit 36 @ beat 0.5 -> sample 12000 (±1)
        assert!(log.iter().any(|(s, ev)| {
            s.abs_diff(12_000) <= 1
                && matches!(
                    ev,
                    NoteEvent::NoteOn {
                        channel: 9,
                        note: 36,
                        ..
                    }
                )
        }));
        // Second Note 60 @ beat 1.0 -> sample 24000 (±1), and first Note 60 ended cleanly!
        let note60_ons = log
            .iter()
            .filter(|(_, ev)| {
                matches!(
                    ev,
                    NoteEvent::NoteOn {
                        channel: 0,
                        note: 60,
                        ..
                    }
                )
            })
            .count();
        let note60_offs = log
            .iter()
            .filter(|(_, ev)| {
                matches!(
                    ev,
                    NoteEvent::NoteOff {
                        channel: 0,
                        note: 60,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(note60_ons, 2);
        assert_eq!(note60_offs, 1);
        assert!(sched.has_active_notes());

        // Simulate loop jump back to beat 0 -> active Note 60 must flush cleanly!
        let mut loop_events = Vec::new();
        sched.process_block(true, 0.0, block as f64 * beats_per_sample, block, |ev| {
            loop_events.push(ev);
        });
        assert!(matches!(
            loop_events.first(),
            Some(NoteEvent::NoteOff {
                timing: 0,
                channel: 0,
                note: 60,
                ..
            })
        ));
        assert!(matches!(
            loop_events.get(1),
            Some(NoteEvent::NoteOn {
                timing: 0,
                channel: 0,
                note: 60,
                ..
            })
        ));

        // Simulate transport stop -> active Note 60 must flush and leave zero stuck notes!
        let mut stop_events = Vec::new();
        sched.process_block(false, 0.0, 0.0, block, |ev| stop_events.push(ev));
        assert_eq!(stop_events.len(), 1);
        assert!(matches!(
            stop_events[0],
            NoteEvent::NoteOff {
                channel: 0,
                note: 60,
                ..
            }
        ));
        assert!(!sched.has_active_notes());
    }
}
