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
use maac_workbench::score::{CompiledScore, ScoreTempoCurve};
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
    pub tempo_curve: ScoreTempoCurve,
    pub events: Vec<ScheduledMidiNote>,
    pub keyswitches: Vec<ScheduledMidiKeyswitch>,
    pub controls: Vec<ScheduledMidiControl>,
    /// Per-channel bitmask (`1u128 << cc`) of `(channel, cc)` pairs present
    /// in `controls`, enabling early exit in seek chase reverse scans across all 128 CCs.
    pub chase_cc_mask: [u128; 16],
    /// Bitmask (`1u16 << ch`) of channels present in `keyswitches`,
    /// enabling early exit in seek chase reverse scans.
    pub chase_ks_mask: u16,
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

        let chase_cc_mask = compute_chase_cc_mask(&controls);
        let chase_ks_mask = compute_chase_ks_mask(&keyswitches);

        Self {
            generation,
            score_end_q: score.score_end_q.max(0.0),
            tempo_curve: score.tempo_curve(),
            events,
            keyswitches,
            controls,
            chase_cc_mask,
            chase_ks_mask,
        }
    }

    /// Recompute `chase_cc_mask` and `chase_ks_mask` from `controls` and `keyswitches`.
    pub fn with_chase_masks(mut self) -> Self {
        self.chase_cc_mask = compute_chase_cc_mask(&self.controls);
        self.chase_ks_mask = compute_chase_ks_mask(&self.keyswitches);
        self
    }
}

fn control_kind_order(kind: MidiExportControlKind) -> (u8, u8) {
    match kind {
        MidiExportControlKind::Cc { cc, .. } => (0, cc),
        MidiExportControlKind::PitchBend { .. } => (1, 0),
    }
}

/// Max simultaneous `(channel, note)` slots across all 16 MIDI channels × 128 keys.
const MAX_NOTE_SLOTS: usize = 16 * 128;

fn compute_chase_cc_mask(controls: &[ScheduledMidiControl]) -> [u128; 16] {
    let mut mask = [0u128; 16];
    for c in controls {
        if c.channel < 16 {
            if let MidiExportControlKind::Cc { cc, .. } = c.kind {
                mask[c.channel as usize] |= 1u128 << cc.min(127);
            }
        }
    }
    mask
}

fn compute_chase_ks_mask(keyswitches: &[ScheduledMidiKeyswitch]) -> u16 {
    let mut mask = 0u16;
    for k in keyswitches {
        if k.channel < 16 {
            mask |= 1u16 << k.channel;
        }
    }
    mask
}

fn chase_controls_before<T>(
    controls: &[ScheduledMidiControl],
    ctrl_i: usize,
    block_start_q: f64,
    block_end_q: f64,
    chase_cc_mask: &[u128; 16],
    chase_cc_vals: &mut [[f32; 128]; 16],
    beat_to_timing: T,
) -> ([u128; 16], usize)
where
    T: Fn(f64) -> u32,
{
    let mut chased_mask = [0u128; 16];
    if ctrl_i == 0 {
        return (chased_mask, 0);
    }
    let mut remaining = *chase_cc_mask;
    let mut remaining_ch = 0u16;
    for (ch, &m) in remaining.iter().enumerate() {
        if m != 0 {
            remaining_ch |= 1u16 << ch;
        }
    }
    if remaining_ch == 0 {
        return (chased_mask, 0);
    }
    // If an event at sample 0 of this block already sets (ch, cc), skip stale chase.
    for c in &controls[ctrl_i..] {
        if c.at_q >= block_end_q {
            break;
        }
        if c.at_q > block_start_q + 1e-6 && beat_to_timing(c.at_q) > 0 {
            break;
        }
        if c.channel < 16 {
            if let MidiExportControlKind::Cc { cc, .. } = c.kind {
                let ch = c.channel as usize;
                remaining[ch] &= !(1u128 << cc.min(127));
                if remaining[ch] == 0 {
                    remaining_ch &= !(1u16 << ch);
                }
            }
        }
    }
    if remaining_ch == 0 {
        return (chased_mask, 0);
    }
    let mut scanned = 0usize;
    for c in controls[..ctrl_i].iter().rev() {
        scanned += 1;
        if c.channel >= 16 {
            continue;
        }
        if let MidiExportControlKind::Cc { cc, value } = c.kind {
            let ch = c.channel as usize;
            let cc_u = cc.min(127);
            let bit = 1u128 << cc_u;
            if (remaining[ch] & bit) != 0 {
                chase_cc_vals[ch][usize::from(cc_u)] = value.clamp(0.0, 1.0);
                chased_mask[ch] |= bit;
                remaining[ch] &= !bit;
                if remaining[ch] == 0 {
                    remaining_ch &= !(1u16 << ch);
                    if remaining_ch == 0 {
                        break;
                    }
                }
            }
        }
    }
    (chased_mask, scanned)
}

fn chase_keyswitches_before<T>(
    keyswitches: &[ScheduledMidiKeyswitch],
    ks_i: usize,
    block_start_q: f64,
    block_end_q: f64,
    chase_ks_mask: u16,
    beat_to_timing: T,
) -> ([Option<(u8, f32)>; 16], usize)
where
    T: Fn(f64) -> u32,
{
    let mut chased_ks: [Option<(u8, f32)>; 16] = [None; 16];
    if ks_i == 0 || chase_ks_mask == 0 {
        return (chased_ks, 0);
    }
    let mut remaining = chase_ks_mask;
    for k in &keyswitches[ks_i..] {
        if k.at_q >= block_end_q {
            break;
        }
        if k.at_q > block_start_q + 1e-6 && beat_to_timing(k.at_q) > 0 {
            break;
        }
        if k.channel < 16 {
            remaining &= !(1u16 << k.channel);
        }
    }
    if remaining == 0 {
        return (chased_ks, 0);
    }
    let mut scanned = 0usize;
    for k in keyswitches[..ks_i].iter().rev() {
        scanned += 1;
        if k.channel >= 16 {
            continue;
        }
        let bit = 1u16 << k.channel;
        if (remaining & bit) != 0 {
            chased_ks[k.channel as usize] = Some((k.midi_note, k.velocity));
            remaining &= !bit;
            if remaining == 0 {
                break;
            }
        }
    }
    (chased_ks, scanned)
}

/// Audio-thread MIDI Out state machine. Performs zero heap allocations in `process_block`.
pub struct MidiOutScheduler {
    timeline: Option<Arc<MidiTimeline>>,
    active_mask: [u128; 16],
    active_end_q: [[f64; 128]; 16],
    /// Bitmask of channels (`0..16`) whose pitch bend was moved off center (`0.5`).
    bent_channels: u16,
    was_playing: bool,
    last_end_beat: Option<f64>,
    /// Pre-allocated buffers sized for `MAX_NOTE_SLOTS` (16 × 128) so `process_block`
    /// never allocates and never overflows into out-of-order `NoteOff` emissions.
    pending_offs_buf: Vec<(u32, u8, u8)>,
    inline_offs_buf: Vec<(u32, u8, u8)>,
    /// Scratch table for chasing arbitrary CCs (`0..=127`) per channel on seek.
    chase_cc_vals: [[f32; 128]; 16],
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
            pending_offs_buf: Vec::with_capacity(MAX_NOTE_SLOTS),
            inline_offs_buf: Vec::with_capacity(MAX_NOTE_SLOTS),
            chase_cc_vals: [[0.0; 128]; 16],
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

    /// Tempo curve from the active compiled timeline, if loaded.
    pub fn tempo_curve(&self) -> Option<&ScoreTempoCurve> {
        self.timeline.as_ref().map(|t| &t.tempo_curve)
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

        // 1. Collect any currently sounding notes finishing before `block_end_q` into our
        // pre-allocated buffer (sized for all 16 × 128 keys) so we merge in strictly
        // non-decreasing sample-offset order with zero allocations and zero overflows.
        self.pending_offs_buf.clear();
        let mut pending_off_mask = [0u128; 16];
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
                    if self.pending_offs_buf.len() < self.pending_offs_buf.capacity() {
                        self.pending_offs_buf.push((timing, ch as u8, note as u8));
                        pending_off_mask[ch] |= 1u128 << note;
                        self.active_mask[ch] &= !(1u128 << note);
                    }
                }
            }
        }
        // Sort finishing NoteOffs by (timing, ch, note).
        self.pending_offs_buf.sort_unstable();

        // 2. Partition consecutive blocks exactly `[start_0, end_0), [end_0, end_1), ...`
        // with zero boundary overlap (no double-triggers) and zero small-gap drops.
        let prev_end_opt = if jumped { None } else { self.last_end_beat };
        let lower_bound = match prev_end_opt {
            Some(pe) => pe.max(0.0),
            None => block_start_q.max(0.0),
        };

        // Clone only the `Arc` pointer (no heap allocation, just atomic refcount bump) so
        // we can mutate `self.active_mask` / `self.bent_channels` freely during merge.
        let Some(tl) = self.timeline.clone() else {
            for &(timing, ch, note) in &self.pending_offs_buf {
                emit(NoteEvent::NoteOff {
                    timing,
                    voice_id: None,
                    channel: ch,
                    note,
                    velocity: 0.0,
                });
            }
            self.was_playing = true;
            self.last_end_beat = Some(prev_end_opt.map_or(block_end_q, |pe| block_end_q.max(pe)));
            return;
        };

        let mut ctrl_i = tl.controls.partition_point(|c| c.at_q < lower_bound);
        let mut ks_i = tl.keyswitches.partition_point(|k| k.at_q < lower_bound);

        // Track ultra-short notes (and chased keyswitches) that both start AND end inside
        // this single block without allocating, so their NoteOffs stay strictly monotonic.
        self.inline_offs_buf.clear();
        let mut inline_off_mask = [0u128; 16];

        // Zero-allocation full CC (`0..=127`) + Keyswitch chase on seek / transport start
        // with precomputed bitmask early exit:
        // Look backward from `ctrl_i` / `ks_i` for the most recent value of ANY CC emitted
        // by expression curves or custom articulation maps, plus the latest keyswitch per
        // channel. Chased CCs emit immediately at timing 0; chased keyswitches are merged
        // at `(timing=0, priority=Keyswitch)` so ALL controls at timing 0 precede keyswitches.
        if jumped && ctrl_i > 0 {
            let (chased_mask, _) = chase_controls_before(
                &tl.controls,
                ctrl_i,
                block_start_q,
                block_end_q,
                &tl.chase_cc_mask,
                &mut self.chase_cc_vals,
                beat_to_timing,
            );
            for (ch, &mask_init) in chased_mask.iter().enumerate() {
                let mut mask = mask_init;
                while mask != 0 {
                    let cc = mask.trailing_zeros() as u8;
                    mask &= !(1u128 << cc);
                    emit(NoteEvent::MidiCC {
                        timing: 0,
                        channel: ch as u8,
                        cc,
                        value: self.chase_cc_vals[ch][usize::from(cc)],
                    });
                }
            }
        }

        let mut chased_ks = if jumped && ks_i > 0 && tl.chase_ks_mask != 0 {
            chase_keyswitches_before(
                &tl.keyswitches,
                ks_i,
                block_start_q,
                block_end_q,
                tl.chase_ks_mask,
                beat_to_timing,
            )
            .0
        } else {
            [None; 16]
        };
        let mut chased_ks_ch = 0usize;

        let mut note_i = tl.events.partition_point(|e| e.start_q < lower_bound);
        let mut off_i = 0usize;

        // Advance `ctrl_i` / `ks_i` / `note_i` strictly past `prev_end` (no `- 1e-9` overlap).
        let skip_prev_ctrl = |idx: &mut usize| {
            while *idx < tl.controls.len() {
                let c = &tl.controls[*idx];
                if c.at_q >= block_end_q {
                    break;
                }
                if let Some(prev_end) = prev_end_opt {
                    if c.at_q < prev_end {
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
                    if k.at_q < prev_end {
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
                    if e.start_q < prev_end {
                        *idx += 1;
                        continue;
                    }
                }
                break;
            }
        };

        // 3. Strictly sample-ordered merge:
        //    priority at equal sample timing:
        //      NoteOff (0) < Control/PitchBend/CC (1) < Chased Keyswitch (2)
        //      < Keyswitch NoteOn (3) < Musical NoteOn (4).
        loop {
            while off_i < self.pending_offs_buf.len() && self.pending_offs_buf[off_i].1 == 0xFF {
                off_i += 1;
            }
            while chased_ks_ch < 16 && chased_ks[chased_ks_ch].is_none() {
                chased_ks_ch += 1;
            }
            skip_prev_ctrl(&mut ctrl_i);
            skip_prev_ks(&mut ks_i);
            skip_prev_note(&mut note_i);

            let next_off_t = if off_i < self.pending_offs_buf.len() {
                Some(self.pending_offs_buf[off_i].0)
            } else {
                None
            };
            let next_inline_off_idx = if !self.inline_offs_buf.is_empty() {
                let mut best_i = 0usize;
                for k in 1..self.inline_offs_buf.len() {
                    if self.inline_offs_buf[k] < self.inline_offs_buf[best_i] {
                        best_i = k;
                    }
                }
                Some(best_i)
            } else {
                None
            };
            let next_inline_off_t = next_inline_off_idx.map(|i| self.inline_offs_buf[i].0);

            let next_ctrl_t =
                if ctrl_i < tl.controls.len() && tl.controls[ctrl_i].at_q < block_end_q {
                    Some(beat_to_timing(tl.controls[ctrl_i].at_q))
                } else {
                    None
                };
            let next_chased_ks_t = if chased_ks_ch < 16 { Some(0u32) } else { None };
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
            let mut choice = 0u8; // 1=pending_off, 2=inline_off, 3=ctrl, 4=chased_ks, 5=keyswitch, 6=note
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
            if let Some(t) = next_chased_ks_t {
                let key = (t, 2);
                if best_key.is_none_or(|b| key < b) {
                    best_key = Some(key);
                    choice = 4;
                }
            }
            if let Some(t) = next_ks_t {
                let key = (t, 3);
                if best_key.is_none_or(|b| key < b) {
                    best_key = Some(key);
                    choice = 5;
                }
            }
            if let Some(t) = next_note_t {
                let key = (t, 4);
                if best_key.is_none_or(|b| key < b) {
                    choice = 6;
                }
            }

            match choice {
                1 => {
                    let (timing, ch, note) = self.pending_offs_buf[off_i];
                    off_i += 1;
                    pending_off_mask[ch as usize] &= !(1u128 << note);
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
                    let (timing, ch, note) = self.inline_offs_buf.swap_remove(idx);
                    inline_off_mask[ch as usize] &= !(1u128 << note);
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
                    let ch = chased_ks_ch;
                    let (note_u8, velocity) = chased_ks[ch].take().unwrap();
                    chased_ks_ch += 1;
                    let note = usize::from(note_u8);
                    let bit = 1u128 << note;
                    let timing = 0u32;

                    let mut needs_retrigger_off = false;
                    if (self.active_mask[ch] & bit) != 0 {
                        self.active_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                    }
                    if (pending_off_mask[ch] & bit) != 0 {
                        pending_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        for entry in &mut self.pending_offs_buf[off_i..] {
                            if entry.1 == ch as u8 && entry.2 == note_u8 {
                                entry.1 = 0xFF;
                            }
                        }
                    }
                    if (inline_off_mask[ch] & bit) != 0 {
                        inline_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        let mut k = 0;
                        while k < self.inline_offs_buf.len() {
                            let entry = self.inline_offs_buf[k];
                            if entry.1 == ch as u8 && entry.2 == note_u8 {
                                self.inline_offs_buf.swap_remove(k);
                            } else {
                                k += 1;
                            }
                        }
                    }
                    if needs_retrigger_off {
                        emit(NoteEvent::NoteOff {
                            timing,
                            voice_id: None,
                            channel: ch as u8,
                            note: note_u8,
                            velocity: 0.0,
                        });
                    }

                    emit(NoteEvent::NoteOn {
                        timing,
                        voice_id: None,
                        channel: ch as u8,
                        note: note_u8,
                        velocity,
                    });

                    if max_sample >= 1
                        && self.inline_offs_buf.len() < self.inline_offs_buf.capacity()
                    {
                        self.inline_offs_buf
                            .push((max_sample.min(16), ch as u8, note_u8));
                        inline_off_mask[ch] |= bit;
                    } else {
                        self.active_mask[ch] |= bit;
                        self.active_end_q[ch][note] = block_end_q;
                    }
                }
                5 => {
                    let ks = tl.keyswitches[ks_i];
                    ks_i += 1;
                    let timing = beat_to_timing(ks.at_q);
                    let ch = ks.channel as usize;
                    let note = ks.midi_note as usize;
                    let bit = 1u128 << note;

                    let mut needs_retrigger_off = false;
                    if (self.active_mask[ch] & bit) != 0 {
                        self.active_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                    }
                    if (pending_off_mask[ch] & bit) != 0 {
                        pending_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        for entry in &mut self.pending_offs_buf[off_i..] {
                            if entry.1 == ks.channel && entry.2 == ks.midi_note {
                                entry.1 = 0xFF;
                            }
                        }
                    }
                    if (inline_off_mask[ch] & bit) != 0 {
                        inline_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        let mut k = 0;
                        while k < self.inline_offs_buf.len() {
                            let entry = self.inline_offs_buf[k];
                            if entry.1 == ks.channel && entry.2 == ks.midi_note {
                                self.inline_offs_buf.swap_remove(k);
                            } else {
                                k += 1;
                            }
                        }
                    }
                    if needs_retrigger_off {
                        emit(NoteEvent::NoteOff {
                            timing,
                            voice_id: None,
                            channel: ks.channel,
                            note: ks.midi_note,
                            velocity: 0.0,
                        });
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
                        if self.inline_offs_buf.len() < self.inline_offs_buf.capacity() {
                            self.inline_offs_buf
                                .push((off_timing, ks.channel, ks.midi_note));
                            inline_off_mask[ch] |= bit;
                        } else {
                            self.active_mask[ch] |= bit;
                            self.active_end_q[ch][note] = ks.end_q;
                        }
                    } else {
                        self.active_mask[ch] |= bit;
                        self.active_end_q[ch][note] = ks.end_q;
                    }
                }
                6 => {
                    let ev = tl.events[note_i];
                    note_i += 1;
                    let timing = beat_to_timing(ev.start_q);
                    let ch = ev.channel as usize;
                    let note = ev.midi_note as usize;
                    let bit = 1u128 << note;

                    // Retrigger cleanly and cancel any scheduled pending/inline NoteOff
                    // on `(ch, note)` so an earlier overlapping note never cuts off this one.
                    let mut needs_retrigger_off = false;
                    if (self.active_mask[ch] & bit) != 0 {
                        self.active_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                    }
                    if (pending_off_mask[ch] & bit) != 0 {
                        pending_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        for entry in &mut self.pending_offs_buf[off_i..] {
                            if entry.1 == ev.channel && entry.2 == ev.midi_note {
                                entry.1 = 0xFF;
                            }
                        }
                    }
                    if (inline_off_mask[ch] & bit) != 0 {
                        inline_off_mask[ch] &= !bit;
                        needs_retrigger_off = true;
                        let mut k = 0;
                        while k < self.inline_offs_buf.len() {
                            let entry = self.inline_offs_buf[k];
                            if entry.1 == ev.channel && entry.2 == ev.midi_note {
                                self.inline_offs_buf.swap_remove(k);
                            } else {
                                k += 1;
                            }
                        }
                    }
                    if needs_retrigger_off {
                        emit(NoteEvent::NoteOff {
                            timing,
                            voice_id: None,
                            channel: ev.channel,
                            note: ev.midi_note,
                            velocity: 0.0,
                        });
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
                        if self.inline_offs_buf.len() < self.inline_offs_buf.capacity() {
                            self.inline_offs_buf
                                .push((off_timing, ev.channel, ev.midi_note));
                            inline_off_mask[ch] |= bit;
                        } else {
                            // Never emit an out-of-order NoteOff directly; defer to active_mask.
                            self.active_mask[ch] |= bit;
                            self.active_end_q[ch][note] = ev.end_q;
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
        self.last_end_beat = Some(prev_end_opt.map_or(block_end_q, |pe| block_end_q.max(pe)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_timeline() -> Arc<MidiTimeline> {
        Arc::new(
            MidiTimeline {
                generation: 1,
                score_end_q: 4.0,
                tempo_curve: ScoreTempoCurve::default(),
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
                ..Default::default()
            }
            .with_chase_masks(),
        )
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
        let tl = Arc::new(
            MidiTimeline {
                generation: 2,
                score_end_q: 8.0,
                tempo_curve: ScoreTempoCurve::default(),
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
                ..Default::default()
            }
            .with_chase_masks(),
        );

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
        let tl = Arc::new(
            MidiTimeline {
                generation: 3,
                score_end_q: 8.0,
                tempo_curve: ScoreTempoCurve::default(),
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
                ..Default::default()
            }
            .with_chase_masks(),
        );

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

    #[test]
    fn block_boundary_events_fire_once_without_double_triggers_or_jitter_drops() {
        let block_end = 1.0_f64;
        let tl = Arc::new(
            MidiTimeline {
                generation: 4,
                score_end_q: 4.0,
                tempo_curve: ScoreTempoCurve::default(),
                events: vec![
                    // Sits in `[prev_end - 1e-9, prev_end)` — previously double-triggered!
                    ScheduledMidiNote {
                        start_q: block_end - 1e-12,
                        end_q: 1.5,
                        midi_note: 60,
                        velocity: 0.8,
                        channel: 0,
                    },
                    // Sits exactly at `prev_end` — must fire in Block 2 only.
                    ScheduledMidiNote {
                        start_q: block_end,
                        end_q: 1.5,
                        midi_note: 62,
                        velocity: 0.8,
                        channel: 0,
                    },
                    // Sits inside small positive host jitter gap `[prev_end, prev_end + 0.002)`.
                    ScheduledMidiNote {
                        start_q: block_end + 0.001,
                        end_q: 1.5,
                        midi_note: 64,
                        velocity: 0.8,
                        channel: 0,
                    },
                    // Sits just before second boundary `1.02 - 1e-12`.
                    ScheduledMidiNote {
                        start_q: 1.02 - 1e-12,
                        end_q: 1.5,
                        midi_note: 65,
                        velocity: 0.8,
                        channel: 0,
                    },
                ],
                keyswitches: vec![ScheduledMidiKeyswitch {
                    at_q: block_end - 1e-12,
                    end_q: block_end + 0.01,
                    midi_note: 12,
                    velocity: 0.5,
                    channel: 1,
                }],
                controls: vec![
                    ScheduledMidiControl {
                        at_q: block_end - 1e-12,
                        channel: 0,
                        kind: MidiExportControlKind::Cc { cc: 1, value: 0.7 },
                    },
                    ScheduledMidiControl {
                        at_q: block_end + 0.001,
                        channel: 0,
                        kind: MidiExportControlKind::Cc { cc: 11, value: 0.8 },
                    },
                ],
                ..Default::default()
            }
            .with_chase_masks(),
        );

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        let mut all = Vec::new();
        // Block 1: `[0.98, 1.0)`
        sched.process_block(true, 0.98, block_end, 512, |ev| all.push((1, ev)));
        // Block 2: small positive host jitter (`+0.002`, <= 0.05 so `!jumped`): `[1.002, 1.02)`
        sched.process_block(true, block_end + 0.002, 1.02, 512, |ev| all.push((2, ev)));
        // Block 3: tiny negative host jitter (`-5e-7`, within `1e-6` so `!jumped`): `[1.02 - 5e-7, 1.04)`
        sched.process_block(true, 1.02 - 5e-7, 1.04, 512, |ev| all.push((3, ev)));

        for note in [60u8, 62, 64, 65] {
            let count = all
                .iter()
                .filter(|(_, e)| {
                    matches!(e, NoteEvent::NoteOn { channel: 0, note: n, .. } if *n == note)
                })
                .count();
            assert_eq!(count, 1, "note {note} must fire exactly once, got {count}");
        }
        let ks_count = all
            .iter()
            .filter(|(_, e)| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        channel: 1,
                        note: 12,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(ks_count, 1, "boundary keyswitch must fire exactly once");

        let cc1_count = all
            .iter()
            .filter(|(_, e)| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        channel: 0,
                        cc: 1,
                        ..
                    }
                )
            })
            .count();
        let cc11_count = all
            .iter()
            .filter(|(_, e)| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        channel: 0,
                        cc: 11,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(cc1_count, 1, "boundary CC1 must fire exactly once");
        assert_eq!(cc11_count, 1, "jitter-gap CC11 must not be dropped");
    }

    #[test]
    fn overlapping_same_pitch_notes_and_keyswitches_do_not_cut_off_new_notes() {
        // Use exact power-of-2 beat span `[1.0, 1.0625)` (span = 1/16 beat) so sample offsets
        // are exact integers: 1.015625 -> 128, 1.03125 -> 256, 1.046875 -> 384.
        //
        // Case A: Note 1 started in Block 1 (`end_q = 1.046875`, lands in Block 2 `pending_offs`
        // at sample 384). Note 2 on the SAME `(ch=0, note=60)` starts in Block 2 at
        // `1.015625` (sample 128) and sustains to `2.0`. Note 1's stale `pending_offs` entry
        // must be cancelled at sample 128 so Note 2 is NOT killed at sample 384!
        //
        // Case B: Short Note 3 on `(ch=0, note=64)` starts at `1.0078125` (sample 64) and ends
        // at `1.0546875` (sample 448, scheduled in `inline_offs`). Note 4 on `(ch=0, note=64)`
        // starts at `1.03125` (sample 256) and sustains to `2.0`. Note 3's `inline_offs` entry
        // must be cancelled at sample 256!
        let tl = Arc::new(
            MidiTimeline {
                generation: 5,
                score_end_q: 4.0,
                tempo_curve: ScoreTempoCurve::default(),
                events: vec![
                    ScheduledMidiNote {
                        start_q: 0.96875,
                        end_q: 1.046875,
                        midi_note: 60,
                        velocity: 0.8,
                        channel: 0,
                    },
                    ScheduledMidiNote {
                        start_q: 1.0078125,
                        end_q: 1.0546875,
                        midi_note: 64,
                        velocity: 0.8,
                        channel: 0,
                    },
                    ScheduledMidiNote {
                        start_q: 1.015625,
                        end_q: 2.0,
                        midi_note: 60,
                        velocity: 0.9,
                        channel: 0,
                    },
                    ScheduledMidiNote {
                        start_q: 1.03125,
                        end_q: 2.0,
                        midi_note: 64,
                        velocity: 0.9,
                        channel: 0,
                    },
                ],
                keyswitches: vec![
                    // Earlier keyswitch on ch 2 note 24 -> chased on seek to beat 3.0 with inline_off at sample 16.
                    ScheduledMidiKeyswitch {
                        at_q: 0.5,
                        end_q: 0.6,
                        midi_note: 24,
                        velocity: 0.5,
                        channel: 2,
                    },
                    // Overlapping keyswitch on SAME `(ch=2, note=24)` at sample ~5 of the seek block `[3.0, 3.02)`
                    // sustaining into next block (`end_q = 3.5`).
                    ScheduledMidiKeyswitch {
                        at_q: 3.0002,
                        end_q: 3.5,
                        midi_note: 24,
                        velocity: 0.7,
                        channel: 2,
                    },
                ],
                controls: Vec::new(),
                ..Default::default()
            }
            .with_chase_masks(),
        );

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        // Block 1 starts Note 60 (`[0.9375, 1.0)`).
        let mut b1 = Vec::new();
        sched.process_block(true, 0.9375, 1.0, 512, |ev| b1.push(ev));
        assert!(b1
            .iter()
            .any(|e| matches!(e, NoteEvent::NoteOn { note: 60, .. })));

        // Block 2 (`[1.0, 1.0625)`): verify monotonic timing and zero cutoff after new NoteOn!
        let mut b2 = Vec::new();
        let mut prev_t = 0u32;
        sched.process_block(true, 1.0, 1.0625, 512, |ev| {
            assert!(ev.timing() >= prev_t, "non-monotonic timing in block 2");
            prev_t = ev.timing();
            b2.push(ev);
        });

        // For note 60: must see NoteOff(128) followed by NoteOn(128), and NO NoteOff at 384!
        let n60: Vec<_> = b2
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn { note: 60, .. } | NoteEvent::NoteOff { note: 60, .. }
                )
            })
            .collect();
        assert_eq!(n60.len(), 2, "note 60 events in block 2: {n60:?}");
        assert!(matches!(n60[0], NoteEvent::NoteOff { timing: 128, .. }));
        assert!(matches!(n60[1], NoteEvent::NoteOn { timing: 128, .. }));

        // For note 64: NoteOn(64) -> retrigger NoteOff(256) -> NoteOn(256), and NO stale NoteOff(448)!
        let n64: Vec<_> = b2
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn { note: 64, .. } | NoteEvent::NoteOff { note: 64, .. }
                )
            })
            .collect();
        assert_eq!(n64.len(), 3, "note 64 events in block 2: {n64:?}");
        assert!(matches!(n64[0], NoteEvent::NoteOn { timing: 64, .. }));
        assert!(matches!(n64[1], NoteEvent::NoteOff { timing: 256, .. }));
        assert!(matches!(n64[2], NoteEvent::NoteOn { timing: 256, .. }));

        // Case C: Seek to beat 3.0 (`[3.0, 3.02)`). Chased keyswitch 24 fires at t=0 (inline_off
        // would have been at t=16), then timeline keyswitch 24 fires at t=5 and sustains to 3.5.
        // Chased keyswitch's stale inline_off at t=16 MUST be cancelled!
        let mut seek_evs = Vec::new();
        let mut prev_seek_t = 0u32;
        sched.process_block(true, 3.0, 3.02, 512, |ev| {
            assert!(ev.timing() >= prev_seek_t);
            prev_seek_t = ev.timing();
            seek_evs.push(ev);
        });
        let ks24: Vec<_> = seek_evs
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        channel: 2,
                        note: 24,
                        ..
                    } | NoteEvent::NoteOff {
                        channel: 2,
                        note: 24,
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(
            ks24.len(),
            3,
            "expected chased NoteOn(0), retrigger NoteOff(t), new NoteOn(t) with NO stale NoteOff(16), got {ks24:?}"
        );
        assert!(matches!(ks24[0], NoteEvent::NoteOn { timing: 0, .. }));
        assert!(
            matches!(ks24[1], NoteEvent::NoteOff { timing, .. } if *timing > 0 && *timing < 16)
        );
        assert!(matches!(ks24[2], NoteEvent::NoteOn { timing, .. } if *timing > 0 && *timing < 16));
    }

    #[test]
    fn custom_articulation_cc_chased_on_seek_and_emitted_before_keyswitch_at_timing_zero() {
        let tl = Arc::new(
            MidiTimeline {
                generation: 6,
                score_end_q: 8.0,
                tempo_curve: ScoreTempoCurve::default(),
                events: vec![ScheduledMidiNote {
                    start_q: 4.0,
                    end_q: 5.0,
                    midi_note: 67,
                    velocity: 0.85,
                    channel: 0,
                }],
                keyswitches: vec![ScheduledMidiKeyswitch {
                    at_q: 1.0,
                    end_q: 1.1,
                    midi_note: 12,
                    velocity: 0.6,
                    channel: 0,
                }],
                controls: vec![
                    // Custom articulation CCs outside [1, 11, 32, 74]: CC 20 and CC 64!
                    ScheduledMidiControl {
                        at_q: 1.0,
                        channel: 0,
                        kind: MidiExportControlKind::Cc {
                            cc: 20,
                            value: 0.25,
                        },
                    },
                    ScheduledMidiControl {
                        at_q: 2.0,
                        channel: 0,
                        kind: MidiExportControlKind::Cc {
                            cc: 20,
                            value: 0.75,
                        },
                    },
                    ScheduledMidiControl {
                        at_q: 2.5,
                        channel: 0,
                        kind: MidiExportControlKind::Cc { cc: 64, value: 1.0 },
                    },
                    // Fresh CC 1 right AT beat 4.0 (timing 0): must ALSO emit BEFORE chased keyswitch 12!
                    ScheduledMidiControl {
                        at_q: 4.0,
                        channel: 0,
                        kind: MidiExportControlKind::Cc { cc: 1, value: 0.88 },
                    },
                ],
                ..Default::default()
            }
            .with_chase_masks(),
        );

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        let mut evs = Vec::new();
        let mut prev_t = 0u32;
        sched.process_block(true, 4.0, 4.05, 512, |ev| {
            assert!(ev.timing() >= prev_t);
            prev_t = ev.timing();
            evs.push(ev);
        });

        let cc20_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        timing: 0,
                        channel: 0,
                        cc: 20,
                        value
                    } if (*value - 0.75).abs() < 1e-4
                )
            })
            .expect("latest custom CC 20 (0.75) must be chased");
        let cc64_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        timing: 0,
                        channel: 0,
                        cc: 64,
                        value
                    } if (*value - 1.0).abs() < 1e-4
                )
            })
            .expect("custom CC 64 (1.0) must be chased");
        let cc1_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::MidiCC {
                        timing: 0,
                        channel: 0,
                        cc: 1,
                        value
                    } if (*value - 0.88).abs() < 1e-4
                )
            })
            .expect("timeline CC 1 at beat 4.0 must emit");
        let ks_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        timing: 0,
                        channel: 0,
                        note: 12,
                        ..
                    }
                )
            })
            .expect("chased keyswitch 12 must emit at timing 0");
        let note_idx = evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    NoteEvent::NoteOn {
                        timing: 0,
                        channel: 0,
                        note: 67,
                        ..
                    }
                )
            })
            .expect("musical NoteOn 67 must emit at timing 0");

        // All Controls (both chased custom CCs and timeline CC at t=0) MUST precede Keyswitch < NoteOn.
        assert!(cc20_idx < ks_idx);
        assert!(cc64_idx < ks_idx);
        assert!(cc1_idx < ks_idx);
        assert!(ks_idx < note_idx);
    }

    #[test]
    fn many_simultaneous_pending_and_inline_offs_stay_strictly_monotonic() {
        // 160 notes (> old 128 pending_offs cap) ending across Block 2 in staggered order,
        // PLUS 64 ultra-short intra-block notes (> old 48 inline_offs cap) in Block 2!
        let mut events = Vec::new();
        for i in 0..160usize {
            let ch = (i / 64) as u8;
            let note = (20 + (i % 64)) as u8;
            events.push(ScheduledMidiNote {
                start_q: 0.0,
                end_q: 1.0 + (i as f64) * 0.0001,
                midi_note: note,
                velocity: 0.7,
                channel: ch,
            });
        }
        for i in 0..64usize {
            let ch = (4 + i / 32) as u8;
            let note = (30 + (i % 32)) as u8;
            let s = 1.001 + (i as f64) * 0.0001;
            events.push(ScheduledMidiNote {
                start_q: s,
                end_q: s + 0.005,
                midi_note: note,
                velocity: 0.8,
                channel: ch,
            });
        }
        events.sort_by(|a, b| a.start_q.total_cmp(&b.start_q));

        let tl = Arc::new(
            MidiTimeline {
                generation: 7,
                score_end_q: 4.0,
                tempo_curve: ScoreTempoCurve::default(),
                events,
                keyswitches: Vec::new(),
                controls: Vec::new(),
                ..Default::default()
            }
            .with_chase_masks(),
        );

        let mut sched = MidiOutScheduler::new();
        sched.set_timeline(Some(tl));

        // Block 1: starts all 160 long notes.
        let mut on_count_b1 = 0usize;
        sched.process_block(true, 0.0, 1.0, 512, |ev| {
            if matches!(ev, NoteEvent::NoteOn { .. }) {
                on_count_b1 += 1;
            }
        });
        assert_eq!(on_count_b1, 160);

        // Block 2: finishes all 160 pending notes AND starts+finishes all 64 short notes.
        let mut prev_t = 0u32;
        let mut offs_b2 = 0usize;
        let mut ons_b2 = 0usize;
        sched.process_block(true, 1.0, 1.05, 512, |ev| {
            assert!(
                ev.timing() >= prev_t,
                "overflow must never produce out-of-order timing: {} < {}",
                ev.timing(),
                prev_t
            );
            prev_t = ev.timing();
            match ev {
                NoteEvent::NoteOn { .. } => ons_b2 += 1,
                NoteEvent::NoteOff { .. } => offs_b2 += 1,
                _ => {}
            }
        });
        assert_eq!(ons_b2, 64);
        assert_eq!(offs_b2, 160 + 64);
        assert!(!sched.has_active_notes());
    }

    #[test]
    fn chase_reverse_scan_early_exit_matches_full_reverse_scan() {
        // Naive full reverse scan reference implementations matching full 128-CC chase.
        fn naive_chase_cc(
            controls: &[ScheduledMidiControl],
            ctrl_i: usize,
            block_start_q: f64,
        ) -> ([u128; 16], [[f32; 128]; 16]) {
            let mut chased_mask = [0u128; 16];
            let mut skip = [0u128; 16];
            let mut vals = [[0.0f32; 128]; 16];
            for c in &controls[ctrl_i..] {
                if c.at_q > block_start_q + 1e-6 {
                    break;
                }
                if let MidiExportControlKind::Cc { cc, .. } = c.kind {
                    skip[c.channel as usize] |= 1u128 << cc.min(127);
                }
            }
            for c in controls[..ctrl_i].iter().rev() {
                if let MidiExportControlKind::Cc { cc, value } = c.kind {
                    let ch = c.channel as usize;
                    let cc_u = cc.min(127);
                    let bit = 1u128 << cc_u;
                    if ((skip[ch] | chased_mask[ch]) & bit) == 0 {
                        vals[ch][usize::from(cc_u)] = value.clamp(0.0, 1.0);
                        chased_mask[ch] |= bit;
                    }
                }
            }
            (chased_mask, vals)
        }

        fn naive_chase_ks(
            keyswitches: &[ScheduledMidiKeyswitch],
            ks_i: usize,
            block_start_q: f64,
        ) -> [Option<(u8, f32)>; 16] {
            let mut chased: [Option<(u8, f32)>; 16] = [None; 16];
            let mut skip = [false; 16];
            for k in &keyswitches[ks_i..] {
                if k.at_q > block_start_q + 1e-6 {
                    break;
                }
                skip[k.channel as usize] = true;
            }
            for k in keyswitches[..ks_i].iter().rev() {
                let ch = k.channel as usize;
                if !skip[ch] && chased[ch].is_none() {
                    chased[ch] = Some((k.midi_note, k.velocity));
                }
            }
            chased
        }

        // Build a large timeline: 1000 bars of dense CC1/CC11/CC64/CC74/PitchBend on ch 0 & ch 2,
        // plus a late-entering UACC CC32 on ch 5 starting at beat 200, and keyswitches on ch 0 & ch 3.
        let mut controls = Vec::new();
        let mut keyswitches = Vec::new();
        for step in 0..1000u32 {
            let at_q = f64::from(step) * 0.5;
            controls.push(ScheduledMidiControl {
                at_q,
                channel: 0,
                kind: MidiExportControlKind::Cc {
                    cc: 1,
                    value: (step % 100) as f32 / 100.0,
                },
            });
            controls.push(ScheduledMidiControl {
                at_q,
                channel: 0,
                kind: MidiExportControlKind::Cc {
                    cc: 11,
                    value: ((step + 17) % 100) as f32 / 100.0,
                },
            });
            controls.push(ScheduledMidiControl {
                at_q,
                channel: 2,
                kind: MidiExportControlKind::Cc {
                    cc: 74,
                    value: ((step + 33) % 100) as f32 / 100.0,
                },
            });
            controls.push(ScheduledMidiControl {
                at_q,
                channel: 0,
                kind: MidiExportControlKind::Cc { cc: 64, value: 1.0 },
            });
            controls.push(ScheduledMidiControl {
                at_q,
                channel: 0,
                kind: MidiExportControlKind::PitchBend { value: 0.55 },
            });
            if step >= 400 {
                controls.push(ScheduledMidiControl {
                    at_q,
                    channel: 5,
                    kind: MidiExportControlKind::Cc {
                        cc: 32,
                        value: ((step % 50) as f32) / 127.0,
                    },
                });
            }
            keyswitches.push(ScheduledMidiKeyswitch {
                at_q,
                end_q: at_q + 0.05,
                midi_note: (step % 12) as u8,
                velocity: 0.6,
                channel: 0,
            });
            if step >= 400 {
                keyswitches.push(ScheduledMidiKeyswitch {
                    at_q,
                    end_q: at_q + 0.05,
                    midi_note: 24 + (step % 8) as u8,
                    velocity: 0.7,
                    channel: 3,
                });
            }
        }

        let tl = MidiTimeline {
            generation: 10,
            score_end_q: 500.0,
            events: Vec::new(),
            keyswitches,
            controls,
            ..Default::default()
        }
        .with_chase_masks();

        // Check exact parity at start, before ch5/ch3 enter, right on event boundaries, and near end.
        for &seek_q in &[0.0f64, 0.25, 100.0, 100.25, 200.0, 200.25, 450.0, 499.75] {
            let lower = (seek_q - 1e-9).max(0.0);
            let ctrl_i = tl.controls.partition_point(|c| c.at_q < lower);
            let ks_i = tl.keyswitches.partition_point(|k| k.at_q < lower);

            let mut fast_vals = [[0.0f32; 128]; 16];
            let (fast_mask, _) = chase_controls_before(
                &tl.controls,
                ctrl_i,
                seek_q,
                seek_q + 0.05,
                &tl.chase_cc_mask,
                &mut fast_vals,
                |q| if q <= seek_q + 1e-6 { 0 } else { 1 },
            );
            let (ref_mask, ref_vals) = naive_chase_cc(&tl.controls, ctrl_i, seek_q);
            assert_eq!(
                fast_mask, ref_mask,
                "CC chase mask mismatch at seek_q={seek_q}"
            );
            assert_eq!(
                fast_vals, ref_vals,
                "CC chase vals mismatch at seek_q={seek_q}"
            );

            let (fast_ks, _) = chase_keyswitches_before(
                &tl.keyswitches,
                ks_i,
                seek_q,
                seek_q + 0.05,
                tl.chase_ks_mask,
                |q| if q <= seek_q + 1e-6 { 0 } else { 1 },
            );
            let ref_ks = naive_chase_ks(&tl.keyswitches, ks_i, seek_q);
            assert_eq!(fast_ks, ref_ks, "KS chase mismatch at seek_q={seek_q}");
        }

        // Verify early exit at seek_q = 499.75 scans only the final handful of events instead of all N.
        let seek_q = 499.75;
        let ctrl_i = tl.controls.partition_point(|c| c.at_q < seek_q - 1e-9);
        let ks_i = tl.keyswitches.partition_point(|k| k.at_q < seek_q - 1e-9);
        let mut vals_buf = [[0.0f32; 128]; 16];
        let (_, scanned_cc) = chase_controls_before(
            &tl.controls,
            ctrl_i,
            seek_q,
            seek_q + 0.05,
            &tl.chase_cc_mask,
            &mut vals_buf,
            |q| if q <= seek_q + 1e-6 { 0 } else { 1 },
        );
        let (_, scanned_ks) = chase_keyswitches_before(
            &tl.keyswitches,
            ks_i,
            seek_q,
            seek_q + 0.05,
            tl.chase_ks_mask,
            |q| if q <= seek_q + 1e-6 { 0 } else { 1 },
        );
        assert!(ctrl_i > 5000);
        assert!(ks_i > 1500);
        assert!(
            scanned_cc <= 12,
            "expected CC chase early exit, scanned {scanned_cc} of {ctrl_i}"
        );
        assert!(
            scanned_ks <= 4,
            "expected KS chase early exit, scanned {scanned_ks} of {ks_i}"
        );

        // Verify exact boundary seek where all present channels/slots are already set at seek_q scans 0.
        let boundary_q = 450.0;
        let ctrl_i_b = tl.controls.partition_point(|c| c.at_q < boundary_q - 1e-9);
        let ks_i_b = tl
            .keyswitches
            .partition_point(|k| k.at_q < boundary_q - 1e-9);
        let (_, scanned_cc_b) = chase_controls_before(
            &tl.controls,
            ctrl_i_b,
            boundary_q,
            boundary_q + 0.05,
            &tl.chase_cc_mask,
            &mut vals_buf,
            |q| if q <= boundary_q + 1e-6 { 0 } else { 1 },
        );
        let (_, scanned_ks_b) = chase_keyswitches_before(
            &tl.keyswitches,
            ks_i_b,
            boundary_q,
            boundary_q + 0.05,
            tl.chase_ks_mask,
            |q| if q <= boundary_q + 1e-6 { 0 } else { 1 },
        );
        assert_eq!(scanned_cc_b, 0);
        assert_eq!(scanned_ks_b, 0);

        // Verify timeline with only PitchBend (no CCs) has zero mask and scans 0 events.
        let non_chased = MidiTimeline {
            generation: 11,
            score_end_q: 10.0,
            controls: vec![ScheduledMidiControl {
                at_q: 0.0,
                channel: 0,
                kind: MidiExportControlKind::PitchBend { value: 0.7 },
            }],
            ..Default::default()
        }
        .with_chase_masks();
        assert_eq!(non_chased.chase_cc_mask, [0u128; 16]);
        let (_, scanned_zero) = chase_controls_before(
            &non_chased.controls,
            non_chased.controls.len(),
            5.0,
            5.05,
            &non_chased.chase_cc_mask,
            &mut vals_buf,
            |_| 1,
        );
        assert_eq!(scanned_zero, 0);
    }
}
