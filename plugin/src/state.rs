//! Persistent DAW plugin session state (`#[persist = "session-state"]`).
//!
//! Stored inside the host DAW project chunk as UTF-8 JSON so reopening a DAW
//! project restores the linked `.maac` path, embedded source backup snapshot,
//! per-track mute/solo/MIDI-channel routing, capture grid, and protected melody
//! metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use maac::articulation::{ArticulationMap, TrackArticulationBinding};
use maac_workbench::score::ScoreTrackInfo;
use nih_plug::params::persist::PersistentField;
use serde::{Deserialize, Serialize};

/// Persistent JSON slot implementing `nih_plug`'s `PersistentField<String>`.
///
/// Tracks a monotonic `host_load_gen` bumped whenever the DAW restores plugin
/// state (even *after* `initialize()`), so the background coordinator picks up
/// project restores and preset switches automatically.
#[derive(Default)]
pub struct PersistedSessionSlot {
    json: Mutex<String>,
    host_load_gen: AtomicU64,
}

impl PersistedSessionSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called by the coordinator when saving local UI/session changes back into
    /// the plugin's persistent chunk (does NOT bump `host_load_gen`).
    pub fn write_from_coordinator(&self, value: String) {
        if let Ok(mut g) = self.json.lock() {
            *g = value;
        }
    }

    pub fn read_json(&self) -> String {
        self.json.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn host_load_generation(&self) -> u64 {
        self.host_load_gen.load(Ordering::Acquire)
    }
}

impl<'a> PersistentField<'a, String> for PersistedSessionSlot {
    fn set(&self, new_value: String) {
        if let Ok(mut g) = self.json.lock() {
            *g = new_value;
        }
        self.host_load_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let guard = self
            .json
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard)
    }
}

/// Shared handle implementing `nih_plug`'s `PersistentField<String>` so both
/// `MaacArrangerParams` and `PluginCoordinator` share the same slot.
#[derive(Clone, Default)]
pub struct SharedPersistedSession(pub Arc<PersistedSessionSlot>);

impl<'a> PersistentField<'a, String> for SharedPersistedSession {
    fn set(&self, new_value: String) {
        self.0.set(new_value);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        self.0.map(f)
    }
}

fn default_capture_grid() -> i64 {
    4 // 1/16 note (4 subdivisions per quarter note)
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PluginSessionState {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entry_path: Option<PathBuf>,
    /// Embedded `.maac` source backup stored in the DAW project chunk so the
    /// project still plays even if opened on another machine where `entry_path`
    /// does not exist.
    #[serde(default)]
    pub source_snapshot: Option<String>,
    #[serde(default)]
    pub source_title: Option<String>,
    /// Per-track 0-based MIDI Out channel (`Some(0..=15)` = Ch 1..16, `None` = Off).
    /// Tracks absent from this map use their `ScoreTrackInfo::default_channel`.
    #[serde(default)]
    pub track_channels: BTreeMap<String, Option<u8>>,
    #[serde(default)]
    pub muted_tracks: BTreeSet<String>,
    #[serde(default)]
    pub solo_tracks: BTreeSet<String>,
    /// Protected user melody `(node_id, pattern_id)` locked against accidental AI edits.
    #[serde(default)]
    pub protected_melody: Option<(String, String)>,
    /// Subdivisions per quarter note for live MIDI capture (`4` = 1/16, `2` = 1/8, `48` = Raw).
    #[serde(default = "default_capture_grid")]
    pub capture_grid_subdiv: i64,
    #[serde(default)]
    pub selected_agent_bin: Option<String>,
    #[serde(default = "default_true")]
    pub protect_melody_on_ai: bool,
    /// Emit MIDI expression controls (CC1 Dynamics, CC11 Expression, CC74 Timbre,
    /// and 14-bit Pitch Bend) to live MIDI Out and exported `.mid` clips.
    #[serde(default = "default_true")]
    pub emit_midi_expression: bool,
    /// Per-track articulation / keyswitch map bindings keyed by MaaC node name.
    #[serde(default)]
    pub track_articulations: BTreeMap<String, TrackArticulationBinding>,
    /// Optional custom articulation maps loaded from `.maac-artic.json` and persisted
    /// inside the DAW project chunk for cross-machine portability.
    #[serde(default)]
    pub custom_articulation_maps: Vec<ArticulationMap>,
}

impl Default for PluginSessionState {
    fn default() -> Self {
        Self {
            version: 1,
            entry_path: None,
            source_snapshot: None,
            source_title: None,
            track_channels: BTreeMap::new(),
            muted_tracks: BTreeSet::new(),
            solo_tracks: BTreeSet::new(),
            protected_melody: None,
            capture_grid_subdiv: default_capture_grid(),
            selected_agent_bin: None,
            protect_melody_on_ai: true,
            emit_midi_expression: true,
            track_articulations: BTreeMap::new(),
            custom_articulation_maps: Vec::new(),
        }
    }
}

impl PluginSessionState {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(raw: &str) -> Self {
        if raw.trim().is_empty() {
            return Self::default();
        }
        serde_json::from_str(raw).unwrap_or_default()
    }

    /// Resolve the MIDI output channel for a track (`Some(0..=15)` or `None` if Off).
    pub fn channel_for_track(&self, track: &ScoreTrackInfo) -> Option<u8> {
        match self.track_channels.get(&track.name) {
            Some(explicit) => explicit.map(|ch| ch.min(15)),
            None => Some(track.default_channel.min(15)),
        }
    }

    /// True if `track_name` is audible under standard Solo > Mute precedence.
    pub fn is_track_audible(&self, track_name: &str) -> bool {
        if !self.solo_tracks.is_empty() {
            self.solo_tracks.contains(track_name)
        } else {
            !self.muted_tracks.contains(track_name)
        }
    }

    /// Compute the exact set of muted MaaC node names for `Playback::set_muted_nodes`.
    pub fn effective_muted_nodes(
        &self,
        tracks: &[ScoreTrackInfo],
    ) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        for tr in tracks {
            if !self.is_track_audible(&tr.name) {
                out.insert(tr.name.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(name: &str, ch: u8) -> ScoreTrackInfo {
        ScoreTrackInfo {
            name: name.into(),
            note_count: 8,
            hit_count: 0,
            is_drum: ch == 9,
            default_channel: ch,
        }
    }

    #[test]
    fn roundtrips_json_and_resolves_solo_mute_and_channels() {
        let mut st = PluginSessionState {
            entry_path: Some(PathBuf::from("/tmp/demo.maac")),
            source_snapshot: Some("maac 1;".into()),
            protected_melody: Some(("melody".into(), "melody_part".into())),
            ..Default::default()
        };
        st.track_channels.insert("piano".into(), Some(2));
        st.track_channels.insert("drums".into(), None);
        st.muted_tracks.insert("bass".into());

        let json = st.to_json();
        let parsed = PluginSessionState::from_json(&json);
        assert_eq!(parsed, st);

        let piano = track("piano", 0);
        let drums = track("drums", 9);
        let bass = track("bass", 1);
        assert_eq!(parsed.channel_for_track(&piano), Some(2));
        assert_eq!(parsed.channel_for_track(&drums), None);
        assert_eq!(parsed.channel_for_track(&bass), Some(1));

        let tracks = vec![piano, drums, bass];
        let muted = parsed.effective_muted_nodes(&tracks);
        assert!(muted.contains("bass"));
        assert!(!muted.contains("piano"));

        // Solo overrides mute.
        let mut solo_st = parsed;
        solo_st.solo_tracks.insert("piano".into());
        let solo_muted = solo_st.effective_muted_nodes(&tracks);
        assert!(!solo_muted.contains("piano"));
        assert!(solo_muted.contains("drums"));
        assert!(solo_muted.contains("bass"));
    }
}
