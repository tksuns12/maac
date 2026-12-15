//! Articulation & Keyswitch maps for driving external DAW sample libraries
//! (Spitfire BBC Symphony Orchestra Discover, UACC CC32, Kontakt/VSL/CSS, etc.)
//! from plain-text `.maac` scores.
//!
//! Shared by both `maac export-midi` (offline Format 1 `.mid` export) and
//! `MaaC Arranger` (live sample-accurate DAW MIDI Out and clip drag-and-drop).
//! Strictly offline, zero external dependencies beyond `serde`/`serde_json`,
//! and zero changes to MaaC's deterministic DSP renderer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::syntax::{parse, Object, ValueKind};

pub const ARTICULATION_MAP_SCHEMA: &str = "maac.articulation-map/1";
pub const CC_UACC: u8 = 32;

const DEFAULT_KS_VELOCITY: u8 = 64;
const DEFAULT_LEAD_Q: f64 = 1.0 / 32.0;
const DEFAULT_HOLD_Q: f64 = 1.0 / 16.0;

fn default_ks_velocity() -> u8 {
    DEFAULT_KS_VELOCITY
}

fn default_lead_q() -> f64 {
    DEFAULT_LEAD_Q
}

fn default_hold_q() -> f64 {
    DEFAULT_HOLD_Q
}

fn default_schema() -> String {
    ARTICULATION_MAP_SCHEMA.to_owned()
}

/// One MIDI trigger sent to switch an external sample library's articulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ArticulationTrigger {
    /// Momentary MIDI keyswitch note (`0..=127`, velocity `1..=127`).
    Keyswitch {
        note: u8,
        #[serde(default = "default_ks_velocity")]
        velocity: u8,
    },
    /// MIDI Control Change switch (e.g. Spitfire UACC `cc = 32`).
    Cc { cc: u8, value: u8 },
}

/// One named articulation technique inside an [`ArticulationMap`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArticulationEntry {
    /// Canonical lowercase name (e.g. `"long"`, `"spiccato"`, `"pizzicato"`, `"tremolo"`).
    pub name: String,
    /// Additional whole-token aliases matched against `.maac` labels/IDs
    /// (e.g. `["spicc", "stacc", "short"]`).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Ordered MIDI triggers emitted when activating this articulation.
    pub triggers: Vec<ArticulationTrigger>,
}

/// Complete keyswitch / CC articulation map for one instrument family or library patch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArticulationMap {
    pub id: String,
    pub label: String,
    pub default_articulation: String,
    /// Optional duration threshold in quarter notes: unslurred notes with
    /// `dur_q <= short_threshold_q` automatically switch to `short_articulation`
    /// when no explicit cue matches.
    #[serde(default)]
    pub short_threshold_q: Option<f64>,
    #[serde(default)]
    pub short_articulation: Option<String>,
    #[serde(default)]
    pub slur_articulation: Option<String>,
    /// Lead time before the target musical note (in quarter notes, clamped at `>= 0.0`).
    #[serde(default = "default_lead_q")]
    pub lead_q: f64,
    /// Momentary keyswitch hold duration (in quarter notes).
    #[serde(default = "default_hold_q")]
    pub hold_q: f64,
    pub articulations: Vec<ArticulationEntry>,
}

impl ArticulationMap {
    pub fn find_entry(&self, name_or_alias: &str) -> Option<&ArticulationEntry> {
        let needle = name_or_alias.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.articulations.iter().find(|entry| {
            entry.name.eq_ignore_ascii_case(&needle)
                || entry
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(&needle))
        })
    }

    pub fn default_entry(&self) -> Option<&ArticulationEntry> {
        self.find_entry(&self.default_articulation)
            .or_else(|| self.articulations.first())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("articulation map `id` must not be empty".into());
        }
        if self.articulations.is_empty() {
            return Err(format!(
                "articulation map `{}` must define at least one articulation",
                self.id
            ));
        }
        if self.find_entry(&self.default_articulation).is_none() {
            return Err(format!(
                "articulation map `{}` default_articulation `{}` does not exist",
                self.id, self.default_articulation
            ));
        }
        for entry in &self.articulations {
            if entry.name.trim().is_empty() {
                return Err(format!(
                    "articulation map `{}` contains an entry with empty name",
                    self.id
                ));
            }
            if entry.triggers.is_empty() {
                return Err(format!(
                    "articulation `{}` in map `{}` has no MIDI triggers",
                    entry.name, self.id
                ));
            }
            for trigger in &entry.triggers {
                match *trigger {
                    ArticulationTrigger::Keyswitch { note, velocity } => {
                        if note > 127 {
                            return Err(format!(
                                "keyswitch note {note} out of MIDI range 0..=127 in `{}`",
                                self.id
                            ));
                        }
                        if velocity == 0 || velocity > 127 {
                            return Err(format!(
                                "keyswitch velocity {velocity} out of MIDI range 1..=127 in `{}`",
                                self.id
                            ));
                        }
                    }
                    ArticulationTrigger::Cc { cc, value } => {
                        if cc > 127 || value > 127 {
                            return Err(format!(
                                "CC ({cc}, {value}) out of MIDI range 0..=127 in `{}`",
                                self.id
                            ));
                        }
                    }
                }
            }
        }
        if !self.lead_q.is_finite() || self.lead_q < 0.0 || self.lead_q > 2.0 {
            return Err(format!(
                "articulation map `{}` lead_q must be in 0.0..=2.0",
                self.id
            ));
        }
        if !self.hold_q.is_finite() || self.hold_q <= 0.0 || self.hold_q > 4.0 {
            return Err(format!(
                "articulation map `{}` hold_q must be in (0.0, 4.0]",
                self.id
            ));
        }
        Ok(())
    }

    /// Match the first whole token in `text` (split on non-alphanumeric separators)
    /// against this map's articulation names and aliases.
    pub fn match_text(&self, text: &str) -> Option<&ArticulationEntry> {
        // Explicit `art:<name>` or `ks:<name>` tag takes top priority inside free-form labels.
        for raw_chunk in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
            let trimmed = raw_chunk.trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')'));
            let lower = trimmed.to_ascii_lowercase();
            if let Some(rest) = lower
                .strip_prefix("art:")
                .or_else(|| lower.strip_prefix("artic:"))
                .or_else(|| lower.strip_prefix("ks:"))
            {
                if let Some(entry) = self.find_entry(rest) {
                    return Some(entry);
                }
            }
        }
        for token in text.split(|c: char| !c.is_ascii_alphanumeric()) {
            if token.is_empty() {
                continue;
            }
            if let Some(entry) = self.find_entry(token) {
                return Some(entry);
            }
        }
        None
    }
}

/// Per-track binding persisted in `MaaC Arranger` state and passed to MIDI export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackArticulationBinding {
    /// Built-in preset ID (e.g. `"bbcso_strings"`) or custom map ID.
    pub map_id: String,
    /// `None` = Auto (labels / naming tokens / slur & short-note heuristics);
    /// `Some(name)` = pin entire track to one technique (e.g. `"spiccato"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_articulation: Option<String>,
}

impl TrackArticulationBinding {
    pub fn auto(map_id: impl Into<String>) -> Self {
        Self {
            map_id: map_id.into(),
            fixed_articulation: None,
        }
    }

    pub fn fixed(map_id: impl Into<String>, articulation: impl Into<String>) -> Self {
        Self {
            map_id: map_id.into(),
            fixed_articulation: Some(articulation.into()),
        }
    }

    /// Parse a CLI spec `"MAP_ID"` or `"MAP_ID:ARTICULATION"`.
    pub fn parse_spec(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("articulation spec must not be empty".into());
        }
        if let Some((map_id, artic)) = trimmed.split_once(':') {
            let map_id = map_id.trim();
            let artic = artic.trim();
            if map_id.is_empty() {
                return Err(format!("missing articulation map ID in `{spec}`"));
            }
            if artic.is_empty() || artic.eq_ignore_ascii_case("auto") {
                Ok(Self::auto(map_id))
            } else {
                Ok(Self::fixed(map_id, artic.to_ascii_lowercase()))
            }
        } else {
            Ok(Self::auto(trimmed))
        }
    }
}

/// JSON file format (`*.maac-artic.json`) for custom maps and per-track bindings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArticulationMapFile {
    #[serde(default = "default_schema")]
    pub schema: String,
    #[serde(default)]
    pub maps: Vec<ArticulationMap>,
    #[serde(default)]
    pub tracks: BTreeMap<String, TrackArticulationFileSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackArticulationFileSpec {
    pub map: String,
    /// `"auto"` (default) or `"fixed"`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Required when `mode == "fixed"`, or shorthand fixed override even without `mode`.
    #[serde(default)]
    pub articulation: Option<String>,
}

impl TrackArticulationFileSpec {
    pub fn to_binding(&self) -> TrackArticulationBinding {
        let is_auto = self
            .mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("auto"));
        let fixed = if is_auto {
            None
        } else {
            self.articulation
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                .map(|s| s.to_ascii_lowercase())
        };
        TrackArticulationBinding {
            map_id: self.map.trim().to_owned(),
            fixed_articulation: fixed,
        }
    }
}

impl ArticulationMapFile {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(raw)
            .map_err(|err| format!("invalid articulation map JSON: {err}"))?;
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("failed to read articulation map {}: {err}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.schema.is_empty() && self.schema != ARTICULATION_MAP_SCHEMA {
            return Err(format!(
                "unsupported articulation map schema `{}` (expected `{ARTICULATION_MAP_SCHEMA}`)",
                self.schema
            ));
        }
        for map in &self.maps {
            map.validate()?;
        }
        for (track, spec) in &self.tracks {
            let binding = spec.to_binding();
            let Some(map) = find_articulation_map(&binding.map_id, &self.maps) else {
                return Err(format!(
                    "track `{track}` references unknown articulation map `{}`",
                    binding.map_id
                ));
            };
            if let Some(fixed) = &binding.fixed_articulation {
                if map.find_entry(fixed).is_none() {
                    return Err(format!(
                        "track `{track}` references unknown articulation `{fixed}` in map `{}`",
                        map.id
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn track_bindings(&self) -> BTreeMap<String, TrackArticulationBinding> {
        self.tracks
            .iter()
            .map(|(k, v)| (k.clone(), v.to_binding()))
            .collect()
    }
}

/// Look for an optional `<song>.maac-artic.json` sidecar next to `<song>.maac`.
pub fn sidecar_articulation_path(entry_path: &Path) -> Option<PathBuf> {
    let stem = entry_path.file_stem()?.to_str()?;
    let parent = entry_path.parent()?;
    let candidate = parent.join(format!("{stem}.maac-artic.json"));
    candidate.is_file().then_some(candidate)
}

/// Built-in orchestral articulation presets verified against real sample libraries.
pub fn builtin_articulation_maps() -> Vec<ArticulationMap> {
    vec![
        // Spitfire BBC Symphony Orchestra Discover — Strings (Violins 1/2, Violas, Celli, Basses)
        // Verified directly from Spitfire NKS presets (`t_keyswitch` 0..=3).
        ArticulationMap {
            id: "bbcso_strings".into(),
            label: "BBCSO Strings".into(),
            default_articulation: "long".into(),
            short_threshold_q: Some(0.5),
            short_articulation: Some("spiccato".into()),
            slur_articulation: Some("long".into()),
            lead_q: DEFAULT_LEAD_Q,
            hold_q: DEFAULT_HOLD_Q,
            articulations: vec![
                ArticulationEntry {
                    name: "long".into(),
                    aliases: vec![
                        "sustain".into(),
                        "sus".into(),
                        "arco".into(),
                        "legato".into(),
                        "leg".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 0,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "spiccato".into(),
                    aliases: vec![
                        "spicc".into(),
                        "staccato".into(),
                        "stacc".into(),
                        "staccatissimo".into(),
                        "short".into(),
                        "detache".into(),
                        "marcato".into(),
                        "marc".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 1,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "pizzicato".into(),
                    aliases: vec!["pizz".into(), "pluck".into(), "plucked".into()],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 2,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "tremolo".into(),
                    aliases: vec!["trem".into(), "trill".into()],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 3,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
            ],
        },
        // Spitfire BBC Symphony Orchestra Discover — Woodwinds & Brass (`t_keyswitch` 0..=1).
        ArticulationMap {
            id: "bbcso_winds".into(),
            label: "BBCSO Winds/Brass".into(),
            default_articulation: "long".into(),
            short_threshold_q: Some(0.5),
            short_articulation: Some("staccatissimo".into()),
            slur_articulation: Some("long".into()),
            lead_q: DEFAULT_LEAD_Q,
            hold_q: DEFAULT_HOLD_Q,
            articulations: vec![
                ArticulationEntry {
                    name: "long".into(),
                    aliases: vec![
                        "sustain".into(),
                        "sus".into(),
                        "legato".into(),
                        "leg".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 0,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "staccatissimo".into(),
                    aliases: vec![
                        "stacc".into(),
                        "staccato".into(),
                        "spicc".into(),
                        "spiccato".into(),
                        "short".into(),
                        "marcato".into(),
                        "marc".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 1,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
            ],
        },
        // Spitfire / Orchestral Tools Universal Articulation Control Change (UACC CC32) — Strings.
        ArticulationMap {
            id: "uacc_strings".into(),
            label: "UACC Strings (CC32)".into(),
            default_articulation: "long".into(),
            short_threshold_q: Some(0.5),
            short_articulation: Some("spiccato".into()),
            slur_articulation: Some("legato".into()),
            lead_q: DEFAULT_LEAD_Q,
            hold_q: DEFAULT_HOLD_Q,
            articulations: vec![
                ArticulationEntry {
                    name: "long".into(),
                    aliases: vec!["sustain".into(), "sus".into(), "arco".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 1,
                    }],
                },
                ArticulationEntry {
                    name: "legato".into(),
                    aliases: vec!["leg".into(), "slur".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 20,
                    }],
                },
                ArticulationEntry {
                    name: "spiccato".into(),
                    aliases: vec!["spicc".into(), "short".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 42,
                    }],
                },
                ArticulationEntry {
                    name: "staccato".into(),
                    aliases: vec!["stacc".into(), "staccatissimo".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 40,
                    }],
                },
                ArticulationEntry {
                    name: "pizzicato".into(),
                    aliases: vec!["pizz".into(), "pluck".into(), "plucked".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 56,
                    }],
                },
                ArticulationEntry {
                    name: "tremolo".into(),
                    aliases: vec!["trem".into(), "trill".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 11,
                    }],
                },
                ArticulationEntry {
                    name: "marcato".into(),
                    aliases: vec!["marc".into(), "sfz".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 52,
                    }],
                },
            ],
        },
        // Spitfire / Orchestral Tools UACC CC32 — Woodwinds & Brass.
        ArticulationMap {
            id: "uacc_winds".into(),
            label: "UACC Winds (CC32)".into(),
            default_articulation: "long".into(),
            short_threshold_q: Some(0.5),
            short_articulation: Some("staccato".into()),
            slur_articulation: Some("legato".into()),
            lead_q: DEFAULT_LEAD_Q,
            hold_q: DEFAULT_HOLD_Q,
            articulations: vec![
                ArticulationEntry {
                    name: "long".into(),
                    aliases: vec!["sustain".into(), "sus".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 1,
                    }],
                },
                ArticulationEntry {
                    name: "legato".into(),
                    aliases: vec!["leg".into(), "slur".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 20,
                    }],
                },
                ArticulationEntry {
                    name: "staccato".into(),
                    aliases: vec![
                        "stacc".into(),
                        "staccatissimo".into(),
                        "spicc".into(),
                        "spiccato".into(),
                        "short".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 40,
                    }],
                },
                ArticulationEntry {
                    name: "marcato".into(),
                    aliases: vec!["marc".into(), "sfz".into()],
                    triggers: vec![ArticulationTrigger::Cc {
                        cc: CC_UACC,
                        value: 52,
                    }],
                },
            ],
        },
        // General Kontakt / Cinematic Studio / LASS orchestral strings (MIDI 24..=28, C1..E1 in C4=60).
        ArticulationMap {
            id: "general_strings".into(),
            label: "General Strings (C1-E1)".into(),
            default_articulation: "long".into(),
            short_threshold_q: Some(0.5),
            short_articulation: Some("spiccato".into()),
            slur_articulation: Some("long".into()),
            lead_q: DEFAULT_LEAD_Q,
            hold_q: DEFAULT_HOLD_Q,
            articulations: vec![
                ArticulationEntry {
                    name: "long".into(),
                    aliases: vec![
                        "sustain".into(),
                        "sus".into(),
                        "arco".into(),
                        "legato".into(),
                        "leg".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 24,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "spiccato".into(),
                    aliases: vec![
                        "spicc".into(),
                        "staccato".into(),
                        "stacc".into(),
                        "short".into(),
                    ],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 25,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "pizzicato".into(),
                    aliases: vec!["pizz".into(), "pluck".into(), "plucked".into()],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 26,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "tremolo".into(),
                    aliases: vec!["trem".into(), "trill".into()],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 27,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
                ArticulationEntry {
                    name: "marcato".into(),
                    aliases: vec!["marc".into(), "sfz".into()],
                    triggers: vec![ArticulationTrigger::Keyswitch {
                        note: 28,
                        velocity: DEFAULT_KS_VELOCITY,
                    }],
                },
            ],
        },
    ]
}

/// Find an articulation map by ID, preferring custom maps over built-in presets.
pub fn find_articulation_map(id: &str, custom_maps: &[ArticulationMap]) -> Option<ArticulationMap> {
    let needle = id.trim();
    if let Some(custom) = custom_maps
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(needle))
    {
        return Some(custom.clone());
    }
    builtin_articulation_maps()
        .into_iter()
        .find(|m| m.id.eq_ignore_ascii_case(needle))
}

/// All available maps (built-in presets + custom maps overriding matching IDs).
pub fn all_articulation_maps(custom_maps: &[ArticulationMap]) -> Vec<ArticulationMap> {
    let mut out = builtin_articulation_maps();
    for custom in custom_maps {
        if let Some(existing) = out
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(&custom.id))
        {
            *existing = custom.clone();
        } else {
            out.push(custom.clone());
        }
    }
    out
}

/// Optional authored `label = "..."` and `articulation = "..."` strings indexed
/// from a `.maac` source document so composers/AI can annotate notes, chords,
/// patterns, placements, or `use` blocks (e.g. `articulation = "spiccato"` or
/// `label = "pizz"`) to drive both built-in articulations and external keyswitches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceLabelIndex {
    /// Object path (e.g. `["vln_pat", "n1"]` or `["vln_pat"]` or `["place_pizz"]`) -> label.
    labels: BTreeMap<Vec<String>, String>,
    /// Object path (`[place_id]` or `[pattern_id, use_id]`) -> authored `articulation = "..."`.
    articulations: BTreeMap<Vec<String>, String>,
    /// `place_id -> pattern_id` for walking nested `use` chains in note addresses.
    place_patterns: BTreeMap<String, String>,
    /// `(pattern_id, use_id) -> child_pattern_id` for nested `use` articulation inheritance.
    use_patterns: BTreeMap<(String, String), String>,
}

impl SourceLabelIndex {
    pub fn from_source(src: &str) -> Self {
        let mut index = Self::default();
        let Ok(doc) = parse(src) else {
            return index;
        };
        let mut path = Vec::new();
        for (id, obj) in &doc.objects {
            path.push(id.clone());
            collect_source_annotations(obj, &mut path, &mut index);
            path.pop();
        }
        index
    }

    pub fn get(&self, path: &[String]) -> Option<&str> {
        self.labels.get(path).map(String::as_str)
    }

    pub fn get_top(&self, id: &str) -> Option<&str> {
        self.labels.get(&vec![id.to_owned()]).map(String::as_str)
    }

    /// Resolve the innermost authored `articulation = "..."` active on a note
    /// address (`place_id/rep[/use_id/rep]*/leaf_id`).
    pub fn resolve_articulation(&self, address: &str) -> Option<&str> {
        if self.articulations.is_empty() {
            return None;
        }
        let segs: Vec<&str> = address.split('/').collect();
        let place_id = *segs.first()?;
        let mut resolved = self
            .articulations
            .get(&vec![place_id.to_owned()])
            .map(String::as_str);
        let mut cur_pat = self.place_patterns.get(place_id).map(String::as_str);
        let mut idx = 2;
        while idx + 2 < segs.len() {
            let use_id = segs[idx];
            if let Some(pat) = cur_pat {
                if let Some(art) = self
                    .articulations
                    .get(&vec![pat.to_owned(), use_id.to_owned()])
                {
                    resolved = Some(art.as_str());
                }
                cur_pat = self
                    .use_patterns
                    .get(&(pat.to_owned(), use_id.to_owned()))
                    .map(String::as_str);
            } else {
                break;
            }
            idx += 2;
        }
        resolved
    }

    pub fn is_empty(&self) -> bool {
        self.labels.is_empty() && self.articulations.is_empty()
    }
}

fn ref_single_id(obj: &Object, field_name: &str) -> Option<String> {
    let field = obj.field(field_name)?;
    if let ValueKind::Reference(r) = &field.value.kind {
        if r.path.len() == 1 && r.port.is_none() {
            return Some(r.path[0].clone());
        }
    }
    None
}

fn collect_source_annotations(obj: &Object, path: &mut Vec<String>, out: &mut SourceLabelIndex) {
    if let Some(field) = obj.field("label") {
        if let ValueKind::String(label) = &field.value.kind {
            if !label.trim().is_empty() {
                out.labels.insert(path.clone(), label.clone());
            }
        }
    }
    if matches!(obj.kind.as_str(), "place" | "use") {
        if let Some(field) = obj.field("articulation") {
            if let ValueKind::String(art) = &field.value.kind {
                if !art.trim().is_empty() {
                    out.articulations.insert(path.clone(), art.clone());
                }
            }
        }
        if let Some(pat_id) = ref_single_id(obj, "pattern") {
            if obj.kind == "place" && path.len() == 1 {
                out.place_patterns.insert(obj.id.clone(), pat_id);
            } else if obj.kind == "use" && path.len() >= 2 {
                out.use_patterns
                    .insert((path[path.len() - 2].clone(), obj.id.clone()), pat_id);
            }
        }
    }
    for (child_id, child) in &obj.children {
        path.push(child_id.clone());
        collect_source_annotations(child, path, out);
        path.pop();
    }
}

/// Input note event used by [`resolve_articulation_switches`].
#[derive(Clone, Debug)]
pub struct ArticulationNoteInput<'a> {
    pub track_idx: usize,
    pub track_name: &'a str,
    pub channel: u8,
    pub start_q: f64,
    pub end_q: f64,
    pub address: &'a str,
    pub source_object: &'a str,
    pub source_path: &'a [String],
    pub is_slurred: bool,
}

/// One resolved MIDI keyswitch note or CC switch ready for live playback or SMF export.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedArticulationSwitch {
    pub track_idx: usize,
    pub channel: u8,
    pub at_q: f64,
    pub end_q: f64,
    pub articulation: String,
    pub trigger: ArticulationTrigger,
}

/// Resolve the articulation technique name for one note against a map and binding.
pub fn resolve_note_articulation<'a>(
    note: &ArticulationNoteInput<'_>,
    map: &'a ArticulationMap,
    binding: &TrackArticulationBinding,
    labels: &SourceLabelIndex,
) -> Option<&'a ArticulationEntry> {
    // 1. Fixed per-track override always wins.
    if let Some(fixed) = &binding.fixed_articulation {
        if let Some(entry) = map.find_entry(fixed) {
            return Some(entry);
        }
    }

    // 2. Explicit authored `articulation = "..."` on `place` / nested `use`.
    if let Some(art) = labels.resolve_articulation(note.address) {
        if let Some(entry) = map.find_entry(art).or_else(|| map.match_text(art)) {
            return Some(entry);
        }
    }

    // 3. Explicit authored `label = "..."` on note/chord -> enclosing pattern(s) -> placement.
    if !labels.is_empty() {
        // Walk from most-specific leaf path up to the root pattern object.
        if !note.source_path.is_empty() {
            for len in (1..=note.source_path.len()).rev() {
                if let Some(lbl) = labels.get(&note.source_path[..len]) {
                    if let Some(entry) = map.match_text(lbl) {
                        return Some(entry);
                    }
                }
            }
        }
        if !note.source_object.is_empty() {
            if let Some(lbl) = labels.get_top(note.source_object) {
                if let Some(entry) = map.match_text(lbl) {
                    return Some(entry);
                }
            }
        }
        // Check placement ID (first segment of resolved address, e.g. `place_pizz/0/n1`).
        if let Some(place_id) = note.address.split('/').next() {
            if let Some(lbl) = labels.get_top(place_id) {
                if let Some(entry) = map.match_text(lbl) {
                    return Some(entry);
                }
            }
        }
    }

    // 3. Whole-token keyword match on source path (leaf -> pattern) and address segments.
    for seg in note.source_path.iter().rev() {
        if let Some(entry) = map.match_text(seg) {
            return Some(entry);
        }
    }
    if !note.source_object.is_empty() {
        if let Some(entry) = map.match_text(note.source_object) {
            return Some(entry);
        }
    }
    for seg in note.address.split('/').rev() {
        if !seg.is_empty() && !seg.chars().all(|c| c.is_ascii_digit()) {
            if let Some(entry) = map.match_text(seg) {
                return Some(entry);
            }
        }
    }

    // 4. Track (node) label and track name tokens (e.g. `violins2_spicc`, `basses_pizz`).
    if let Some(lbl) = labels.get_top(note.track_name) {
        if let Some(entry) = map.match_text(lbl) {
            return Some(entry);
        }
    }
    if let Some(entry) = map.match_text(note.track_name) {
        return Some(entry);
    }

    // 5. Musical heuristics: slur -> legato/long; short unslurred -> spiccato/staccato.
    if note.is_slurred {
        if let Some(slur_name) = &map.slur_articulation {
            if let Some(entry) = map.find_entry(slur_name) {
                return Some(entry);
            }
        }
    } else if let Some(threshold) = map.short_threshold_q {
        let dur_q = (note.end_q - note.start_q).max(0.0);
        if dur_q <= threshold + 1e-6 {
            if let Some(short_name) = &map.short_articulation {
                if let Some(entry) = map.find_entry(short_name) {
                    return Some(entry);
                }
            }
        }
    }

    // 6. Map default.
    map.default_entry()
}

/// Resolve and deduplicate articulation switches across all notes.
///
/// Deduplication happens **per output MIDI channel (`0..16`)** in chronological
/// order, so routing multiple MaaC tracks (e.g. `violins_long` + `violins_spicc`)
/// onto a single MIDI channel cleanly switches one external instrument instance
/// whenever the active articulation changes.
pub fn resolve_articulation_switches(
    notes: &[ArticulationNoteInput<'_>],
    bindings: &BTreeMap<String, TrackArticulationBinding>,
    custom_maps: &[ArticulationMap],
    labels: &SourceLabelIndex,
) -> Vec<ResolvedArticulationSwitch> {
    if notes.is_empty() || bindings.is_empty() {
        return Vec::new();
    }

    // Pre-resolve map per bound track name.
    let mut resolved_maps: BTreeMap<&str, (&TrackArticulationBinding, ArticulationMap)> =
        BTreeMap::new();
    for (track_name, binding) in bindings {
        if let Some(map) = find_articulation_map(&binding.map_id, custom_maps) {
            resolved_maps.insert(track_name.as_str(), (binding, map));
        }
    }
    if resolved_maps.is_empty() {
        return Vec::new();
    }

    // Sort indices by (channel, start_q, longest note first, track_idx) so simultaneous
    // chord voices resolve deterministically with one switch per channel timestamp.
    let mut order: Vec<usize> = (0..notes.len())
        .filter(|&i| resolved_maps.contains_key(notes[i].track_name))
        .collect();
    order.sort_by(|&a, &b| {
        let na = &notes[a];
        let nb = &notes[b];
        na.channel
            .cmp(&nb.channel)
            .then_with(|| na.start_q.total_cmp(&nb.start_q))
            .then_with(|| (nb.end_q - nb.start_q).total_cmp(&(na.end_q - na.start_q)))
            .then_with(|| na.track_idx.cmp(&nb.track_idx))
    });

    let mut switches = Vec::new();
    let mut last_triggers_by_channel: [Option<Vec<ArticulationTrigger>>; 16] = Default::default();
    let mut last_switch_q_by_channel: [Option<f64>; 16] = [None; 16];

    for idx in order {
        let note = &notes[idx];
        let ch = usize::from(note.channel.min(15));
        let Some((binding, map)) = resolved_maps.get(note.track_name) else {
            continue;
        };
        let Some(entry) = resolve_note_articulation(note, map, binding, labels) else {
            continue;
        };
        if entry.triggers.is_empty() {
            continue;
        }
        // Skip duplicate switches if two simultaneous notes on the same channel share onset.
        if let Some(prev_q) = last_switch_q_by_channel[ch] {
            if (note.start_q - prev_q).abs() < 1e-6 {
                continue;
            }
        }
        if last_triggers_by_channel[ch].as_deref() == Some(entry.triggers.as_slice()) {
            continue;
        }

        let lead = map.lead_q.clamp(0.0, 2.0);
        let hold = map.hold_q.clamp(0.01, 4.0);
        let at_q = (note.start_q - lead).max(0.0);
        let end_q = (at_q + hold).max(at_q + 0.02);

        for &trigger in &entry.triggers {
            switches.push(ResolvedArticulationSwitch {
                track_idx: note.track_idx,
                channel: note.channel.min(15),
                at_q,
                end_q,
                articulation: entry.name.clone(),
                trigger,
            });
        }

        last_triggers_by_channel[ch] = Some(entry.triggers.clone());
        last_switch_q_by_channel[ch] = Some(note.start_q);
    }

    switches.sort_by(|a, b| {
        a.at_q
            .total_cmp(&b.at_q)
            .then_with(|| a.channel.cmp(&b.channel))
            .then_with(|| trigger_sort_key(a.trigger).cmp(&trigger_sort_key(b.trigger)))
    });
    switches
}

fn trigger_sort_key(trigger: ArticulationTrigger) -> (u8, u8, u8) {
    match trigger {
        ArticulationTrigger::Cc { cc, value } => (0, cc, value),
        ArticulationTrigger::Keyswitch { note, velocity } => (1, note, velocity),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_validate_and_match_verified_mappings() {
        let maps = builtin_articulation_maps();
        assert!(maps.len() >= 5);
        for map in &maps {
            map.validate()
                .unwrap_or_else(|e| panic!("{} failed validation: {e}", map.id));
        }

        let bbcso = find_articulation_map("bbcso_strings", &[]).expect("bbcso_strings");
        assert_eq!(
            bbcso.find_entry("long").unwrap().triggers,
            vec![ArticulationTrigger::Keyswitch {
                note: 0,
                velocity: 64
            }]
        );
        assert_eq!(
            bbcso.find_entry("spicc").unwrap().triggers,
            vec![ArticulationTrigger::Keyswitch {
                note: 1,
                velocity: 64
            }]
        );
        assert_eq!(
            bbcso.find_entry("pizz").unwrap().triggers,
            vec![ArticulationTrigger::Keyswitch {
                note: 2,
                velocity: 64
            }]
        );
        assert_eq!(
            bbcso.find_entry("trem").unwrap().triggers,
            vec![ArticulationTrigger::Keyswitch {
                note: 3,
                velocity: 64
            }]
        );

        let uacc = find_articulation_map("uacc_strings", &[]).expect("uacc_strings");
        assert_eq!(
            uacc.find_entry("pizzicato").unwrap().triggers,
            vec![ArticulationTrigger::Cc { cc: 32, value: 56 }]
        );
        assert_eq!(
            uacc.find_entry("spiccato").unwrap().triggers,
            vec![ArticulationTrigger::Cc { cc: 32, value: 42 }]
        );
    }

    #[test]
    fn token_matching_respects_word_boundaries() {
        let bbcso = find_articulation_map("bbcso_strings", &[]).unwrap();
        assert!(bbcso.match_text("allegro_horn_melody").is_none());
        assert!(bbcso.match_text("belong_here").is_none());
        assert_eq!(
            bbcso.match_text("violins2_spicc").map(|e| e.name.as_str()),
            Some("spiccato")
        );
        assert_eq!(
            bbcso.match_text("basses_pizz").map(|e| e.name.as_str()),
            Some("pizzicato")
        );
        assert_eq!(
            bbcso
                .match_text("Main Chorus [art:tremolo]")
                .map(|e| e.name.as_str()),
            Some("tremolo")
        );
    }

    #[test]
    fn resolves_labels_patterns_heuristics_and_merges_tracks_on_shared_channel() {
        let src = r#"
maac 1;
project t { score = [0q, 16q]; rate = 48000Hz; tempo = &c; meter = &m; output = &mix:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
pattern main_pat {
  length = 8q;
  note n1 { at = 0q; dur = 2q; pitch = D5; velocity = 0.8; }
  note n2 { at = 2q; dur = 1/2q; pitch = E5; velocity = 0.7; }
  note n3 { at = 4q; dur = 2q; pitch = F#5; velocity = 0.8; label = "pizz"; }
}
"#;
        let labels = SourceLabelIndex::from_source(src);
        assert_eq!(labels.get(&["main_pat".into(), "n3".into()]), Some("pizz"));

        let p1 = vec!["main_pat".into(), "n1".into()];
        let p2 = vec!["main_pat".into(), "n2".into()];
        let p3 = vec!["main_pat".into(), "n3".into()];
        let p4 = vec!["ostinato".into(), "s1".into()];

        // Route BOTH `violins` (auto) AND `violins_spicc` (fixed spiccato) onto channel 0!
        let notes = vec![
            ArticulationNoteInput {
                track_idx: 0,
                track_name: "violins",
                channel: 0,
                start_q: 0.0,
                end_q: 2.0,
                address: "p_vln/0/n1",
                source_object: "main_pat",
                source_path: &p1,
                is_slurred: false,
            },
            ArticulationNoteInput {
                track_idx: 0,
                track_name: "violins",
                channel: 0,
                start_q: 2.0,
                end_q: 2.5,
                address: "p_vln/0/n2",
                source_object: "main_pat",
                source_path: &p2,
                is_slurred: false,
            },
            ArticulationNoteInput {
                track_idx: 0,
                track_name: "violins",
                channel: 0,
                start_q: 4.0,
                end_q: 6.0,
                address: "p_vln/0/n3",
                source_object: "main_pat",
                source_path: &p3,
                is_slurred: false,
            },
            ArticulationNoteInput {
                track_idx: 1,
                track_name: "violins_spicc",
                channel: 0,
                start_q: 6.0,
                end_q: 7.0,
                address: "p_sp/0/s1",
                source_object: "ostinato",
                source_path: &p4,
                is_slurred: false,
            },
        ];

        let mut bindings = BTreeMap::new();
        bindings.insert(
            "violins".into(),
            TrackArticulationBinding::auto("bbcso_strings"),
        );
        bindings.insert(
            "violins_spicc".into(),
            TrackArticulationBinding::fixed("bbcso_strings", "spiccato"),
        );

        let switches = resolve_articulation_switches(&notes, &bindings, &[], &labels);
        assert_eq!(switches.len(), 4);
        // Bar 1 beat 1 -> Long (note 0) clamped cleanly to 0.0
        assert_eq!(switches[0].articulation, "long");
        assert_eq!(switches[0].at_q, 0.0);
        assert_eq!(
            switches[0].trigger,
            ArticulationTrigger::Keyswitch {
                note: 0,
                velocity: 64
            }
        );
        // Short 8th note at 2.0q -> Spiccato (note 1) fired at 2.0 - 1/32q
        assert_eq!(switches[1].articulation, "spiccato");
        assert!((switches[1].at_q - (2.0 - DEFAULT_LEAD_Q)).abs() < 1e-9);
        // Explicit `label = "pizz"` at 4.0q -> Pizzicato (note 2)
        assert_eq!(switches[2].articulation, "pizzicato");
        assert_eq!(
            switches[2].trigger,
            ArticulationTrigger::Keyswitch {
                note: 2,
                velocity: 64
            }
        );
        // Second track merged onto same channel 0 at 6.0q -> Spiccato (note 1)
        assert_eq!(switches[3].articulation, "spiccato");
        assert_eq!(switches[3].channel, 0);
    }

    #[test]
    fn parses_and_validates_custom_articulation_map_file() {
        let raw = r#"{
            "schema": "maac.articulation-map/1",
            "maps": [
                {
                    "id": "vsl_violin",
                    "label": "VSL Violin",
                    "default_articulation": "long",
                    "short_threshold_q": 0.5,
                    "short_articulation": "staccato",
                    "articulations": [
                        { "name": "long", "triggers": [{ "type": "keyswitch", "note": 36 }] },
                        { "name": "staccato", "aliases": ["stacc"], "triggers": [{ "type": "keyswitch", "note": 37, "velocity": 80 }] }
                    ]
                }
            ],
            "tracks": {
                "lead": { "map": "vsl_violin", "mode": "auto" },
                "basses": { "map": "bbcso_strings", "mode": "fixed", "articulation": "pizzicato" }
            }
        }"#;
        let file = ArticulationMapFile::from_json_str(raw).expect("valid custom map file");
        assert_eq!(file.maps.len(), 1);
        let bindings = file.track_bindings();
        assert_eq!(
            bindings.get("lead"),
            Some(&TrackArticulationBinding::auto("vsl_violin"))
        );
        assert_eq!(
            bindings.get("basses"),
            Some(&TrackArticulationBinding::fixed(
                "bbcso_strings",
                "pizzicato"
            ))
        );
    }
}
