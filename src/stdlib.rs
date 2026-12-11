//! Versioned MaaC source libraries embedded for deterministic offline imports.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::bundle::{sha256_digest, SourceBundle};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Diagnostics};
use crate::exact::Rational;
use crate::graph::{GraphUnit, ParameterRate};
use crate::library::LibrarySet;
use crate::plan::rational_serde;

pub const BASIC_ID: &str = "std/basic/1.0.0";
pub const BASIC_SOURCE_PATH: &str = "@builtin/std/basic/1.0.0.maac";
pub const BASIC_SOURCE: &str = include_str!("../stdlib/basic/1.0.0.maac");
/// Adds the `drums` kit; every 1.0.0 export is unchanged.
pub const BASIC_1_1_ID: &str = "std/basic/1.1.0";
pub const BASIC_1_1_SOURCE_PATH: &str = "@builtin/std/basic/1.1.0.maac";
pub const BASIC_1_1_SOURCE: &str = include_str!("../stdlib/basic/1.1.0.maac");
pub const ACOUSTIC_ID: &str = "std/acoustic/1.0.0";
pub const ACOUSTIC_SOURCE_PATH: &str = "@builtin/std/acoustic/1.0.0.maac";
pub const ACOUSTIC_SOURCE: &str = include_str!("../stdlib/acoustic/1.0.0.maac");
/// Electric piano, bass, pad and drums built on velocity and key sources,
/// curved envelopes, the resonant filter and the drive.
pub const STUDIO_ID: &str = "std/studio/1.0.0";
pub const STUDIO_SOURCE_PATH: &str = "@builtin/std/studio/1.0.0.maac";
pub const STUDIO_SOURCE: &str = include_str!("../stdlib/studio/1.0.0.maac");
/// Adds `electric_guitar` and `piano`; every 1.0.0 export is unchanged.
pub const STUDIO_1_1_ID: &str = "std/studio/1.1.0";
pub const STUDIO_1_1_SOURCE_PATH: &str = "@builtin/std/studio/1.1.0.maac";
pub const STUDIO_1_1_SOURCE: &str = include_str!("../stdlib/studio/1.1.0.maac");
/// Gives the hats a drive and noise so they hiss instead of ringing at a
/// pitch; every other 1.1.0 export is unchanged.
pub const STUDIO_1_2_ID: &str = "std/studio/1.2.0";
pub const STUDIO_1_2_SOURCE_PATH: &str = "@builtin/std/studio/1.2.0.maac";
pub const STUDIO_1_2_SOURCE: &str = include_str!("../stdlib/studio/1.2.0.maac");
/// Bowed string sections and a concert harp.
pub const ORCHESTRA_ID: &str = "std/orchestra/1.0.0";
pub const ORCHESTRA_SOURCE_PATH: &str = "@builtin/std/orchestra/1.0.0.maac";
pub const ORCHESTRA_SOURCE: &str = include_str!("../stdlib/orchestra/1.0.0.maac");

#[derive(Clone, Copy, Debug)]
pub struct BuiltinSource {
    pub path: &'static str,
    pub source: &'static str,
}

struct LibraryDefinition {
    id: &'static str,
    source: BuiltinSource,
    editorial: &'static str,
    alias: &'static str,
}

const DEFINITIONS: &[LibraryDefinition] = &[
    LibraryDefinition {
        id: BASIC_ID,
        source: BuiltinSource {
            path: BASIC_SOURCE_PATH,
            source: BASIC_SOURCE,
        },
        editorial: include_str!("../stdlib/basic/1.0.0.json"),
        alias: "basic",
    },
    LibraryDefinition {
        id: BASIC_1_1_ID,
        source: BuiltinSource {
            path: BASIC_1_1_SOURCE_PATH,
            source: BASIC_1_1_SOURCE,
        },
        editorial: include_str!("../stdlib/basic/1.1.0.json"),
        alias: "basic",
    },
    LibraryDefinition {
        id: ACOUSTIC_ID,
        source: BuiltinSource {
            path: ACOUSTIC_SOURCE_PATH,
            source: ACOUSTIC_SOURCE,
        },
        editorial: include_str!("../stdlib/acoustic/1.0.0.json"),
        alias: "acoustic",
    },
    LibraryDefinition {
        id: STUDIO_ID,
        source: BuiltinSource {
            path: STUDIO_SOURCE_PATH,
            source: STUDIO_SOURCE,
        },
        editorial: include_str!("../stdlib/studio/1.0.0.json"),
        alias: "studio",
    },
    LibraryDefinition {
        id: STUDIO_1_1_ID,
        source: BuiltinSource {
            path: STUDIO_1_1_SOURCE_PATH,
            source: STUDIO_1_1_SOURCE,
        },
        editorial: include_str!("../stdlib/studio/1.1.0.json"),
        alias: "studio",
    },
    LibraryDefinition {
        id: STUDIO_1_2_ID,
        source: BuiltinSource {
            path: STUDIO_1_2_SOURCE_PATH,
            source: STUDIO_1_2_SOURCE,
        },
        editorial: include_str!("../stdlib/studio/1.2.0.json"),
        alias: "studio",
    },
    LibraryDefinition {
        id: ORCHESTRA_ID,
        source: BuiltinSource {
            path: ORCHESTRA_SOURCE_PATH,
            source: ORCHESTRA_SOURCE,
        },
        editorial: include_str!("../stdlib/orchestra/1.0.0.json"),
        alias: "orchestra",
    },
];

fn definition(id: &str) -> Option<&'static LibraryDefinition> {
    DEFINITIONS.iter().find(|definition| definition.id == id)
}

/// Look up an exact versioned identifier; aliases and version fallback are not supported.
pub fn lookup(id: &str) -> Option<BuiltinSource> {
    definition(id).map(|definition| definition.source)
}

pub(crate) fn lookup_path(path: &str) -> Option<BuiltinSource> {
    DEFINITIONS
        .iter()
        .find(|definition| definition.source.path == path)
        .map(|definition| definition.source)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LibraryInfo {
    pub library: String,
    pub source_path: String,
    pub source_hash: String,
}

/// List exact embedded identities without resolving instrument definitions.
pub fn libraries() -> Vec<LibraryInfo> {
    DEFINITIONS
        .iter()
        .map(|definition| LibraryInfo {
            library: definition.id.into(),
            source_path: definition.source.path.into(),
            source_hash: sha256_digest(definition.source.source.as_bytes()),
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Catalog {
    pub library: String,
    pub source_path: String,
    pub source_hash: String,
    pub instruments: Vec<InstrumentInfo>,
    /// Kit exports, which play their pieces by hit key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kits: Vec<KitInfo>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct KitInfo {
    pub name: String,
    pub family: String,
    pub description: String,
    pub channels: u8,
    pub pieces: Vec<KitPieceInfo>,
    pub notes: String,
    pub controls: BTreeMap<String, ControlInfo>,
    /// A complete composition playing every key once.
    pub usage: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct KitPieceInfo {
    pub key: String,
    /// Per-piece parallel audio output port name (e.g. `&drums:snare`).
    pub port: String,
    /// The piece's instrument export.
    pub instrument: String,
    #[serde(with = "rational_serde")]
    pub gate_seconds: Rational,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choke: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InstrumentInfo {
    pub name: String,
    pub family: String,
    pub description: String,
    pub channels: u8,
    pub guidance: MusicalGuidance,
    pub controls: BTreeMap<String, ControlInfo>,
    /// A complete composition using the versioned built-in import.
    pub usage: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ControlInfo {
    pub unit: GraphUnit,
    pub rate: ParameterRate,
    #[serde(with = "rational_serde")]
    pub default: Rational,
    #[serde(with = "rational_serde")]
    pub min: Rational,
    #[serde(with = "rational_serde")]
    pub max: Rational,
    pub min_open: bool,
    pub max_open: bool,
}

/// Musical recommendations describe the authored sound, not compiler pitch limits.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MusicalGuidance {
    pub pitch_low: String,
    pub pitch_high: String,
    pub midi_min: u8,
    pub midi_max: u8,
    pub pitch_behavior: String,
    pub tested_pitches: Vec<String>,
    #[serde(with = "rational_serde")]
    pub duration_min_seconds: Rational,
    #[serde(with = "rational_serde")]
    pub duration_max_seconds: Rational,
    pub example_pitch: String,
    #[serde(with = "rational_serde")]
    pub example_duration_seconds: Rational,
    pub notes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Editorial {
    name: String,
    family: String,
    description: String,
    /// Required for instruments.
    #[serde(default)]
    guidance: Option<MusicalGuidance>,
    /// Required for kits, which take hits rather than pitched notes.
    #[serde(default)]
    kit_notes: Option<String>,
}

/// Describe the original basic library; its identity does not track newer libraries.
pub fn catalog() -> Result<Catalog, Diagnostics> {
    catalog_for(BASIC_ID)
}

/// Validate one exact embedded library and derive controls from executable definitions.
pub fn catalog_for(library: &str) -> Result<Catalog, Diagnostics> {
    let definition = definition(library)
        .ok_or_else(|| reference_error(format!("unknown built-in library `{library}`")))?;
    let bundle = SourceBundle::new(
        "catalog.maac",
        format!("maac 1; library catalog {{ version = \"1\"; }} import selected {{ builtin = \"{}\"; }}", definition.id),
    );
    let libraries = LibrarySet::resolve(&bundle.resolve()?)?;
    let editorial: Vec<Editorial> = serde_json::from_str(definition.editorial)
        .map_err(|error| catalog_error(format!("invalid built-in catalog metadata: {error}")))?;
    let mut metadata = BTreeMap::new();
    for item in editorial {
        let name = item.name.clone();
        if metadata.insert(name.clone(), item).is_some() {
            return Err(catalog_error(format!(
                "duplicate built-in catalog metadata for `{name}`"
            )));
        }
    }
    let exports: BTreeSet<_> = libraries
        .programs
        .iter()
        .map(|program| &program.source)
        .chain(libraries.kits.iter().map(|kit| &kit.source))
        .filter(|source| source.file == definition.source.path)
        .map(|source| source.object.as_str())
        .collect();
    if exports != metadata.keys().map(String::as_str).collect() {
        return Err(catalog_error(
            "built-in catalog metadata must exactly match instrument exports",
        ));
    }
    let mut kits = Vec::new();
    for kit in libraries
        .kits
        .iter()
        .filter(|kit| kit.source.file == definition.source.path)
    {
        let name = &kit.source.object;
        let item = metadata.remove(name).ok_or_else(|| {
            catalog_error(format!("missing built-in catalog metadata for `{name}`"))
        })?;
        let notes = match (&item.guidance, item.kit_notes) {
            (None, Some(notes)) if !notes.is_empty() && !item.description.is_empty() => notes,
            _ => {
                return Err(catalog_error(format!(
                    "a kit's catalog metadata needs a description and kit_notes, not guidance: `{name}`"
                )))
            }
        };
        let mut pieces = Vec::with_capacity(kit.pieces.len());
        for piece in &kit.pieces {
            let instrument = libraries
                .programs
                .iter()
                .find(|program| program.id == piece.program)
                .ok_or_else(|| catalog_error(format!("kit `{name}` plays a missing program")))?;
            pieces.push(KitPieceInfo {
                key: piece.key.clone(),
                port: piece.id.clone(),
                instrument: instrument.source.object.clone(),
                gate_seconds: piece.gate_seconds.clone(),
                choke: piece.choke.clone(),
            });
        }
        let mut controls = BTreeMap::new();
        for (control_name, control) in &kit.controls {
            let spec = kit
                .control_spec(&libraries.programs, control_name)
                .ok_or_else(|| {
                    catalog_error(format!(
                        "missing parameter specification for `{control_name}`"
                    ))
                })?;
            controls.insert(
                control_name.clone(),
                ControlInfo {
                    unit: spec.unit,
                    rate: spec.rate,
                    default: control.default.clone(),
                    min: spec.min,
                    max: spec.max,
                    min_open: spec.min_open,
                    max_open: spec.max_open,
                },
            );
        }
        let usage = kit_usage_source(definition, name, &pieces);
        kits.push(KitInfo {
            name: item.name,
            family: item.family,
            description: item.description,
            channels: kit.channels,
            pieces,
            notes,
            controls,
            usage,
        });
    }
    let mut instruments = Vec::with_capacity(libraries.programs.len());
    for program in libraries
        .programs
        .into_iter()
        .filter(|program| program.source.file == definition.source.path)
    {
        let name = &program.source.object;
        let item = metadata.remove(name).ok_or_else(|| {
            catalog_error(format!("missing built-in catalog metadata for `{name}`"))
        })?;
        let (Some(guidance), None) = (&item.guidance, &item.kit_notes) else {
            return Err(catalog_error(format!(
                "an instrument's catalog metadata needs guidance and no kit_notes: `{name}`"
            )));
        };
        if item.family.is_empty()
            || item.description.is_empty()
            || guidance.pitch_low.is_empty()
            || guidance.pitch_high.is_empty()
            || guidance.tested_pitches.is_empty()
            || guidance.midi_min > guidance.midi_max
            || guidance.midi_max > 127
            || guidance.duration_min_seconds <= Rational::from_integer(0.into())
            || guidance.duration_max_seconds < guidance.duration_min_seconds
            || guidance.example_duration_seconds < guidance.duration_min_seconds
            || guidance.example_duration_seconds > guidance.duration_max_seconds
        {
            return Err(catalog_error(format!(
                "invalid musical guidance for `{name}`"
            )));
        }
        for (pitch, midi) in [
            (&guidance.pitch_low, guidance.midi_min),
            (&guidance.pitch_high, guidance.midi_max),
        ] {
            if crate::music::Pitch::parse_spelled(pitch)
                .ok()
                .and_then(|pitch| pitch.key_index())
                != Some(i64::from(midi))
            {
                return Err(catalog_error(format!(
                    "pitch and MIDI guidance disagree for `{name}`"
                )));
            }
        }
        let example_midi = crate::music::Pitch::parse_spelled(&guidance.example_pitch)
            .ok()
            .and_then(|pitch| pitch.key_index());
        if !example_midi.is_some_and(|midi| {
            (i64::from(guidance.midi_min)..=i64::from(guidance.midi_max)).contains(&midi)
        }) || guidance
            .tested_pitches
            .iter()
            .any(|pitch| crate::music::Pitch::parse_spelled(pitch).is_err())
        {
            return Err(catalog_error(format!(
                "invalid example or tested pitch for `{name}`"
            )));
        }
        let mut controls = BTreeMap::new();
        for (name, control) in &program.controls {
            let spec = program.control_spec(name).ok_or_else(|| {
                catalog_error(format!("missing parameter specification for `{name}`"))
            })?;
            controls.insert(
                name.clone(),
                ControlInfo {
                    unit: spec.unit,
                    rate: spec.rate,
                    default: control.default.clone(),
                    min: spec.min,
                    max: spec.max,
                    min_open: spec.min_open,
                    max_open: spec.max_open,
                },
            );
        }
        let usage = usage_source(definition, name, guidance);
        instruments.push(InstrumentInfo {
            name: item.name,
            family: item.family,
            description: item.description,
            channels: program.channels(),
            guidance: guidance.clone(),
            controls,
            usage,
        });
    }
    Ok(Catalog {
        library: definition.id.into(),
        source_path: definition.source.path.into(),
        source_hash: sha256_digest(definition.source.source.as_bytes()),
        instruments,
        kits,
    })
}

/// Describe a kit export from one exact embedded library.
pub fn kit_in(library: &str, name: &str) -> Result<KitInfo, Diagnostics> {
    catalog_for(library)?
        .kits
        .into_iter()
        .find(|kit| kit.name == name)
        .ok_or_else(|| reference_error(format!("unknown built-in kit `{name}` in `{library}`")))
}

fn kit_usage_source(definition: &LibraryDefinition, name: &str, pieces: &[KitPieceInfo]) -> String {
    let library = definition.id;
    let alias = definition.alias;
    let mut hits = String::new();
    for (index, piece) in pieces.iter().enumerate() {
        hits.push_str(&format!(
            "  hit h{index} {{ at = {}q; key = \"{}\"; velocity = 0.8; }}\n",
            index, piece.key
        ));
    }
    let length = pieces.len().max(1);
    format!(
        r#"maac 1;
import {alias} {{ builtin = "{library}"; }}
project demo {{
  score = [0q, {length}q]; rate = 48000Hz; tempo = &clock; meter = &metre;
  output = &kit:out; tail = 3s;
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
pattern every_key {{
  length = {length}q;
{hits}}}
track drums {{ target = &kit:events; }}
place play {{ pattern = &every_key; track = &drums; at = 0q; }}
node kit {{ instrument = &{alias}.{name}; }}
"#
    )
}

/// Describe one bare instrument export, such as `mellow_piano`.
pub fn instrument(name: &str) -> Result<InstrumentInfo, Diagnostics> {
    instrument_in(BASIC_ID, name)
}

/// Describe a bare export from one exact embedded library.
pub fn instrument_in(library: &str, name: &str) -> Result<InstrumentInfo, Diagnostics> {
    catalog_for(library)?
        .instruments
        .into_iter()
        .find(|instrument| instrument.name == name)
        .ok_or_else(|| {
            reference_error(format!(
                "unknown built-in instrument `{name}` in `{library}`"
            ))
        })
}

fn usage_source(definition: &LibraryDefinition, name: &str, guidance: &MusicalGuidance) -> String {
    let library = definition.id;
    let alias = definition.alias;
    let duration_quarters = &guidance.example_duration_seconds * Rational::from_integer(2.into());
    let score_quarters = (&duration_quarters + Rational::from_integer(1.into()))
        .max(Rational::from_integer(4.into()));
    format!(
        r#"maac 1;
import {alias} {{ builtin = "{library}"; }}
project demo {{
  score = [0q, {score_quarters}q]; rate = 48000Hz; tempo = &clock; meter = &metre;
  output = &sound:out; tail = 3s;
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
pattern phrase {{
  length = {score_quarters}q;
  note first {{ at = 0q; dur = {duration_quarters}q; pitch = {}; velocity = 0.8; }}
}}
track melody {{ target = &sound:events; }}
place play {{ pattern = &phrase; track = &melody; at = 0q; }}
node sound {{ instrument = &{alias}.{name}; config = {{ voices = 16; }}; }}
"#,
        guidance.example_pitch
    )
}

fn catalog_error(message: impl Into<String>) -> Diagnostics {
    let mut diagnostics = Diagnostics::new();
    diagnostics.push(Diagnostic::error(DiagnosticCode::Conflict, message, None));
    diagnostics
}

fn reference_error(message: impl Into<String>) -> Diagnostics {
    let mut diagnostics = Diagnostics::new();
    diagnostics.push(Diagnostic::error(DiagnosticCode::Reference, message, None));
    diagnostics
}
