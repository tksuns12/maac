//! Sample-accurate, zero-allocation host-beat MIDI Out scheduler.
//!
//! Reads an immutable pre-baked [`MidiTimeline`] (published by the background
//! coordinator whenever the `.maac` score or track routing changes) and emits
//! exact sample-offset `NoteOn` / `NoteOff`, MIDI CC (`CC1` Dynamics, `CC11`
//! Expression, `CC74` Timbre), and 14-bit `PitchBend` events into the DAW's
//! MIDI output in strictly non-decreasing sample-offset order.

use std::sync::Arc;

use maac::articulation::{
    resolve_articulation_switches, ArticulationNoteInput, ArticulationTrigger,
};
use maac_workbench::midi::MidiExportControlKind;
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

#[derive(Clone, Copy, Debug)]
pub struct ScheduledMidiKeyswitch {
    pub at_q: f64,
    pub end_q: f64,
    pub midi_note: u8,
    pub velocity: f32,
    pub channel: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct ScheduledMidiControl {
    pub at_q: f64,
    pub channel: u8,
    pub kind: MidiExportControlKind,
}

/// Immutable, pre-filtered, start-beat-sorted MIDI timeline handed to the audio thread.
#[derive(Clone, Debug, Default)]
pub struct MidiTimeline {
    pub generation: u64,
    pub score_end_q: f64,
    pub events: Vec<ScheduledMidiNote>,
    pub keyswitches: Vec<ScheduledMidiKeyswitch>,
    pub controls: Vec<ScheduledMidiControl>,
}

impl MidiTimeline {
    pub fn build(score: &CompiledScore, session: &PluginSessionState, generation: u64) -> Self {
        let mut events = Vec::with_capacity(score.events.len());
        let mut artic_inputs: Vec<ArticulationNoteInput<'_>> = Vec::new();
        let has_artic = !session.track_articulations.is_empty();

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
            let ch = channel.min(15);
            events.push(ScheduledMidiNote {
                start_q,
                end_q,
                midi_note: ev.midi_note.min(127),
                velocity: ev.velocity.clamp(0.01, 1.0),
                channel: ch,
            });
            if has_artic && !ev.is_hit && session.track_articulations.contains_key(&tr.name) {
                artic_inputs.push(ArticulationNoteInput {
                    track_idx: ev.track_idx,
                    track_name: tr.name.as_str(),
                    channel: ch,
                    start_q,
                    end_q,
                    address: ev.address.as_str(),
                    source_object: ev.source_object.as_str(),
                    source_path: &ev.source_path,
                    is_slurred: ev.is_slurred,
                });
            }
        }
        events.sort_by(|a, b| {
            a.start_q
                .total_cmp(&b.start_q)
                .then_with(|| a.channel.cmp(&b.channel))
                .then_with(|| a.midi_note.cmp(&b.midi_note))
        });

        let mut controls = if session.emit_midi_expression {
            let mut out = Vec::with_capacity(score.controls.len());
            for ctrl in &score.controls {
                let Some(tr) = score.tracks.get(ctrl.track_idx) else {
                    continue;
                };
                if !session.is_track_audible(&tr.name) {
                    continue;
                }
                let Some(channel) = session.channel_for_track(tr) else {
                    continue;
                };
                out.push(ScheduledMidiControl {
                    at_q: ctrl.at_q.max(0.0),
                    channel: channel.min(15),
                    kind: ctrl.kind,
                });
            }
            out
        } else {
            Vec::new()
        };

        let mut keyswitches = Vec::new();
        if !artic_inputs.is_empty() {
            let switches = resolve_articulation_switches(
                &artic_inputs,
                &session.track_articulations,
                &session.custom_articulation_maps,
                &score.source_labels,
            );
            for sw in switches {
                match sw.trigger {
                    ArticulationTrigger::Keyswitch { note, velocity } => {
                        keyswitches.push(ScheduledMidiKeyswitch {
                            at_q: sw.at_q.max(0.0),
                            end_q: sw.end_q.max(sw.at_q + 0.02),
                            midi_note: note.min(127),
                            velocity: (f32::from(velocity) / 127.0).clamp(0.01, 1.0),
                            channel: sw.channel.min(15),
                        });
                    }
                    ArticulationTrigger::Cc { cc, value } => {
                        controls.push(ScheduledMidiControl {
                            at_q: sw.at_q.max(0.0),
                            channel: sw.channel.min(15),
                            kind: MidiExportControlKind::Cc {
                                cc: cc.min(127),
                                value: (f32::from(value) / 127.0).clamp(0.0, 1.0),
                            },
                        });
                    }
                }
            }
        }

        keyswitches.sort_by(|a, b| {
            a.at_q
                .total_cmp(&b.at_q)
                .then_with(|| a.channel.cmp(&b.channel))
                .then_with(|| a.midi_note.cmp(&b.midi_note))
        });
        keyswitches.shrink_to_fit();

        controls.sort_by(|a, b| {
            a.at_q
                .total_cmp(&b.at_q)
                .then_with(|| a.channel.cmp(&b.channel))
                .then_with(|| control_kind_order(a.kind).cmp(&control_kind_order(b.kind)))
        });
        controls.shrink_to_fit();

        Self {
            generation,
            score_end_q: score.score_end_q.max(0.0),
            events,
            keyswitches,
            controls,
        }
    }
}

fn control_kind_order(kind: MidiExportControlKind) -> (u8, u8) {
    match kind {
        MidiExportControlKind::Cc { cc, .. } => (0, cc),
        MidiExportControlKind::PitchBend { .. } => (1, 0),
    }
}

fn chase_cc_slot(cc: u8) -> Option<usize> {
    match cc {
        1 => Some(0),  // Dynamics / Modulation
        11 => Some(1), // Expression
        32 => Some(2), // UACC Articulation Switch
        74 => Some(3), // Brightness / Timbre
        _ => None,
    }
}

const CHASE_CCS: [u8; 4] = [1, 11, 32, 74];

/// Audio-thread MIDI Out state machine. Performs zero heap allocations in `process_block`.
pub struct MidiOutScheduler {
    timeline: Option<Arc<MidiTimeline>>,
    active_mask: [u128; 16],
    active_end_q: [[f64; 128]; 16],
    /// Bitmask of channels (`0..16`) whose pitch bend was moved off center (`0.5`).
    bent_channels: u16,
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
            bent_channels: 0,
            was_playing: false,
            last_end_beat: None,
        }
    }

    /// Replace the active timeline on the audio thread, returning the previous
    /// timeline so the caller can retire it off the audio thread instead of
    /// freeing its `Vec` allocations inside `process()`. Any currently sounding
    /// notes are NOT dropped abruptly unless `flush` is requested; instead they
    /// retain their scheduled `active_end_q` so live A/B or AI reloads never
    /// produce stuck notes or choppy cutoffs.
    pub fn set_timeline(
        &mut self,
        timeline: Option<Arc<MidiTimeline>>,
    ) -> Option<Arc<MidiTimeline>> {
        std::mem::replace(&mut self.timeline, timeline)
    }

    pub fn current_generation(&self) -> u64 {
        self.timeline.as_ref().map_or(0, |t| t.generation)
    }

    pub fn has_active_notes(&self) -> bool {
        self.active_mask.iter().any(|&m| m != 0)
    }

    pub fn has_bent_channels(&self) -> bool {
        self.bent_channels != 0
    }

    /// Flush all currently sounding notes and recenter any bent pitch wheels at `timing`.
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
        let mut bent = self.bent_channels;
        while bent != 0 {
            let ch = bent.trailing_zeros() as u8;
            bent &= !(1u16 << ch);
            emit(NoteEvent::MidiPitchBend {
                timing,
                channel: ch,
                value: 0.5,
            });
        }
        self.bent_channels = 0;
    }

    pub fn reset_transport(&mut self) {
        self.active_mask = [0u128; 16];
        self.bent_channels = 0;
        self.was_playing = false;
        self.last_end_beat = None;
    }

    /// Emit all `NoteOff`, `MidiCC` / `MidiPitchBend`, and `NoteOn` events
    /// occurring in `[block_start_q, block_end_q)` in strictly non-decreasing
    /// sample-offset order (`NoteOff < Control < NoteOn` on ties).
    ///
    /// Strictly zero-allocation and O(log N + K) during steady playback.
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
            if self.was_playing || self.has_active_notes() || self.has_bent_channels() {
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
        if jumped && (self.has_active_notes() || self.has_bent_channels()) {
            self.flush_all(0, &mut emit);
        }

        let max_sample = (num_samples - 1) as u32;
        let beat_to_timing = |q: f64| -> u32 {
            let frac = ((q - block_start_q) / beat_span).clamp(0.0, 1.0);
            ((frac * (num_samples as f64)).floor() as u32).min(max_sample)
        };

        // 1. Collect any currently sounding notes finishing before `block_end_q` into a
        // fixed stack buffer so we can merge them in strict timing order without allocating.
        let mut pending_offs = [(0u32, 0u8, 0u8); 128];
        let mut off_len = 0usize;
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
                    if off_len < pending_offs.len() {
                        pending_offs[off_len] = (timing, ch as u8, note as u8);
                        off_len += 1;
                    } else {
                        // Overflow guard (only possible if >128 notes end in one 10ms block).
                        emit(NoteEvent::NoteOff {
                            timing,
                            voice_id: None,
                            channel: ch as u8,
                            note: note as u8,
                            velocity: 0.0,
                        });
                    }
                    self.active_mask[ch] &= !(1u128 << note);
                }
            }
        }
        // Sort stack-allocated finishing NoteOffs by (timing, ch, note).
        pending_offs[..off_len].sort_unstable();

        // 2. Locate control and note slices falling in `[block_start_q, block_end_q)`.
        let lower_bound = (block_start_q - 1e-9).max(0.0);
        let prev_end_opt = if jumped { None } else { self.last_end_beat };

        // Clone only the `Arc` pointer (no heap allocation, just atomic refcount bump) so
        // we can mutate `self.active_mask` / `self.bent_channels` freely during merge.
        let Some(tl) = self.timeline.clone() else {
            for &(timing, ch, note) in &pending_offs[..off_len] {
                emit(NoteEvent::NoteOff {
                    timing,
                    voice_id: None,
                    channel: ch,
                    note,
                    velocity: 0.0,
                });
            }
            self.was_playing = true;
            self.last_end_beat = Some(block_end_q);
            return;
        };

        let mut ctrl_i = tl.controls.partition_point(|c| c.at_q < lower_bound);
        let mut ks_i = tl.keyswitches.partition_point(|k| k.at_q < lower_bound);

        // Track ultra-short notes (and chased keyswitches) that both start AND end inside
        // this single block without allocating, so their NoteOffs stay strictly monotonic.
        let mut inline_offs = [(0u32, 0u8, 0u8); 48];
        let mut inline_off_len = 0usize;

        // Zero-allocation CC + Keyswitch chase on seek / transport start:
        // Look backward from `ctrl_i` / `ks_i` for the most recent CC1 / CC11 / CC32 / CC74
        // and keyswitch per channel so jumping directly to Bar 25 immediately restores both
        // dynamics AND the active orchestral articulation before the first note plays.
        if jumped && ctrl_i > 0 {
            let mut chased: [[Option<f32>; 4]; 16] = [[None; 4]; 16];
            let mut skip_chase: [[bool; 4]; 16] = [[false; 4]; 16];
            // If an event right at `block_start_q` already sets (ch, cc), don't emit a stale chase.
            for c in &tl.controls[ctrl_i..] {
                if c.at_q > block_start_q + 1e-6 {
                    break;
                }
                if let MidiExportControlKind::Cc { cc, .. } = c.kind {
                    if let Some(slot) = chase_cc_slot(cc) {
                        skip_chase[c.channel as usize][slot] = true;
                    }
                }
            }
            for c in tl.controls[..ctrl_i].iter().rev() {
                if let MidiExportControlKind::Cc { cc, value } = c.kind {
                    if let Some(slot) = chase_cc_slot(cc) {
                        let ch = c.channel as usize;
                        if !skip_chase[ch][slot] && chased[ch][slot].is_none() {
                            chased[ch][slot] = Some(value);
                        }
                    }
                }
            }
            for (ch, slots) in chased.iter().enumerate() {
                for (slot_idx, val_opt) in slots.iter().enumerate() {
                    if let Some(value) = *val_opt {
                        emit(NoteEvent::MidiCC {
                            timing: 0,
                            channel: ch as u8,
                            cc: CHASE_CCS[slot_idx],
                            value,
                        });
                    }
                }
            }
        }

        if jumped && ks_i > 0 {
            let mut chased_ks: [Option<(u8, f32)>; 16] = [None; 16];
            let mut skip_ks_chase = [false; 16];
            for k in &tl.keyswitches[ks_i..] {
                if k.at_q > block_start_q + 1e-6 {
                    break;
                }
                skip_ks_chase[k.channel as usize] = true;
            }
            for k in tl.keyswitches[..ks_i].iter().rev() {
                let ch = k.channel as usize;
                if !skip_ks_chase[ch] && chased_ks[ch].is_none() {
                    chased_ks[ch] = Some((k.midi_note, k.velocity));
                }
            }
            for (ch, ks_opt) in chased_ks.iter().enumerate() {
                if let Some((note, velocity)) = *ks_opt {
                    emit(NoteEvent::NoteOn {
                        timing: 0,
                        voice_id: None,
                        channel: ch as u8,
                        note,
                        velocity,
                    });
                    if max_sample >= 1 && inline_off_len < inline_offs.len() {
                        inline_offs[inline_off_len] = (max_sample.min(16), ch as u8, note);
                        inline_off_len += 1;
                    } else {
                        self.active_mask[ch] |= 1u128 << usize::from(note);
                        self.active_end_q[ch][usize::from(note)] = block_end_q;
                    }
                }
            }
        }

        let mut note_i = tl.events.partition_point(|e| e.start_q < lower_bound);
        let mut off_i = 0usize;

        // Advance `ctrl_i` / `ks_i` / `note_i` past any boundary-dedup events from previous block.
        let skip_prev_ctrl = |idx: &mut usize| {
            while *idx < tl.controls.len() {
                let c = &tl.controls[*idx];
                if c.at_q >= block_end_q {
                    break;
                }
                if let Some(prev_end) = prev_end_opt {
                    if c.at_q < prev_end - 1e-9 {
                        *idx += 1;
                        continue;
                    }
                }
                break;
            }
        };
        let skip_prev_ks = |idx: &mut usize| {
            while *idx < tl.keyswitches.len() {
                let k = &tl.keyswitches[*idx];
                if k.at_q >= block_end_q {
                    break;
                }
                if let Some(prev_end) = prev_end_opt {
                    if k.at_q < prev_end - 1e-9 {
                        *idx += 1;
                        continue;
                    }
                }
                break;
            }
        };
        let skip_prev_note = |idx: &mut usize| {
            while *idx < tl.events.len() {
                let e = &tl.events[*idx];
                if e.start_q >= block_end_q {
                    break;
                }
                if let Some(prev_end) = prev_end_opt {
                    if e.start_q < prev_end - 1e-9 {
                        *idx += 1;
                        continue;
                    }
                }
                break;
            }
        };

        // 3. Strictly sample-ordered merge:
        //    priority at equal sample timing:
        //      NoteOff (0) < Control/PitchBend/CC32 (1) < Keyswitch NoteOn (2) < Musical NoteOn (3).
        loop {
            skip_prev_ctrl(&mut ctrl_i);
            skip_prev_ks(&mut ks_i);
            skip_prev_note(&mut note_i);

            let next_off_t = if off_i < off_len {
                Some(pending_offs[off_i].0)
            } else {
                None
            };
            let next_inline_off_idx = if inline_off_len > 0 {
                let mut best_i = 0usize;
                for k in 1..inline_off_len {
                    if inline_offs[k].0 < inline_offs[best_i].0 {
                        best_i = k;
                    }
                }
                Some(best_i)
            } else {
                None
            };
            let next_inline_off_t = next_inline_off_idx.map(|i| inline_offs[i].0);

            let next_ctrl_t =
                if ctrl_i < tl.controls.len() && tl.controls[ctrl_i].at_q < block_end_q {
                    Some(beat_to_timing(tl.controls[ctrl_i].at_q))
                } else {
                    None
                };
            let next_ks_t =
                if ks_i < tl.keyswitches.len() && tl.keyswitches[ks_i].at_q < block_end_q {
                    Some(beat_to_timing(tl.keyswitches[ks_i].at_q))
                } else {
                    None
                };
            let next_note_t = if note_i < tl.events.len() && tl.events[note_i].start_q < block_end_q
            {
                Some(beat_to_timing(tl.events[note_i].start_q))
            } else {
                None
            };

            // Pick earliest (timing, priority).
            let mut best_key: Option<(u32, u8)> = None;
            let mut choice = 0u8; // 1=pending_off, 2=inline_off, 3=ctrl, 4=keyswitch, 5=note
            if let Some(t) = next_off_t {
                best_key = Some((t, 0));
                choice = 1;
            }
            if let Some(t) = next_inline_off_t {
                let key = (t, 0);
                if best_key.is_none_or(|b| key < b) {
                    best_key = Some(key);
                    choice = 2;
                }
            }
            if let Some(t) = next_ctrl_t {
                let key = (t, 1);
                if best_key.is_none_or(|b| key < b) {
                    best_key = Some(key);
                    choice = 3;
                }
            }
            if let Some(t) = next_ks_t {
                let key = (t, 2);
                if best_key.is_none_or(|b| key < b) {
                    best_key = Some(key);
                    choice = 4;
                }
            }
            if let Some(t) = next_note_t {
                let key = (t, 3);
                if best_key.is_none_or(|b| key < b) {
                    choice = 5;
                }
            }

            match choice {
                1 => {
                    let (timing, ch, note) = pending_offs[off_i];
                    off_i += 1;
                    emit(NoteEvent::NoteOff {
                        timing,
                        voice_id: None,
                        channel: ch,
                        note,
                        velocity: 0.0,
                    });
                }
                2 => {
                    let idx = next_inline_off_idx.unwrap();
                    let (timing, ch, note) = inline_offs[idx];
                    inline_off_len -= 1;
                    inline_offs[idx] = inline_offs[inline_off_len];
                    emit(NoteEvent::NoteOff {
                        timing,
                        voice_id: None,
                        channel: ch,
                        note,
                        velocity: 0.0,
                    });
                }
                3 => {
                    let c = tl.controls[ctrl_i];
                    ctrl_i += 1;
                    let timing = beat_to_timing(c.at_q);
                    match c.kind {
                        MidiExportControlKind::Cc { cc, value } => {
                            emit(NoteEvent::MidiCC {
                                timing,
                                channel: c.channel,
                                cc,
                                value: value.clamp(0.0, 1.0),
                            });
                        }
                        MidiExportControlKind::PitchBend { value } => {
                            let clamped = value.clamp(0.0, 1.0);
                            if (clamped - 0.5).abs() > 1e-4 {
                                self.bent_channels |= 1u16 << c.channel;
                            } else {
                                self.bent_channels &= !(1u16 << c.channel);
                            }
                            emit(NoteEvent::MidiPitchBend {
                                timing,
                                channel: c.channel,
                                value: clamped,
                            });
                        }
                    }
                }
                4 => {
                    let ks = tl.keyswitches[ks_i];
                    ks_i += 1;
                    let timing = beat_to_timing(ks.at_q);
                    let ch = ks.channel as usize;
                    let note = ks.midi_note as usize;
                    let bit = 1u128 << note;

                    if (self.active_mask[ch] & bit) != 0 {
                        emit(NoteEvent::NoteOff {
                            timing,
                            voice_id: None,
                            channel: ks.channel,
                            note: ks.midi_note,
                            velocity: 0.0,
                        });
                        self.active_mask[ch] &= !bit;
                    }

                    emit(NoteEvent::NoteOn {
                        timing,
                        voice_id: None,
                        channel: ks.channel,
                        note: ks.midi_note,
                        velocity: ks.velocity,
                    });

                    if ks.end_q < block_end_q && max_sample > timing {
                        let off_timing = beat_to_timing(ks.end_q).max(timing + 1).min(max_sample);
                        if inline_off_len < inline_offs.len() {
                            inline_offs[inline_off_len] = (off_timing, ks.channel, ks.midi_note);
                            inline_off_len += 1;
                        } else {
                            self.active_mask[ch] |= bit;
                            self.active_end_q[ch][note] = ks.end_q;
                        }
                    } else {
                        self.active_mask[ch] |= bit;
                        self.active_end_q[ch][note] = ks.end_q;
                    }
                }
                5 => {
                    let ev = tl.events[note_i];
                    note_i += 1;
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
                        if inline_off_len < inline_offs.len() {
                            inline_offs[inline_off_len] = (off_timing, ev.channel, ev.midi_note);
                            inline_off_len += 1;
                        } else {
                            emit(NoteEvent::NoteOff {
                                timing: off_timing,
                                voice_id: None,
                                channel: ev.channel,
                                note: ev.midi_note,
                                velocity: 0.0,
                            });
                        }
                    } else {
                        self.active_mask[ch] |= bit;
                        self.active_end_q[ch][note] = ev.end_q;
                    }
                }
                _ => break,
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
            keyswitches: Vec::new(),
            controls: Vec::new(),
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
            let mut prev_timing = 0u32;
            sched.process_block(true, b0, b1, block, |ev| {
                assert!(
                    ev.timing() >= prev_timing,
                    "events within block must have monotonic sample offsets"
                );
                prev_timing = ev.timing();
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
                timing: 0,
                channel: 0,
                note: 60,
                ..
            }
        ));
        assert!(!sched.has_active_notes());
    }

    #[test]
    fn emits_cc_before_note_on_chases_on_seek_and_recenters_pitch_bend_on_stop() {
        let tl = Arc::new(MidiTimeline {
            generation: 2,
            score_end_q: 8.0,
            events: vec![
                ScheduledMidiNote {
                    start_q: 0.0,
                    end_q: 2.0,
                    midi_note: 62,
                    velocity: 0.9,
                    channel: 0,
                },
                ScheduledMidiNote {
                    start_q: 4.0,
                    end_q: 6.0,
                    midi_note: 69,
                    velocity: 1.0,
                    channel: 0,
                },
            ],
            keyswitches: Vec::new(),
            controls: vec![
                ScheduledMidiControl {
                    at_q: 0.0,
                    channel: 0,
                    kind: MidiExportControlKind::Cc { cc: 1, value: 0.35 },
                },
                ScheduledMidiControl {
                    at_q: 0.0,
                    channel: 0,
                    kind: MidiExportControlKind::Cc {
                        cc: 11,
                        value: 0.60,
                    },
                },
                ScheduledMidiControl {
                    at_q: 0.0,
                    channel: 0,
                    kind: MidiExportControlKind::PitchBend { value: 0.75 },
                },
                ScheduledMidiControl {
                    at_q: 2.0,
                    channel: 0,
                    kind: MidiExportControlKind::Cc { cc: 1, value: 0.92 },
                },
                ScheduledMidiControl {
                    at_q: 2.0,
                    channel: 0,
                    kind: MidiExportControlKind::Cc {
                        cc: 11,
                        value: 0.95,
                    },
                },
            ],
        });

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        // 1. Start at beat 0 -> CC1, CC11, PitchBend MUST fire BEFORE NoteOn at sample 0.
        let mut b0_evs = Vec::new();
        sched.process_block(true, 0.0, 0.05, 512, |ev| b0_evs.push(ev));
        assert_eq!(b0_evs.len(), 4);
        assert!(matches!(
            b0_evs[0],
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: 1,
                ..
            }
        ));
        assert!(matches!(
            b0_evs[1],
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: 11,
                ..
            }
        ));
        assert!(matches!(
            b0_evs[2],
            NoteEvent::MidiPitchBend {
                timing: 0,
                channel: 0,
                value,
            } if (value - 0.75).abs() < 1e-4
        ));
        assert!(matches!(
            b0_evs[3],
            NoteEvent::NoteOn {
                timing: 0,
                channel: 0,
                note: 62,
                ..
            }
        ));
        assert!(sched.has_bent_channels());

        // 2. Stop mid-bend -> active NoteOff AND PitchBend reset to 0.5 MUST both fire!
        let mut stop_evs = Vec::new();
        sched.process_block(false, 0.0, 0.0, 512, |ev| stop_evs.push(ev));
        assert!(stop_evs.iter().any(|e| matches!(
            e,
            NoteEvent::NoteOff {
                channel: 0,
                note: 62,
                ..
            }
        )));
        assert!(stop_evs.iter().any(|e| matches!(
            e,
            NoteEvent::MidiPitchBend {
                channel: 0,
                value,
                ..
            } if (*value - 0.5).abs() < 1e-6
        )));
        assert!(!sched.has_bent_channels());

        // 3. Seek directly to beat 4.0 -> must chase latest CC1 (0.92) and CC11 (0.95) before NoteOn 69!
        let mut seek_evs = Vec::new();
        sched.process_block(true, 4.0, 4.05, 512, |ev| seek_evs.push(ev));
        assert!(seek_evs.iter().any(|e| matches!(
            e,
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: 1,
                value,
            } if (*value - 0.92).abs() < 1e-4
        )));
        assert!(seek_evs.iter().any(|e| matches!(
            e,
            NoteEvent::MidiCC {
                timing: 0,
                channel: 0,
                cc: 11,
                value,
            } if (*value - 0.95).abs() < 1e-4
        )));
        assert!(matches!(
            seek_evs.last(),
            Some(NoteEvent::NoteOn {
                timing: 0,
                channel: 0,
                note: 69,
                ..
            })
        ));
    }

    #[test]
    fn emits_keyswitch_before_note_on_and_chases_keyswitch_and_uacc_on_seek() {
        let tl = Arc::new(MidiTimeline {
            generation: 3,
            score_end_q: 8.0,
            events: vec![
                ScheduledMidiNote {
                    start_q: 0.0,
                    end_q: 2.0,
                    midi_note: 74,
                    velocity: 0.8,
                    channel: 0,
                },
                ScheduledMidiNote {
                    start_q: 4.0,
                    end_q: 6.0,
                    midi_note: 78,
                    velocity: 0.85,
                    channel: 0,
                },
                ScheduledMidiNote {
                    start_q: 4.0,
                    end_q: 6.0,
                    midi_note: 60,
                    velocity: 0.8,
                    channel: 1,
                },
            ],
            keyswitches: vec![
                ScheduledMidiKeyswitch {
                    at_q: 0.0,
                    end_q: 0.0625,
                    midi_note: 0, // BBCSO Long
                    velocity: 0.5,
                    channel: 0,
                },
                ScheduledMidiKeyswitch {
                    at_q: 1.96875,
                    end_q: 2.03125,
                    midi_note: 2, // BBCSO Pizzicato
                    velocity: 0.5,
                    channel: 0,
                },
            ],
            controls: vec![ScheduledMidiControl {
                at_q: 1.96875,
                channel: 1,
                kind: MidiExportControlKind::Cc {
                    cc: 32,
                    value: 56.0 / 127.0,
                },
            }],
        });

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        // 1. Beat 0 -> Keyswitch 0 MUST fire at timing 0 strictly BEFORE musical NoteOn 74.
        let mut b0 = Vec::new();
        sched.process_block(true, 0.0, 0.05, 512, |ev| b0.push(ev));
        assert!(matches!(
            b0.first(),
            Some(NoteEvent::NoteOn {
                timing: 0,
                channel: 0,
                note: 0,
                ..
            })
        ));
        assert!(matches!(
            b0.get(1),
            Some(NoteEvent::NoteOn {
                timing: 0,
                channel: 0,
                note: 74,
                ..
            })
        ));

        // 2. Seek directly to beat 4.0 -> chases BOTH Keyswitch 2 (ch 0) AND UACC CC32=56 (ch 1)
        // strictly BEFORE musical NoteOn events at beat 4.0, with monotonic timings and clean NoteOff!
        let mut seek = Vec::new();
        let mut prev_t = 0u32;
        sched.process_block(true, 4.0, 4.05, 512, |ev| {
            assert!(ev.timing() >= prev_t);
            prev_t = ev.timing();
            seek.push(ev);
        });
        let cc32_idx = seek
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        timing: 0,
                        channel: 1,
                        cc: 32,
                        value
                    } if (*value - 56.0 / 127.0).abs() < 1e-4
                )
            })
            .expect("chased UACC CC32 on ch 1");
        let ks2_on_idx = seek
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        timing: 0,
                        channel: 0,
                        note: 2,
                        ..
                    }
                )
            })
            .expect("chased BBCSO Pizzicato keyswitch on ch 0");
        let note78_idx = seek
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        timing: 0,
                        channel: 0,
                        note: 78,
                        ..
                    }
                )
            })
            .expect("musical NoteOn 78 on ch 0");
        let ks2_off_idx = seek
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOff {
                        channel: 0,
                        note: 2,
                        ..
                    }
                )
            })
            .expect("clean release for chased keyswitch 2");
        assert!(cc32_idx < note78_idx);
        assert!(ks2_on_idx < note78_idx);
        assert!(ks2_off_idx > note78_idx);
    }
}
