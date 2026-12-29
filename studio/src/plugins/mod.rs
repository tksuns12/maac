//! External DAW plugin hosting (macOS Audio Unit v2, CLAP 1.2, & VST3) for MaaC Studio.
//!
//! All plugin discovery, instantiation, parameter control, state persistence,
//! and audio rendering live strictly inside `studio/`, keeping `maac` core pure
//! Rust and bit-identical. `HostRack` implements `maac::dsp::HostProcessor`
//! so hosted instruments and insert effects run inline on `Playback`'s producer
//! thread (512-frame chunks) while keeping `Playback::read` 0-alloc.

#[cfg(target_os = "macos")]
pub mod au;
pub mod clap;
pub mod clap_abi;
pub mod freeze;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) mod native_window;
pub mod rack_file;
pub mod vst3;

use std::collections::BTreeMap;
use std::path::PathBuf;

use maac::dsp::{HostBlockContext, HostNoteEvent, HostProcessor};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum PluginFormat {
    Au,
    Clap,
    Vst3,
}

impl PluginFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Au => "AU",
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum PluginKind {
    Instrument,
    Effect,
}

impl PluginKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Instrument => "Inst",
            Self::Effect => "FX",
        }
    }
}

/// Stable metadata describing one discovered external plugin.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PluginDescriptor {
    /// Stable identifier (e.g. `au:aufx:dely:appl` or `clap:org.surge-synth-team.surge-xt`).
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub format: PluginFormat,
    pub kind: PluginKind,
    /// Filesystem bundle path for CLAP plugins (empty for macOS AU components).
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// Metadata for one automatable parameter exposed by a hosted plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginParamDescriptor {
    pub id: u32,
    pub name: String,
    pub unit_label: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub logarithmic: bool,
}

impl PluginParamDescriptor {
    pub fn to_slider_pos(&self, val: f32) -> f32 {
        let clamped = val.clamp(self.min, self.max);
        if self.logarithmic && self.min > 0.0 && self.max > self.min {
            let lo = self.min.ln();
            let hi = self.max.ln();
            ((clamped.ln() - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            let span = (self.max - self.min).max(1e-6);
            ((clamped - self.min) / span).clamp(0.0, 1.0)
        }
    }

    pub fn value_at_slider_pos(&self, pos: f32) -> f32 {
        let t = pos.clamp(0.0, 1.0);
        if self.logarithmic && self.min > 0.0 && self.max > self.min {
            let lo = self.min.ln();
            let hi = self.max.ln();
            (lo + t * (hi - lo)).exp().clamp(self.min, self.max)
        } else {
            (self.min + t * (self.max - self.min)).clamp(self.min, self.max)
        }
    }

    pub fn format_value(&self, val: f32) -> String {
        if self.unit_label.is_empty() {
            if self.max - self.min >= 50.0 {
                format!("{val:.1}")
            } else {
                format!("{val:.2}")
            }
        } else if self.max - self.min >= 50.0 {
            format!("{val:.1} {}", self.unit_label)
        } else {
            format!("{val:.2} {}", self.unit_label)
        }
    }
}

/// Sample-accurate MIDI Control Change event delivered to a hosted instrument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostMidiCc {
    pub frame_offset: usize,
    pub cc: u8,
    pub value: u8,
}

/// Sample-accurate 14-bit MIDI Pitch Bend event (`0..=16383`, center `8192`)
/// delivered to a hosted instrument on MIDI channel 1 (index 0).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostMidiPitchBend {
    pub frame_offset: usize,
    pub value: u16,
}

impl HostMidiPitchBend {
    /// Neutral center pitch bend value (`0` cents offset).
    pub const CENTER: u16 = 8192;

    /// Map a pitch offset in cents to a 14-bit MIDI pitch bend value for a
    /// receiver whose bend range is `±range_semitones` (standard GM MIDI is
    /// `2.0`; SFZ instruments with `bend_up=1200 / bend_down=-1200` use `12.0`).
    pub fn from_cents(frame_offset: usize, cents: f64, range_semitones: f64) -> Self {
        let range_cents = (range_semitones * 100.0).max(1.0);
        let norm = if cents.is_finite() {
            (cents / range_cents).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let raw = (f64::from(Self::CENTER) + norm * 8191.0).round() as i32;
        Self {
            frame_offset,
            value: raw.clamp(0, 16383) as u16,
        }
    }
}

/// Unified runtime trait for a loaded AU, CLAP, or VST3 plugin instance.
pub trait PluginInstance: Send {
    fn descriptor(&self) -> &PluginDescriptor;
    fn activate(&mut self, sample_rate: f64, max_block_frames: usize) -> Result<(), String>;
    /// Notify the plugin whether it is rendering offline (faster than real time)
    /// vs. live real-time playback, so disk-streaming samplers (e.g. `sfizz`)
    /// load sample tails synchronously instead of dropping out mid-note.
    fn set_offline_render(&mut self, _offline: bool) {}
    fn reset(&mut self);
    fn params(&self) -> &[PluginParamDescriptor];
    fn get_param(&self, param_id: u32) -> Option<f32>;
    fn set_param(&mut self, param_id: u32, value: f32);
    fn process_instrument(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        channels: usize,
        out: &mut [f64],
    );
    /// Render one instrument block with both Note and MIDI CC events (e.g.
    /// CC1 Modulation/Dynamics, CC11 Expression, CC32 UACC). Defaults to
    /// `process_instrument` for mock or CC-less backends.
    fn process_instrument_with_cc(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        _cc_events: &[HostMidiCc],
        channels: usize,
        out: &mut [f64],
    ) {
        self.process_instrument(ctx, events, channels, out);
    }
    /// Render one instrument block with Note, MIDI CC, and 14-bit Pitch Bend
    /// events (for bends, slides, and vibrato). Defaults to
    /// `process_instrument_with_cc` for mock or pitch-bend-less backends.
    fn process_instrument_with_midi(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        cc_events: &[HostMidiCc],
        _pitch_bends: &[HostMidiPitchBend],
        channels: usize,
        out: &mut [f64],
    ) {
        self.process_instrument_with_cc(ctx, events, cc_events, channels, out);
    }
    fn process_effect(&mut self, ctx: HostBlockContext, channels: usize, io: &mut [f64]);
    fn save_state(&self) -> Result<Vec<u8>, String>;
    fn load_state(&mut self, bytes: &[u8]) -> Result<(), String>;

    /// Whether this plugin instance can open a native floating OS window.
    fn has_native_ui(&self) -> bool {
        false
    }
    /// Whether this plugin's native floating window is currently open.
    fn is_native_ui_open(&self) -> bool {
        false
    }
    /// Open (or bring to front) this plugin's native floating UI window.
    /// Must be called on the main GUI thread.
    fn open_native_ui(&mut self, _title: &str) -> Result<(), String> {
        Err("native plugin UI is not supported on this platform".into())
    }
    /// Close and destroy this plugin's native floating UI window if open.
    /// Must be called on the main GUI thread.
    fn close_native_ui(&mut self) {}
    /// Main-thread tick hook (dispatches CLAP `on_main_thread`, resizes, and
    /// cleans up windows closed by the user). Returns `true` if UI state changed
    /// or a native window is open and parameters may have changed.
    fn poll_main_thread(&mut self) -> bool {
        false
    }
}

/// Where a hosted plugin slot is attached in the project graph.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum SlotTarget {
    /// Replaces the built-in synth on an instrument track node (`node_id`).
    TrackInstrument(String),
    /// Post-node insert effect on any non-delay-cycle node (`node_id`).
    NodeInsert(String),
    /// Post-mix insert effect on the final stereo master output.
    MasterInsert,
}

/// Snapshot of a hosted slot for rendering Studio's Mixer & Inspector UI
/// without holding the audio rack lock during `iced::view`.
#[derive(Clone, Debug)]
pub struct PluginSlotSummary {
    pub slot_id: u64,
    pub target: SlotTarget,
    pub descriptor: PluginDescriptor,
    pub bypassed: bool,
    pub has_native_ui: bool,
    pub native_ui_open: bool,
    pub params: Vec<PluginParamDescriptor>,
    pub param_values: Vec<(u32, f32)>,
}

struct HostedSlot {
    slot_id: u64,
    target: SlotTarget,
    bypassed: bool,
    instance: Box<dyn PluginInstance>,
}

/// Scan installed plugins for the specified subset of formats, sorted cleanly by kind & name.
pub fn scan_installed_plugins_for(formats: &[PluginFormat]) -> Vec<PluginDescriptor> {
    let mut all = Vec::new();
    #[cfg(target_os = "macos")]
    if formats.contains(&PluginFormat::Au) {
        all.extend(au::scan_audio_units());
    }
    if formats.contains(&PluginFormat::Clap) {
        all.extend(clap::scan_clap_plugins());
    }
    if formats.contains(&PluginFormat::Vst3) {
        all.extend(vst3::scan_vst3_plugins());
    }
    all.sort_by(|a, b| {
        (
            a.kind == PluginKind::Effect,
            a.name.to_ascii_lowercase(),
            a.vendor.to_ascii_lowercase(),
        )
            .cmp(&(
                b.kind == PluginKind::Effect,
                b.name.to_ascii_lowercase(),
                b.vendor.to_ascii_lowercase(),
            ))
    });
    all
}

/// Scan all installed plugins (macOS AUv2 + CLAP + VST3) sorted cleanly by kind & name.
pub fn scan_installed_plugins() -> Vec<PluginDescriptor> {
    scan_installed_plugins_for(&[PluginFormat::Au, PluginFormat::Clap, PluginFormat::Vst3])
}

/// Instantiate a discovered plugin descriptor and activate it for audio rendering.
pub fn instantiate_plugin(
    desc: &PluginDescriptor,
    sample_rate: f64,
    max_block_frames: usize,
) -> Result<Box<dyn PluginInstance>, String> {
    let mut instance: Box<dyn PluginInstance> = match desc.format {
        #[cfg(target_os = "macos")]
        PluginFormat::Au => Box::new(au::AuInstance::new(desc)?),
        #[cfg(not(target_os = "macos"))]
        PluginFormat::Au => {
            return Err("Audio Units are only supported on macOS".into());
        }
        PluginFormat::Clap => Box::new(clap::ClapInstance::new(desc)?),
        PluginFormat::Vst3 => Box::new(vst3::Vst3Instance::new(desc)?),
    };
    instance.activate(sample_rate, max_block_frames)?;
    Ok(instance)
}

/// Pump silent audio blocks and platform runloops for `warmup_ms` so plugins
/// that load sample libraries asynchronously (e.g. Spitfire BBCSO Discover,
/// sfizz) complete preload before frame 0, then reset state cleanly.
pub fn warmup_plugin(instance: &mut dyn PluginInstance, warmup_ms: u64, sample_rate: f64) {
    if warmup_ms == 0 {
        return;
    }
    let sr = sample_rate.max(8_000.0);
    let block = 512usize;
    let mut scratch = vec![0.0_f64; block * 2];
    let is_inst = instance.descriptor().kind == PluginKind::Instrument;
    let start = std::time::Instant::now();
    let deadline = start + std::time::Duration::from_millis(warmup_ms);
    // Some JUCE/Spitfire sample libraries (e.g. BBCSO Discover) defer loading
    // their default factory preset until state is queried once worker threads
    // have initialized (~350ms). Perform one read-only `save_state()` probe
    // early in warmup so the remaining window finishes sample preloading.
    let lazy_init_after = std::time::Duration::from_millis((warmup_ms / 3).clamp(150, 450));
    let mut probed_lazy_init = false;
    let mut cursor = 0u64;
    while std::time::Instant::now() < deadline {
        #[cfg(target_os = "macos")]
        au::pump_cf_runloop_once(0.02);
        let _ = instance.poll_main_thread();
        scratch.fill(0.0);
        let ctx = HostBlockContext {
            start_frame: cursor,
            frames: block,
            sample_rate_hz: sr,
            tempo_bpm: 120.0,
        };
        if is_inst {
            instance.process_instrument(ctx, &[], 2, &mut scratch);
        } else {
            instance.process_effect(ctx, 2, &mut scratch);
        }
        cursor = cursor.saturating_add(block as u64);
        if !probed_lazy_init && start.elapsed() >= lazy_init_after {
            let _ = instance.save_state();
            probed_lazy_init = true;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if !remaining.is_zero() {
            std::thread::sleep(remaining.min(std::time::Duration::from_millis(15)));
        }
    }
    instance.reset();
}

/// Resolve and apply human-readable `named_params` onto `instance`, returning
/// warnings for any parameter name that did not match.
pub fn apply_named_params(
    instance: &mut dyn PluginInstance,
    named_params: &BTreeMap<String, f32>,
) -> Vec<String> {
    if named_params.is_empty() {
        return Vec::new();
    }
    let catalog: Vec<(u32, String, f32, f32)> = instance
        .params()
        .iter()
        .map(|p| (p.id, p.name.clone(), p.min, p.max))
        .collect();
    let mut warnings = Vec::new();
    for (needle, &value) in named_params {
        if !value.is_finite() {
            warnings.push(format!("ignored nonfinite param `{needle}`"));
            continue;
        }
        let lower = needle.trim().to_ascii_lowercase();
        let exact = catalog
            .iter()
            .find(|(_, name, _, _)| name.trim().eq_ignore_ascii_case(&lower));
        let chosen = exact.or_else(|| {
            catalog
                .iter()
                .find(|(_, name, _, _)| name.to_ascii_lowercase().contains(&lower))
        });
        if let Some(&(id, _, min, max)) = chosen {
            instance.set_param(id, value.clamp(min, max));
        } else {
            warnings.push(format!(
                "parameter `{needle}` not found on {}",
                instance.descriptor().name
            ));
        }
    }
    warnings
}

/// Resolve raw plugin state bytes for a `RackSlotRecord` from `state_file`
/// (preferred when set) or `state_b64`, automatically unwrapping Steinberg
/// `.vstpreset` containers for VST3 slots.
pub fn resolve_slot_state_bytes(
    rec: &rack_file::RackSlotRecord,
    base_dir: Option<&std::path::Path>,
) -> Result<Option<Vec<u8>>, String> {
    let raw = if let Some(rel_or_abs) = &rec.state_file {
        let path = if rel_or_abs.is_absolute() {
            rel_or_abs.clone()
        } else if let Some(dir) = base_dir {
            dir.join(rel_or_abs)
        } else {
            rel_or_abs.clone()
        };
        let bytes = std::fs::read(&path)
            .map_err(|err| format!("failed to read state_file {}: {err}", path.display()))?;
        Some(bytes)
    } else if let Some(b64) = &rec.state_b64 {
        Some(rack_file::base64_decode(b64)?)
    } else {
        None
    };
    Ok(raw.map(|bytes| {
        if rec.format == PluginFormat::Vst3 {
            rack_file::extract_vst3_component_state(&bytes).unwrap_or(bytes)
        } else {
            bytes
        }
    }))
}

/// Thread-safe plugin rack attached to `Playback` via `maac::dsp::HostProcessor`.
pub struct HostRack {
    sample_rate: f64,
    max_block_frames: usize,
    next_slot_id: u64,
    slots: Vec<HostedSlot>,
}

impl HostRack {
    pub fn new(sample_rate: f64, max_block_frames: usize) -> Self {
        Self {
            sample_rate: sample_rate.max(1.0),
            max_block_frames: max_block_frames.max(64),
            next_slot_id: 1,
            slots: Vec::new(),
        }
    }

    pub fn set_format(&mut self, sample_rate: f64, max_block_frames: usize) {
        let rate = sample_rate.max(1.0);
        let block = max_block_frames.max(64);
        if (self.sample_rate - rate).abs() < 1e-6 && self.max_block_frames == block {
            return;
        }
        self.sample_rate = rate;
        self.max_block_frames = block;
        for slot in &mut self.slots {
            let _ = slot.instance.activate(rate, block);
        }
    }

    pub fn format(&self) -> (f64, usize) {
        (self.sample_rate, self.max_block_frames)
    }

    /// Insert an already-instantiated plugin (replacing any existing
    /// `TrackInstrument` for the same node) and return `(slot_id, replaced)`.
    ///
    /// Callers can instantiate the plugin and drop any `replaced` instance
    /// outside the `HostRack` mutex so plugin DLL/COM init never stalls audio.
    pub fn insert_instance(
        &mut self,
        target: SlotTarget,
        instance: Box<dyn PluginInstance>,
    ) -> (u64, Option<Box<dyn PluginInstance>>) {
        let mut replaced = None;
        if let SlotTarget::TrackInstrument(ref node_id) = target {
            if let Some(pos) = self.slots.iter().position(|s| {
                matches!(&s.target, SlotTarget::TrackInstrument(existing) if existing == node_id)
            }) {
                replaced = Some(self.slots.remove(pos).instance);
            }
        }
        let slot_id = self.next_slot_id;
        self.next_slot_id += 1;
        self.slots.push(HostedSlot {
            slot_id,
            target,
            bypassed: false,
            instance,
        });
        (slot_id, replaced)
    }

    /// Add (or replace, for `TrackInstrument`) a hosted plugin slot and return its `slot_id`.
    pub fn add_slot(&mut self, target: SlotTarget, desc: &PluginDescriptor) -> Result<u64, String> {
        let instance = instantiate_plugin(desc, self.sample_rate, self.max_block_frames)?;
        let (slot_id, mut replaced) = self.insert_instance(target, instance);
        if let Some(old) = replaced.as_mut() {
            old.close_native_ui();
        }
        Ok(slot_id)
    }

    pub fn remove_slot(&mut self, slot_id: u64) -> bool {
        let before = self.slots.len();
        for slot in &mut self.slots {
            if slot.slot_id == slot_id {
                slot.instance.close_native_ui();
            }
        }
        self.slots.retain(|s| s.slot_id != slot_id);
        self.slots.len() != before
    }

    pub fn close_all_native_uis(&mut self) {
        for slot in &mut self.slots {
            slot.instance.close_native_ui();
        }
    }

    pub fn clear(&mut self) {
        self.close_all_native_uis();
        self.slots.clear();
    }

    /// Notify every loaded plugin slot whether rendering is offline (non-realtime).
    pub fn set_offline_render(&mut self, offline: bool) {
        for slot in &mut self.slots {
            slot.instance.set_offline_render(offline);
        }
    }

    pub fn toggle_native_ui(&mut self, slot_id: u64) -> Result<bool, String> {
        let Some(slot) = self.slots.iter_mut().find(|s| s.slot_id == slot_id) else {
            return Err("plugin slot no longer exists".into());
        };
        if slot.instance.is_native_ui_open() {
            slot.instance.close_native_ui();
            return Ok(false);
        }
        let target_label = match &slot.target {
            SlotTarget::TrackInstrument(n) => format!("{n} · Inst"),
            SlotTarget::NodeInsert(n) => format!("{n} · FX"),
            SlotTarget::MasterInsert => "Master · FX".into(),
        };
        let title = format!(
            "[{}] {} — {target_label}",
            slot.instance.descriptor().format.label(),
            slot.instance.descriptor().name
        );
        slot.instance.open_native_ui(&title)?;
        Ok(true)
    }

    /// Main-thread UI pump: dispatches CLAP `on_main_thread`, resizes, and
    /// detects closed floating windows. Returns `(any_ui_open, state_changed)`.
    #[allow(dead_code)]
    pub fn poll_main_thread(&mut self) -> (bool, bool) {
        let mut any_open = false;
        let mut changed = false;
        for slot in &mut self.slots {
            let was_open = slot.instance.is_native_ui_open();
            let polled = slot.instance.poll_main_thread();
            let now_open = slot.instance.is_native_ui_open();
            any_open |= now_open;
            if was_open != now_open || polled {
                changed = true;
            }
        }
        (any_open, changed)
    }

    /// Pump main-thread plugin callbacks and selectively refresh `summaries`
    /// in place without rebuilding the full rack summary or querying untouched
    /// slots over COM/AU/CLAP.
    ///
    /// Parameter values are queried ONLY for slots that reported dirty edits
    /// (`polled == true`), or for the currently inspected slot when its native
    /// UI is open and `periodic_sync` is true. Returns `any_ui_open`.
    pub fn poll_and_sync_summaries(
        &mut self,
        summaries: &mut Vec<PluginSlotSummary>,
        inspected_slot: Option<u64>,
        periodic_sync: bool,
    ) -> bool {
        let mut any_open = false;
        let mut structure_mismatch = summaries.len() != self.slots.len();

        for (idx, slot) in self.slots.iter_mut().enumerate() {
            let polled = slot.instance.poll_main_thread();
            let now_open = slot.instance.is_native_ui_open();
            any_open |= now_open;

            if structure_mismatch {
                continue;
            }
            let Some(summary) = summaries.get_mut(idx) else {
                structure_mismatch = true;
                continue;
            };
            if summary.slot_id != slot.slot_id {
                structure_mismatch = true;
                continue;
            }
            summary.native_ui_open = now_open;
            let is_inspected = inspected_slot == Some(slot.slot_id);
            if polled || (periodic_sync && now_open && is_inspected) {
                for (param_id, val) in &mut summary.param_values {
                    if let Some(v) = slot.instance.get_param(*param_id) {
                        *val = v;
                    }
                }
            }
        }

        if structure_mismatch {
            *summaries = self.summaries();
        }
        any_open
    }

    /// Refresh parameter values in place for a single slot summary (e.g. when
    /// switching the inspected slot in the sidebar).
    pub fn sync_slot_params(&self, summaries: &mut [PluginSlotSummary], slot_id: u64) {
        let Some(slot) = self.slots.iter().find(|s| s.slot_id == slot_id) else {
            return;
        };
        let Some(summary) = summaries.iter_mut().find(|s| s.slot_id == slot_id) else {
            return;
        };
        summary.native_ui_open = slot.instance.is_native_ui_open();
        for (param_id, val) in &mut summary.param_values {
            if let Some(v) = slot.instance.get_param(*param_id) {
                *val = v;
            }
        }
    }

    pub fn set_bypassed(&mut self, slot_id: u64, bypassed: bool) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.slot_id == slot_id) {
            slot.bypassed = bypassed;
            if bypassed {
                slot.instance.reset();
            }
        }
    }

    pub fn toggle_bypass(&mut self, slot_id: u64) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.slot_id == slot_id) {
            slot.bypassed = !slot.bypassed;
            if slot.bypassed {
                slot.instance.reset();
            }
        }
    }

    pub fn set_param(&mut self, slot_id: u64, param_id: u32, value: f32) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.slot_id == slot_id) {
            slot.instance.set_param(param_id, value);
        }
    }

    pub fn summaries(&self) -> Vec<PluginSlotSummary> {
        self.slots
            .iter()
            .map(|slot| {
                let params = slot.instance.params().to_vec();
                let param_values = params
                    .iter()
                    .map(|p| {
                        let v = slot.instance.get_param(p.id).unwrap_or(p.default);
                        (p.id, v)
                    })
                    .collect();
                PluginSlotSummary {
                    slot_id: slot.slot_id,
                    target: slot.target.clone(),
                    descriptor: slot.instance.descriptor().clone(),
                    bypassed: slot.bypassed,
                    has_native_ui: slot.instance.has_native_ui(),
                    native_ui_open: slot.instance.is_native_ui_open(),
                    params,
                    param_values,
                }
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[doc(hidden)]
    pub fn push_test_instance(
        &mut self,
        target: SlotTarget,
        instance: Box<dyn PluginInstance>,
    ) -> u64 {
        let slot_id = self.next_slot_id;
        self.next_slot_id += 1;
        self.slots.push(HostedSlot {
            slot_id,
            target,
            bypassed: false,
            instance,
        });
        slot_id
    }

    pub fn to_rack_file(&self) -> rack_file::RackFile {
        let entries = self
            .slots
            .iter()
            .map(|slot| {
                let mut params = BTreeMap::new();
                for p in slot.instance.params() {
                    if let Some(v) = slot.instance.get_param(p.id) {
                        if (v - p.default).abs() > 1e-5 {
                            params.insert(p.id, v);
                        }
                    }
                }
                let state_b64 = slot
                    .instance
                    .save_state()
                    .ok()
                    .filter(|bytes| !bytes.is_empty())
                    .map(|bytes| rack_file::base64_encode(&bytes));
                rack_file::RackSlotRecord {
                    target: slot.target.clone(),
                    plugin_id: slot.instance.descriptor().id.clone(),
                    plugin_name: slot.instance.descriptor().name.clone(),
                    format: slot.instance.descriptor().format,
                    bypassed: slot.bypassed,
                    params,
                    state_b64,
                    ..rack_file::RackSlotRecord::default_extras()
                }
            })
            .collect();
        rack_file::RackFile {
            version: 1,
            slots: entries,
        }
    }

    /// Restore slots from a saved `RackFile` using `catalog` of installed plugins.
    /// Returns any non-fatal warnings (e.g. missing plugins on this machine).
    pub fn load_rack_file(
        &mut self,
        file: &rack_file::RackFile,
        catalog: &[PluginDescriptor],
    ) -> Vec<String> {
        self.clear();
        let mut warnings = Vec::new();
        for rec in &file.slots {
            let Some(desc) = catalog.iter().find(|d| d.id == rec.plugin_id) else {
                warnings.push(format!(
                    "Plugin not installed: {} ({})",
                    rec.plugin_name, rec.plugin_id
                ));
                continue;
            };
            match self.add_slot(rec.target.clone(), desc) {
                Ok(slot_id) => {
                    if let Some(slot) = self.slots.iter_mut().find(|s| s.slot_id == slot_id) {
                        slot.bypassed = rec.bypassed;
                        if let Ok(Some(bytes)) = resolve_slot_state_bytes(rec, None) {
                            let _ = slot.instance.load_state(&bytes);
                        }
                        for (&pid, &val) in &rec.params {
                            slot.instance.set_param(pid, val);
                        }
                        warnings.extend(apply_named_params(&mut *slot.instance, &rec.named_params));
                    }
                }
                Err(err) => warnings.push(format!("Failed to load {}: {err}", rec.plugin_name)),
            }
        }
        warnings
    }

    /// Render a short stereo preview clip from an active hosted AU/CLAP/VST3
    /// instrument mounted on `node_id` (passing through any active node inserts).
    /// Returns `None` if no active external instrument is hosted on `node_id`.
    pub fn render_instrument_preview(
        &mut self,
        node_id: &str,
        midi: u8,
        velocity: f32,
        hold_frames: usize,
        total_frames: usize,
    ) -> Option<(u32, Vec<[f64; 2]>)> {
        let inst_idx = self.slots.iter().position(|s| {
            !s.bypassed && matches!(&s.target, SlotTarget::TrackInstrument(id) if id == node_id)
        })?;
        let sr = self.sample_rate.max(8_000.0);
        let block = self.max_block_frames.clamp(64, 512);
        let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0);
        let hold = hold_frames.min(total_frames.saturating_sub(1));

        self.slots[inst_idx].instance.reset();
        let mut out = Vec::with_capacity(total_frames);
        let mut scratch = vec![0.0_f64; block * 2];
        let mut frame_cursor = 0usize;
        let mut silent_tail = 0usize;

        while frame_cursor < total_frames {
            let n = block.min(total_frames - frame_cursor);
            let slice = &mut scratch[..n * 2];
            slice.fill(0.0);

            let mut evs = Vec::new();
            if frame_cursor == 0 {
                evs.push(HostNoteEvent {
                    frame_offset: 0,
                    is_note_on: true,
                    midi_note: midi,
                    velocity: velocity.clamp(0.05, 1.0),
                    pitch_hz,
                });
            }
            if hold >= frame_cursor && hold < frame_cursor + n {
                evs.push(HostNoteEvent {
                    frame_offset: hold - frame_cursor,
                    is_note_on: false,
                    midi_note: midi,
                    velocity: 0.0,
                    pitch_hz,
                });
            }

            let ctx = HostBlockContext {
                start_frame: frame_cursor as u64,
                frames: n,
                sample_rate_hz: sr,
                tempo_bpm: 120.0,
            };
            self.slots[inst_idx]
                .instance
                .process_instrument(ctx, &evs, 2, slice);
            for slot in &mut self.slots {
                if !slot.bypassed
                    && matches!(&slot.target, SlotTarget::NodeInsert(id) if id == node_id)
                {
                    slot.instance.process_effect(ctx, 2, slice);
                }
            }

            let mut block_peak = 0.0_f64;
            for f in 0..n {
                let l = slice[f * 2];
                let r = slice[f * 2 + 1];
                let l = if l.is_finite() { l } else { 0.0 };
                let r = if r.is_finite() { r } else { 0.0 };
                block_peak = block_peak.max(l.abs()).max(r.abs());
                out.push([l, r]);
            }
            frame_cursor += n;

            if frame_cursor > hold + (sr as usize / 10) {
                if block_peak < 1e-4 {
                    silent_tail += n;
                    if silent_tail >= (sr as usize / 12) {
                        break;
                    }
                } else {
                    silent_tail = 0;
                }
            }
        }
        self.slots[inst_idx].instance.reset();
        Some((sr.round() as u32, out))
    }
}

impl HostProcessor for HostRack {
    fn has_any_active(&self) -> bool {
        self.slots.iter().any(|s| !s.bypassed)
    }

    fn has_instrument_override(&self, node_id: &str) -> bool {
        self.slots.iter().any(|s| {
            !s.bypassed && matches!(&s.target, SlotTarget::TrackInstrument(id) if id == node_id)
        })
    }

    fn has_node_insert(&self, node_id: &str) -> bool {
        self.slots.iter().any(|s| {
            !s.bypassed && matches!(&s.target, SlotTarget::NodeInsert(id) if id == node_id)
        })
    }

    fn has_master_insert(&self) -> bool {
        self.slots
            .iter()
            .any(|s| !s.bypassed && matches!(s.target, SlotTarget::MasterInsert))
    }

    fn process_instrument(
        &mut self,
        node_id: &str,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        channels: usize,
        out: &mut [f64],
    ) {
        if let Some(slot) = self.slots.iter_mut().find(|s| {
            !s.bypassed && matches!(&s.target, SlotTarget::TrackInstrument(id) if id == node_id)
        }) {
            slot.instance.process_instrument(ctx, events, channels, out);
        }
    }

    fn process_node_insert(
        &mut self,
        node_id: &str,
        ctx: HostBlockContext,
        channels: usize,
        io: &mut [f64],
    ) {
        for slot in &mut self.slots {
            if !slot.bypassed && matches!(&slot.target, SlotTarget::NodeInsert(id) if id == node_id)
            {
                slot.instance.process_effect(ctx, channels, io);
            }
        }
    }

    fn process_master_insert(&mut self, ctx: HostBlockContext, channels: usize, io: &mut [f64]) {
        for slot in &mut self.slots {
            if !slot.bypassed && matches!(slot.target, SlotTarget::MasterInsert) {
                slot.instance.process_effect(ctx, channels, io);
            }
        }
    }

    fn reset(&mut self, sample_rate_hz: f64, max_block_frames: usize) {
        self.set_format(sample_rate_hz, max_block_frames);
        for slot in &mut self.slots {
            slot.instance.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockPlugin {
        desc: PluginDescriptor,
        params: Vec<PluginParamDescriptor>,
        gain: f32,
        ui_open: bool,
        resets: usize,
    }

    impl MockPlugin {
        fn new(id: &str, kind: PluginKind, gain: f32) -> Self {
            Self {
                desc: PluginDescriptor {
                    id: id.into(),
                    name: id.into(),
                    vendor: "Mock".into(),
                    format: PluginFormat::Clap,
                    kind,
                    path: None,
                },
                params: vec![PluginParamDescriptor {
                    id: 1,
                    name: "Gain".into(),
                    unit_label: "".into(),
                    min: 0.0,
                    max: 2.0,
                    default: 1.0,
                    logarithmic: false,
                }],
                gain,
                ui_open: false,
                resets: 0,
            }
        }
    }

    impl PluginInstance for MockPlugin {
        fn descriptor(&self) -> &PluginDescriptor {
            &self.desc
        }
        fn activate(&mut self, _sample_rate: f64, _max_block_frames: usize) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {
            self.resets += 1;
        }
        fn params(&self) -> &[PluginParamDescriptor] {
            &self.params
        }
        fn get_param(&self, param_id: u32) -> Option<f32> {
            (param_id == 1).then_some(self.gain)
        }
        fn set_param(&mut self, param_id: u32, value: f32) {
            if param_id == 1 {
                self.gain = value;
            }
        }
        fn process_instrument(
            &mut self,
            _ctx: HostBlockContext,
            events: &[HostNoteEvent],
            _channels: usize,
            out: &mut [f64],
        ) {
            let level = if events.is_empty() { 0.25 } else { 0.5 } * self.gain as f64;
            for sample in out.iter_mut() {
                *sample = level;
            }
        }
        fn process_effect(&mut self, _ctx: HostBlockContext, _channels: usize, io: &mut [f64]) {
            for sample in io.iter_mut() {
                *sample *= self.gain as f64;
            }
        }
        fn save_state(&self) -> Result<Vec<u8>, String> {
            Ok(self.gain.to_le_bytes().to_vec())
        }
        fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
            if bytes.len() == 4 {
                self.gain = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
            Ok(())
        }
        fn has_native_ui(&self) -> bool {
            true
        }
        fn is_native_ui_open(&self) -> bool {
            self.ui_open
        }
        fn open_native_ui(&mut self, _title: &str) -> Result<(), String> {
            self.ui_open = true;
            Ok(())
        }
        fn close_native_ui(&mut self) {
            self.ui_open = false;
        }
    }

    #[test]
    fn param_descriptor_maps_linear_and_logarithmic_sliders() {
        let lin = PluginParamDescriptor {
            id: 0,
            name: "Mix".into(),
            unit_label: "%".into(),
            min: 0.0,
            max: 100.0,
            default: 50.0,
            logarithmic: false,
        };
        assert!((lin.to_slider_pos(50.0) - 0.5).abs() < 1e-6);
        assert!((lin.value_at_slider_pos(0.25) - 25.0).abs() < 1e-5);
        assert_eq!(lin.format_value(50.0), "50.0 %");

        let log = PluginParamDescriptor {
            id: 1,
            name: "Cutoff".into(),
            unit_label: "Hz".into(),
            min: 20.0,
            max: 20_000.0,
            default: 1_000.0,
            logarithmic: true,
        };
        let pos = log.to_slider_pos(200.0);
        let roundtrip = log.value_at_slider_pos(pos);
        assert!((roundtrip - 200.0).abs() < 1e-3);
        // Out-of-bounds values clamp cleanly.
        assert_eq!(log.to_slider_pos(1.0), 0.0);
        assert_eq!(log.to_slider_pos(50_000.0), 1.0);
    }

    #[test]
    fn host_rack_routes_audio_bypass_params_and_serializes_rack_file() {
        let mut rack = HostRack::new(48_000.0, 512);
        assert!(rack.is_empty());
        assert!(!rack.has_any_active());

        rack.slots.push(HostedSlot {
            slot_id: 1,
            target: SlotTarget::TrackInstrument("piano".into()),
            bypassed: false,
            instance: Box::new(MockPlugin::new("mock.inst", PluginKind::Instrument, 1.0)),
        });
        rack.slots.push(HostedSlot {
            slot_id: 2,
            target: SlotTarget::NodeInsert("piano".into()),
            bypassed: false,
            instance: Box::new(MockPlugin::new("mock.fx", PluginKind::Effect, 0.5)),
        });
        rack.slots.push(HostedSlot {
            slot_id: 3,
            target: SlotTarget::MasterInsert,
            bypassed: false,
            instance: Box::new(MockPlugin::new("mock.master", PluginKind::Effect, 2.0)),
        });
        rack.next_slot_id = 4;

        assert!(rack.has_any_active());
        assert!(rack.has_instrument_override("piano"));
        assert!(rack.has_node_insert("piano"));
        assert!(rack.has_master_insert());

        let ctx = HostBlockContext {
            start_frame: 0,
            frames: 4,
            sample_rate_hz: 48_000.0,
            tempo_bpm: 120.0,
        };
        let mut buf = [0.0f64; 8];
        rack.process_instrument("piano", ctx, &[], 2, &mut buf);
        assert!((buf[0] - 0.25).abs() < 1e-9);

        rack.process_node_insert("piano", ctx, 2, &mut buf);
        assert!((buf[0] - 0.125).abs() < 1e-9);

        rack.process_master_insert(ctx, 2, &mut buf);
        assert!((buf[0] - 0.25).abs() < 1e-9);

        // Bypass skips effect processing and updates active flags.
        rack.set_bypassed(2, true);
        assert!(!rack.has_node_insert("piano"));
        rack.set_param(3, 1, 1.5);
        assert!(rack.toggle_native_ui(3).expect("open ui"));
        assert!(rack
            .summaries()
            .iter()
            .any(|s| s.slot_id == 3 && s.native_ui_open));

        let saved = rack.to_rack_file();
        assert_eq!(saved.version, 1);
        assert_eq!(saved.slots.len(), 3);
        assert!(saved.slots[1].bypassed);
        assert_eq!(saved.slots[2].params.get(&1), Some(&1.5));
        assert!(saved.slots[2].state_b64.is_some());

        assert!(rack.remove_slot(2));
        assert!(!rack.remove_slot(999));
        rack.clear();
        assert!(rack.is_empty());
    }

    #[test]
    fn host_rack_renders_instrument_preview_through_node_inserts() {
        let mut rack = HostRack::new(48_000.0, 256);
        assert!(rack
            .render_instrument_preview("piano", 60, 0.8, 1_024, 2_048)
            .is_none());

        rack.slots.push(HostedSlot {
            slot_id: 1,
            target: SlotTarget::TrackInstrument("piano".into()),
            bypassed: false,
            instance: Box::new(MockPlugin::new("mock.inst", PluginKind::Instrument, 1.0)),
        });
        rack.slots.push(HostedSlot {
            slot_id: 2,
            target: SlotTarget::NodeInsert("piano".into()),
            bypassed: false,
            instance: Box::new(MockPlugin::new("mock.fx", PluginKind::Effect, 0.5)),
        });

        let (sr, samples) = rack
            .render_instrument_preview("piano", 60, 0.8, 512, 1_024)
            .expect("hosted instrument preview renders");
        assert_eq!(sr, 48_000);
        assert_eq!(samples.len(), 1_024);
        // MockPlugin outputs 0.5 on event block * 0.5 node FX gain = 0.25.
        assert!((samples[0][0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn hosts_built_maac_arranger_clap_and_vst3_bundles_if_present() {
        let bundled_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugin/target/bundled");
        let clap_bundle = bundled_dir.join("MaaC Arranger.clap");
        let vst3_bundle = bundled_dir.join("MaaC Arranger.vst3");

        if clap_bundle.exists() {
            let descs =
                clap::scan_clap_bundle(&clap_bundle).expect("scan built MaaC Arranger.clap bundle");
            assert_eq!(descs.len(), 1);
            let desc = &descs[0];
            assert_eq!(desc.name, "MaaC Arranger");
            assert_eq!(desc.kind, PluginKind::Instrument);

            let mut inst =
                instantiate_plugin(desc, 48_000.0, 512).expect("instantiate MaaC Arranger CLAP");
            assert!(inst.has_native_ui(), "CLAP must expose native egui editor");
            let param_names: Vec<&str> = inst.params().iter().map(|p| p.name.as_str()).collect();
            assert!(
                param_names.contains(&"Preview Gain"),
                "params={param_names:?}"
            );
            assert!(
                param_names.contains(&"Audio Preview"),
                "params={param_names:?}"
            );
            assert!(
                param_names.contains(&"Follow DAW Tempo"),
                "params={param_names:?}"
            );

            let mut out = vec![0.0f64; 512 * 2];
            let ctx = HostBlockContext {
                start_frame: 0,
                frames: 512,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 124.0,
            };
            inst.process_instrument(ctx, &[], 2, &mut out);
            assert!(out.iter().all(|s| s.is_finite()));

            let state = inst.save_state().expect("save CLAP state");
            assert!(!state.is_empty());
            let mut inst2 = instantiate_plugin(desc, 48_000.0, 512).expect("second CLAP instance");
            inst2.load_state(&state).expect("restore CLAP state");
            inst2.reset();
        }

        if vst3_bundle.exists() {
            let descs = vst3::descriptors_from_bundle(&vst3_bundle);
            assert_eq!(
                descs.len(),
                1,
                "expected 1 VST3 class in MaaC Arranger.vst3"
            );
            let desc = &descs[0];
            assert_eq!(desc.name, "MaaC Arranger");
            assert_eq!(desc.kind, PluginKind::Instrument);

            let mut inst =
                instantiate_plugin(desc, 48_000.0, 512).expect("instantiate MaaC Arranger VST3");
            assert!(inst.has_native_ui(), "VST3 must expose native egui editor");
            let param_names: Vec<&str> = inst.params().iter().map(|p| p.name.as_str()).collect();
            assert!(
                param_names.contains(&"Preview Gain"),
                "params={param_names:?}"
            );
            assert!(
                param_names.contains(&"Audio Preview"),
                "params={param_names:?}"
            );
            assert!(
                param_names.contains(&"Follow DAW Tempo"),
                "params={param_names:?}"
            );

            let mut out = vec![0.0f64; 512 * 2];
            let ctx = HostBlockContext {
                start_frame: 0,
                frames: 512,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 124.0,
            };
            inst.process_instrument(ctx, &[], 2, &mut out);
            assert!(out.iter().all(|s| s.is_finite()));

            let state = inst.save_state().expect("save VST3 state");
            assert!(!state.is_empty());
            let mut inst2 = instantiate_plugin(desc, 48_000.0, 512).expect("second VST3 instance");
            inst2.load_state(&state).expect("restore VST3 state");
            inst2.reset();
        }
    }

    #[test]
    fn hosts_built_maac_listen_clap_and_vst3_bundles_if_present() {
        let bundled_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugin/target/bundled");
        let clap_bundle = bundled_dir.join("MaaC Listen.clap");
        let vst3_bundle = bundled_dir.join("MaaC Listen.vst3");

        // Test signal: stereo asymmetric tones to prove 0-latency bit-identical pass-through.
        let reference_io: Vec<f64> = (0..512)
            .flat_map(|i| {
                let l = ((i as f64 * 0.07).sin() * 0.45) as f32 as f64;
                let r = ((i as f64 * 0.11).cos() * 0.35) as f32 as f64;
                [l, r]
            })
            .collect();

        if clap_bundle.exists() {
            let descs =
                clap::scan_clap_bundle(&clap_bundle).expect("scan built MaaC Listen.clap bundle");
            assert_eq!(descs.len(), 1);
            let desc = &descs[0];
            assert_eq!(desc.name, "MaaC Listen");
            assert_eq!(desc.kind, PluginKind::Effect);

            let mut inst =
                instantiate_plugin(desc, 48_000.0, 512).expect("instantiate MaaC Listen CLAP");
            assert!(inst.has_native_ui(), "CLAP must expose native egui editor");
            let param_names: Vec<&str> = inst.params().iter().map(|p| p.name.as_str()).collect();
            assert!(param_names.contains(&"Freeze"), "params={param_names:?}");

            let mut io = reference_io.clone();
            let ctx = HostBlockContext {
                start_frame: 0,
                frames: 512,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 124.0,
            };
            inst.process_effect(ctx, 2, &mut io);
            for (idx, (&got, &want)) in io.iter().zip(reference_io.iter()).enumerate() {
                assert_eq!(
                    (got as f32).to_bits(),
                    (want as f32).to_bits(),
                    "CLAP pass-through sample {idx} drifted: {got} vs {want}"
                );
            }

            let state = inst.save_state().expect("save MaaC Listen CLAP state");
            assert!(!state.is_empty());
            let mut inst2 =
                instantiate_plugin(desc, 48_000.0, 512).expect("second MaaC Listen CLAP");
            inst2
                .load_state(&state)
                .expect("restore MaaC Listen CLAP state");
            inst2.reset();
        }

        if vst3_bundle.exists() {
            let descs = vst3::descriptors_from_bundle(&vst3_bundle);
            assert_eq!(descs.len(), 1, "expected 1 VST3 class in MaaC Listen.vst3");
            let desc = &descs[0];
            assert_eq!(desc.name, "MaaC Listen");
            assert_eq!(desc.kind, PluginKind::Effect);

            let mut inst =
                instantiate_plugin(desc, 48_000.0, 512).expect("instantiate MaaC Listen VST3");
            assert!(inst.has_native_ui(), "VST3 must expose native egui editor");
            let param_names: Vec<&str> = inst.params().iter().map(|p| p.name.as_str()).collect();
            assert!(param_names.contains(&"Freeze"), "params={param_names:?}");

            let mut io = reference_io.clone();
            let ctx = HostBlockContext {
                start_frame: 0,
                frames: 512,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 124.0,
            };
            inst.process_effect(ctx, 2, &mut io);
            for (idx, (&got, &want)) in io.iter().zip(reference_io.iter()).enumerate() {
                assert_eq!(
                    (got as f32).to_bits(),
                    (want as f32).to_bits(),
                    "VST3 pass-through sample {idx} drifted: {got} vs {want}"
                );
            }

            let state = inst.save_state().expect("save MaaC Listen VST3 state");
            assert!(!state.is_empty());
            let mut inst2 =
                instantiate_plugin(desc, 48_000.0, 512).expect("second MaaC Listen VST3");
            inst2
                .load_state(&state)
                .expect("restore MaaC Listen VST3 state");
            inst2.reset();
        }
    }

    struct CountingPollPlugin {
        inner: MockPlugin,
        dirty_next_poll: bool,
        get_param_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl PluginInstance for CountingPollPlugin {
        fn descriptor(&self) -> &PluginDescriptor {
            self.inner.descriptor()
        }
        fn activate(&mut self, sr: f64, block: usize) -> Result<(), String> {
            self.inner.activate(sr, block)
        }
        fn reset(&mut self) {
            self.inner.reset();
        }
        fn params(&self) -> &[PluginParamDescriptor] {
            self.inner.params()
        }
        fn get_param(&self, param_id: u32) -> Option<f32> {
            self.get_param_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.get_param(param_id)
        }
        fn set_param(&mut self, param_id: u32, value: f32) {
            self.inner.set_param(param_id, value);
        }
        fn process_instrument(
            &mut self,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            channels: usize,
            out: &mut [f64],
        ) {
            self.inner.process_instrument(ctx, events, channels, out);
        }
        fn process_effect(&mut self, ctx: HostBlockContext, channels: usize, io: &mut [f64]) {
            self.inner.process_effect(ctx, channels, io);
        }
        fn save_state(&self) -> Result<Vec<u8>, String> {
            self.inner.save_state()
        }
        fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.inner.load_state(bytes)
        }
        fn has_native_ui(&self) -> bool {
            true
        }
        fn is_native_ui_open(&self) -> bool {
            self.inner.is_native_ui_open()
        }
        fn open_native_ui(&mut self, title: &str) -> Result<(), String> {
            self.inner.open_native_ui(title)
        }
        fn close_native_ui(&mut self) {
            self.inner.close_native_ui();
        }
        fn poll_main_thread(&mut self) -> bool {
            std::mem::take(&mut self.dirty_next_poll)
        }
    }

    #[test]
    fn poll_and_sync_summaries_avoids_polling_untouched_slots_and_respects_throttle() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_b = Arc::new(AtomicUsize::new(0));
        let mut p_a = CountingPollPlugin {
            inner: MockPlugin::new("a", PluginKind::Effect, 0.5),
            dirty_next_poll: false,
            get_param_calls: Arc::clone(&calls_a),
        };
        let p_b = CountingPollPlugin {
            inner: MockPlugin::new("b", PluginKind::Effect, 1.0),
            dirty_next_poll: false,
            get_param_calls: Arc::clone(&calls_b),
        };
        p_a.open_native_ui("A").unwrap();

        let mut rack = HostRack::new(48_000.0, 512);
        let (slot_a, replaced_a) = rack.insert_instance(SlotTarget::MasterInsert, Box::new(p_a));
        let (slot_b, replaced_b) = rack.insert_instance(SlotTarget::MasterInsert, Box::new(p_b));
        assert!(replaced_a.is_none() && replaced_b.is_none());

        let mut summaries = rack.summaries();
        calls_a.store(0, Ordering::Relaxed);
        calls_b.store(0, Ordering::Relaxed);

        // Non-periodic tick with open UI and no dirty edits: ZERO get_param queries!
        let any_open = rack.poll_and_sync_summaries(&mut summaries, Some(slot_a), false);
        assert!(any_open);
        assert_eq!(calls_a.load(Ordering::Relaxed), 0);
        assert_eq!(calls_b.load(Ordering::Relaxed), 0);

        // Periodic tick with slot_a open & inspected: queries ONLY slot_a, never untouched slot_b.
        rack.set_param(slot_a, 1, 1.25);
        let any_open = rack.poll_and_sync_summaries(&mut summaries, Some(slot_a), true);
        assert!(any_open);
        assert_eq!(calls_a.load(Ordering::Relaxed), 1);
        assert_eq!(calls_b.load(Ordering::Relaxed), 0);
        assert_eq!(summaries[0].param_values[0], (1, 1.25));

        // Selecting slot_b syncs just slot_b's params.
        rack.set_param(slot_b, 1, 0.75);
        rack.sync_slot_params(&mut summaries, slot_b);
        assert_eq!(calls_b.load(Ordering::Relaxed), 1);
        assert_eq!(summaries[1].param_values[0], (1, 0.75));
    }
}
