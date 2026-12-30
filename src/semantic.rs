//! Source-graph validation for the MaaC/1 foundation profile.
//!
//! This module intentionally stops at the source graph boundary.  It checks
//! every declaration, including declarations that are not reachable from the
//! project output, resolves the typed references needed by the compiler, and
//! exposes the validated syntax tree through a small read-only API. Document
//! editing also checks same-sample causality before committing. Event expansion,
//! sample scheduling, and DSP belong to later plan/renderer stages.

mod destination;
mod fields;
mod groove;
mod harmony;
mod occurrence;
mod order;
mod phrase;
mod pitch;
mod played;
mod repeat;
mod replace;
mod strum;
mod supply;
mod track;
mod vary;
mod vibrato;
mod voicing;
mod voicings;

pub(crate) use destination::Receives;
pub(crate) use fields::{DefaultValue, SourceField};
pub(crate) use groove::Groove;
pub(crate) use harmony::Harmony;
pub(crate) use occurrence::{origin, supplier, Unplayable};
pub(crate) use phrase::Phrase;
pub(crate) use pitch::Pitch;
pub(crate) use played::{Misfit, Played, Source, PER_MEMBER};
pub(crate) use replace::Replaced;
pub(crate) use strum::Strum;
pub(crate) use supply::Supply;
pub(crate) use vary::Vary;
pub(crate) use vibrato::{Cycle, Vibrato};
pub(crate) use voicing::Voicing;
pub(crate) use voicings::Voicings;

use crate::plan_v7::{ControlClock, LfoConfig, LfoWave, ModulationV7, NodeV7, ProcessorV7};
use crate::plan_v8::{ConvolveIrRef, NodeV8, ProcessorV8};
use num_integer::Integer;
use std::collections::{BTreeMap, BTreeSet};

/// The fields of the object kind `kind`, for each kind that declares them
/// in a module of its own.
pub(crate) fn declared_fields(kind: &str) -> Option<&'static [SourceField]> {
    DECLARED
        .iter()
        .find(|(declared, _)| *declared == kind)
        .map(|(_, fields)| *fields)
}

/// Each object kind that declares its fields, with them.
const DECLARED: &[(&str, &[SourceField])] = &[
    ("groove", groove::FIELDS),
    ("harmony", harmony::FIELDS),
    ("phrase", phrase::FIELDS),
    ("vary", vary::FIELDS),
    ("vibrato", vibrato::FIELDS),
    ("voicing", voicing::FIELDS),
    ("voicings", voicings::FIELDS),
];

/// The fields of the object kind `kind` that a module declares, for a kind
/// whose other fields are not declared yet.
pub(crate) fn declared_part(kind: &str) -> &'static [SourceField] {
    PARTS
        .iter()
        .find(|(declared, _)| *declared == kind)
        .map_or(&[], |(_, fields)| *fields)
}

/// Each object kind with some of its fields declared, with those.
const PARTS: &[(&str, &[SourceField])] = &[("chord", strum::FIELDS)];

/// What semantic analysis read of the language objects that have a module
/// of their own: each object's fields, checked, with its defaults filled
/// in. The compiler lowers these and does not read the objects again.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Models {
    /// Each `groove`, by its ID.
    pub(crate) grooves: BTreeMap<String, Groove>,
    /// Each `vary`, by its ID.
    pub(crate) varies: BTreeMap<String, Vary>,
    /// The strum of each strummed chord, by the chord's object path: its
    /// pattern's ID and its own.
    pub(crate) strums: BTreeMap<Vec<String>, Strum>,
    /// Each `vibrato`, by its ID.
    pub(crate) vibratos: BTreeMap<String, Vibrato>,
    /// Each `phrase`, by its object path: its pattern's ID and its own.
    pub(crate) phrases: BTreeMap<Vec<String>, Phrase>,
    /// Each `voicing`, by its ID.
    pub(crate) voicings: BTreeMap<String, Voicing>,
    /// Each `harmony`, by its ID.
    pub(crate) harmonies: BTreeMap<String, Harmony>,
    /// Each `voicings`, a part's voicing for each chord name, by its ID.
    pub(crate) voicing_sets: BTreeMap<String, Voicings>,
    /// What each use or placement that supplies a voicing or a harmony
    /// supplies, by its object path: a placement's ID, or a use's pattern's
    /// ID and its own.
    pub(crate) supplies: BTreeMap<Vec<String>, Supply>,
    /// The pitches each chord plays, by the chord's object path: its
    /// pattern's ID and its own.
    pub(crate) played: BTreeMap<Vec<String>, Played>,
    /// The pitch of each `note` (by `[pattern, note]` or `[place, insert,
    /// note]`) and of each `override` whose `set` replaces `pitch` (by
    /// `[place, override]`).
    pub(crate) pitches: BTreeMap<Vec<String>, Pitch>,
}

/// The models of a document that is not checked as a whole: editing reads
/// them of a tree it walks, and a test of one compiler stage of its source.
/// An object that does not read has no model.
pub(crate) fn models_of(document: &Document) -> Models {
    let instruments = BTreeMap::new();
    let mut validator = Validator::new(document, &instruments);
    for object in document.objects.values() {
        let path = [object.id.clone()];
        match object.kind.as_str() {
            "groove" => validator.validate_groove(object, &path),
            "vary" => validator.validate_vary(object, &path),
            "vibrato" => validator.validate_vibrato(object, &path),
            "voicing" => validator.validate_voicing(object, &path),
            "harmony" => validator.validate_harmony(object, &path),
            "voicings" => validator.validate_voicings(object, &path),
            "place" => {
                validator.validate_supply(object, &path);
                for child in object.children.values() {
                    let entry_path = child_path(&path, &child.id);
                    match child.kind.as_str() {
                        "override" => {
                            if let Some(ValueKind::Record(fields)) =
                                child.field("set").map(|field| &field.value.kind)
                            {
                                if let Some(replacement) = fields.get("pitch") {
                                    let set_path = field_path(&entry_path, "set");
                                    validator.validate_override_pitch(
                                        &replacement.value,
                                        &entry_path,
                                        &set_path,
                                    );
                                }
                            }
                        }
                        "insert" => {
                            for leaf in child.children.values() {
                                if leaf.kind == "note" {
                                    let leaf_path = child_path(&entry_path, &leaf.id);
                                    validator.validate_note_pitch(leaf, &leaf_path);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "pattern" => {
                for child in object.children.values() {
                    let path = child_path(&path, &child.id);
                    match child.kind.as_str() {
                        "note" => validator.validate_note_pitch(child, &path),
                        "chord" => {
                            validator.validate_strum(child, &path);
                            validator.validate_played(child, &path);
                        }
                        "phrase" => validator.validate_phrase(child, &path),
                        "use" => validator.validate_supply(child, &path),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    validator.models
}

/// What writes a parameter from outside its node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    Automation,
    Modulation,
}

use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{One, ToPrimitive, Zero};

use crate::diagnostic::{Diagnostic, DiagnosticCode, Diagnostics, Span};
use crate::graph::{GraphUnit, ParameterRate, ParameterSpec};
use crate::music::{MeterMap, MeterPoint, MusicErrorCode};
use crate::plan::{EqMode, Processor};
use crate::plan_v4::KitSampleRef;
use crate::syntax::{Document, Field, Object, Reference, Unit, Value, ValueKind};

/// Hard source-graph limits for the foundation compiler.
pub const MAX_SOURCE_OBJECTS: usize = 200_000;
pub const MAX_SOURCE_NODES: usize = 256;
pub const MAX_SOURCE_CURVE_POINTS: usize = 65_536;
pub const MAX_SOURCE_TEMPO_POINTS: usize = 4_096;
pub const MAX_SOURCE_CONNECTIONS: usize = 4_096;

/// Foundation processors plus a pre-resolved reusable instrument instance.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ProcessorKind {
    Sine,
    OnePole,
    Gain,
    Fader,
    Matrix,
    Delay,
    Noise,
    Eq(EqMode),
    Compressor(Option<u8>),
    Reverb,
    Limiter,
    Convolve,
    Pan,
    Sum,
    Instrument,
    Effect,
}

impl ProcessorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sine => "core.sine/1",
            Self::OnePole => "core.onepole/1",
            Self::Gain => "core.gain/1",
            Self::Fader => "core.fader/1",
            Self::Matrix => "core.matrix/1",
            Self::Delay => "core.delay/1",
            Self::Noise => "core.noise/1",
            Self::Eq(_) => "fx.eq/1",
            Self::Compressor(_) => "fx.compressor/1",
            Self::Reverb => "fx.reverb/1",
            Self::Limiter => "fx.limiter/1",
            Self::Convolve => "fx.convolve/1",
            Self::Pan => "core.pan/1",
            Self::Sum => "core.sum/1",
            Self::Instrument => "instrument",
            Self::Effect => "effect",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "core.sine/1" => Self::Sine,
            "core.onepole/1" => Self::OnePole,
            "core.gain/1" => Self::Gain,
            "core.fader/1" => Self::Fader,
            "core.matrix/1" => Self::Matrix,
            "core.delay/1" => Self::Delay,
            "core.noise/1" => Self::Noise,
            "core.pan/1" => Self::Pan,
            "core.sum/1" => Self::Sum,
            _ => return None,
        })
    }
}

/// Port direction in a validated processor descriptor.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PortDirection {
    Input,
    Output,
}

/// Source-level port kind.  The plan validator adds connection cardinality
/// and same-sample causality checks after lowering.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PortKind {
    Audio,
    Control,
    Events,
}

/// A core processor port descriptor.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PortDescriptor {
    pub name: &'static str,
    pub direction: PortDirection,
    pub kind: PortKind,
    pub channels: u32,
    pub accepts_multiple: bool,
    pub zero_default: bool,
}

/// Parameter units understood by the supported core processors.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ParameterUnit {
    Dimensionless,
    Seconds,
    Hertz,
    Decibels,
    /// Quarter notes of score time.
    Quarter,
}

/// Range policy from the reference processor descriptor.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum RangePolicy {
    Error,
    Clamp,
}

/// A core processor parameter descriptor.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ParameterDescriptor {
    pub name: &'static str,
    pub unit: ParameterUnit,
    pub range: RangePolicy,
    pub rate: ParameterRate,
}

/// Owned metadata for one pre-resolved instrument instance. Control names are
/// source-owned strings, so they never need to be leaked as static data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InstrumentNodeDescriptor {
    pub channels: u8,
    /// For an effect instance, the width of its summing `in`.
    pub input_channels: Option<u8>,
    pub controls: BTreeMap<String, ParameterSpec>,
    /// What its event port plays; an effect has none.
    pub receives: Option<Receives>,
    /// Additional per-piece audio output port names (e.g. kit piece IDs)
    /// exposed alongside the standard `out` port.
    pub output_ports: Vec<String>,
    /// Named built-in articulation presets declared on the instrument or node (F41).
    pub articulations: BTreeSet<String>,
}

/// Normalized processor metadata retained for compiler consumers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeDescriptor {
    pub id: String,
    pub processor: ProcessorKind,
    pub config: BTreeMap<String, BigRational>,
    pub params: BTreeMap<String, ValueType>,
}

/// A compact source value type used by reference and automation accessors.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ValueType {
    Number,
    Quantity(Unit),
    String,
    Boolean,
    Reference,
    Record,
    List,
    Tuple,
    Symbol,
    Call,
}

/// The target resolved by a source reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReferenceTarget {
    Object {
        id: String,
        kind: String,
    },
    Port {
        node: String,
        port: String,
        direction: PortDirection,
        kind: PortKind,
        channels: u32,
    },
    Parameter {
        node: String,
        parameter: String,
        unit: ParameterUnit,
        range: RangePolicy,
        rate: ParameterRate,
    },
}

/// Validated metadata only; asset bytes are resolved and verified by the bundle loader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CoreAudioSource {
    pub path: String,
    pub hash: String,
    pub format: String,
    pub rate_hz: u32,
    pub channels: u8,
    pub frames: u64,
}

/// Source-preserving rate transport validated before compiler timing normalization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AudioClipSource {
    pub channels: u8,
    pub object: Object,
}

/// A validated, source-preserving graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceGraph {
    document: Document,
    project_id: String,
    nodes: BTreeMap<String, NodeDescriptor>,
    kit_nodes: BTreeMap<String, NodeV7>,
    convolve_nodes: BTreeMap<String, NodeV8>,
    audio_sources: BTreeMap<String, CoreAudioSource>,
    audio_clips: BTreeMap<String, AudioClipSource>,
    /// Placements whose patterns contain audio leaves: their `out` width.
    place_outputs: BTreeMap<String, u8>,
    control_nodes: BTreeMap<String, NodeV7>,
    modulations: Vec<ModulationV7>,
    references: BTreeMap<String, ReferenceTarget>,
    models: Models,
}

impl SourceGraph {
    pub(crate) fn models(&self) -> &Models {
        &self.models
    }
    pub(crate) fn place_outputs(&self) -> &BTreeMap<String, u8> {
        &self.place_outputs
    }
    pub(crate) fn control_nodes(&self) -> &BTreeMap<String, NodeV7> {
        &self.control_nodes
    }
    pub(crate) fn modulations(&self) -> &[ModulationV7] {
        &self.modulations
    }
    pub(crate) fn audio_clips(&self) -> &BTreeMap<String, AudioClipSource> {
        &self.audio_clips
    }
    pub(crate) fn kit_nodes(&self) -> &BTreeMap<String, NodeV7> {
        &self.kit_nodes
    }
    pub(crate) fn convolve_nodes(&self) -> &BTreeMap<String, NodeV8> {
        &self.convolve_nodes
    }
    pub(crate) fn audio_sources(&self) -> &BTreeMap<String, CoreAudioSource> {
        &self.audio_sources
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn project(&self) -> &Object {
        // validate_source only constructs SourceGraph after checking this
        // invariant.  Keeping the lookup here avoids cloning a second project
        // object into the public representation.
        self.document
            .object(&self.project_id)
            .expect("validated source graph must contain its project")
    }

    pub fn object(&self, id: &str) -> Option<&Object> {
        self.document.object(id)
    }

    pub fn field(&self, object_id: &str, field: &str) -> Option<&Field> {
        self.object(object_id)
            .and_then(|object| object.field(field))
    }

    pub fn objects(&self) -> impl Iterator<Item = (&str, &Object)> {
        self.document.objects()
    }

    pub fn objects_of_kind(&self, kind: &str) -> Vec<&Object> {
        self.document
            .objects()
            .filter(|(_, object)| object.kind == kind)
            .map(|(_, object)| object)
            .collect()
    }

    pub fn node(&self, id: &str) -> Option<&NodeDescriptor> {
        self.nodes.get(id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = (&str, &NodeDescriptor)> {
        self.nodes
            .iter()
            .map(|(id, descriptor)| (id.as_str(), descriptor))
    }

    pub fn resolve(&self, reference: &Reference) -> Option<&ReferenceTarget> {
        self.references.get(&reference_key(reference))
    }

    pub fn resolve_text(&self, text: &str) -> Option<&ReferenceTarget> {
        self.references.get(text)
    }

    pub(crate) fn validate_causality(&self) -> Result<(), Diagnostics> {
        let mut edges = Vec::new();
        // The source object responsible for each same-sample edge, so a cycle
        // is reported at an authored `connect`/`modulate`, not a plan path.
        let mut owners: Vec<(&str, Option<Span>, &str)> = Vec::new();
        for connection in self.objects_of_kind("connect") {
            let from = connection
                .field("from")
                .and_then(|field| field.value.reference())
                .and_then(|reference| self.resolve(reference));
            let to = connection
                .field("to")
                .and_then(|field| field.value.reference())
                .and_then(|reference| self.resolve(reference));
            if let (
                Some(ReferenceTarget::Port {
                    node: from,
                    kind: PortKind::Audio,
                    ..
                }),
                Some(ReferenceTarget::Port { node: to, .. }),
            ) = (from, to)
            {
                // Source validation guarantees a delay's frame count is a
                // positive integer. Its input therefore affects later samples.
                if self
                    .node(to)
                    .is_none_or(|node| node.processor != ProcessorKind::Delay)
                {
                    edges.push((from.clone(), to.clone()));
                    owners.push((
                        connection.id.as_str(),
                        connection.field("to").map(|field| field.span),
                        "to",
                    ));
                }
            }
        }
        for edge in &self.modulations {
            edges.push((edge.from.node.clone(), edge.target.node.clone()));
            let source = self.document.object(&edge.id);
            owners.push((
                edge.id.as_str(),
                source.and_then(|object| object.field("from").map(|field| field.span)),
                "from",
            ));
        }
        let nodes = self
            .nodes
            .keys()
            .chain(self.kit_nodes.keys())
            .chain(self.audio_clips.keys())
            .chain(self.place_outputs.keys())
            .chain(self.control_nodes.keys())
            .map(String::as_str);
        crate::plan::validate_same_sample_graph(nodes, &edges).map_err(|error| {
            let mut diagnostic = error.diagnostic();
            if let Some(index) = first_cycle_edge(&edges) {
                let (id, span, field) = owners[index];
                diagnostic.object_path = vec![id.to_owned()];
                diagnostic.field_path = vec![field.to_owned()];
                diagnostic.span = span.or(diagnostic.span);
            }
            let mut diagnostics = Diagnostics::new();
            diagnostics.push(diagnostic);
            diagnostics
        })
    }
}

/// Audio modes that place a clip through a musical warp map.
pub(crate) fn is_warp_mode(mode: Option<&str>) -> bool {
    matches!(mode, Some("warp_rate" | "warp_preserve"))
}

/// Index of the first edge, in source order, that lies on a directed cycle:
/// its source is reachable again from its destination.
fn first_cycle_edge(edges: &[(String, String)]) -> Option<usize> {
    let mut outgoing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (from, to) in edges {
        outgoing.entry(from).or_default().push(to);
    }
    edges.iter().position(|(from, to)| {
        let mut seen = BTreeSet::new();
        let mut stack = vec![to.as_str()];
        while let Some(node) = stack.pop() {
            if node == from {
                return true;
            }
            if seen.insert(node) {
                stack.extend(outgoing.get(node).into_iter().flatten().copied());
            }
        }
        false
    })
}

/// Validate a parsed source document against the foundation source profile.
pub fn validate_source(document: &Document) -> Result<SourceGraph, Diagnostics> {
    validate_source_with_instruments(document, &BTreeMap::new())
}

pub(crate) fn validate_source_with_instruments(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_with_tempo_profile(document, instruments, false)
}

#[derive(Clone, Copy, Debug, Default)]
struct SourceProfile {
    ramps: bool,
    kits: bool,
    audio: bool,
    warp: bool,
    controls: bool,
    messages: bool,
}

pub(crate) fn validate_source_with_tempo_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    allow_ramps: bool,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: allow_ramps,
            ..SourceProfile::default()
        },
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn validate_source_with_kit_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    allow_ramps: bool,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: allow_ramps,
            kits: true,
            ..SourceProfile::default()
        },
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn validate_source_with_audio_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    allow_ramps: bool,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: allow_ramps,
            kits: true,
            audio: true,
            ..SourceProfile::default()
        },
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn validate_source_with_warp_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    allow_ramps: bool,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: allow_ramps,
            kits: true,
            audio: true,
            warp: true,
            ..SourceProfile::default()
        },
    )
}

#[allow(dead_code)]
pub(crate) fn validate_source_with_control_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    allow_ramps: bool,
) -> Result<SourceGraph, Diagnostics> {
    validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: allow_ramps,
            kits: true,
            audio: true,
            warp: true,
            controls: true,
            ..SourceProfile::default()
        },
    )
}

/// Validate every currently understood core source shape for Document editing.
/// Message declarations are admitted and validated here without claiming that
/// the performance compiler or renderer can execute their receiver protocol.
/// The complete routing and modulation graph must obey same-sample causality.
pub(crate) fn validate_source_document_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
) -> Result<SourceGraph, Diagnostics> {
    let graph = validate_source_profile(
        document,
        instruments,
        SourceProfile {
            ramps: true,
            kits: true,
            audio: true,
            warp: true,
            controls: true,
            messages: true,
        },
    )?;
    graph.validate_causality()?;
    Ok(graph)
}

fn validate_source_profile(
    document: &Document,
    instruments: &BTreeMap<String, InstrumentNodeDescriptor>,
    profile: SourceProfile,
) -> Result<SourceGraph, Diagnostics> {
    let mut validator = Validator::new(document, instruments);
    validator.allow_ramps = profile.ramps;
    validator.allow_kits = profile.kits;
    validator.allow_audio = profile.audio;
    validator.allow_warp = profile.warp;
    validator.allow_controls = profile.controls;
    validator.allow_messages = profile.messages;
    validator.validate();
    if validator.diagnostics.has_errors() {
        return Err(validator.diagnostics);
    }

    let project_id = validator.project_id.expect("validated project invariant");
    Ok(SourceGraph {
        document: document.clone(),
        project_id,
        nodes: validator.nodes,
        kit_nodes: validator.kit_nodes,
        convolve_nodes: validator.convolve_nodes,
        audio_sources: validator.audio_sources,
        audio_clips: validator.audio_clips,
        place_outputs: validator.place_outputs,
        control_nodes: validator.control_nodes,
        modulations: validator.modulations,
        references: validator.references,
        models: validator.models,
    })
}

/// Short alias used by compiler callers.
pub fn validate(document: &Document) -> Result<SourceGraph, Diagnostics> {
    validate_source(document)
}

/// Validate reusable musical declarations without inventing a project clock,
/// routing graph, or other caller-owned composition context. Returns the
/// models read of them.
pub(crate) fn validate_musical_catalog(document: &Document) -> Result<Models, Diagnostics> {
    let instruments = BTreeMap::new();
    let mut validator = Validator::new(document, &instruments);
    validator.allow_ramps = true;
    validator.allow_kits = true;
    validator.allow_messages = true;
    // Audio leaf assets are resolved later against the composition.
    validator.allow_audio = true;
    validator.catalog = true;
    if document.version != 1 {
        validator.push(
            DiagnosticCode::Version,
            format!("unsupported MaaC version {}", document.version),
            None,
            Vec::new(),
            Vec::new(),
        );
    }
    validator.total_objects = document
        .objects()
        .filter(|(_, object)| matches!(object.kind.as_str(), "pattern" | "curve" | "tuning"))
        .map(|(_, object)| 1 + count_children(object))
        .sum();
    if validator.total_objects > MAX_SOURCE_OBJECTS {
        validator.push(
            DiagnosticCode::ResourceLimit,
            format!(
                "musical catalog contains {} objects; the foundation limit is {}",
                validator.total_objects, MAX_SOURCE_OBJECTS
            ),
            None,
            Vec::new(),
            Vec::new(),
        );
    }
    // A pattern's chords play voicings, and its uses supply them and
    // harmonies.
    for object in document.objects.values().filter(|object| {
        matches!(
            object.kind.as_str(),
            "pattern" | "curve" | "tuning" | "voicing" | "harmony" | "voicings"
        )
    }) {
        validator.validate_top_level_object(object);
    }
    validator.validate_pattern_cycles();
    if validator.diagnostics.has_errors() {
        Err(validator.diagnostics)
    } else {
        Ok(validator.models)
    }
}

struct Validator<'a> {
    /// Validating reusable musical declarations without composition context.
    catalog: bool,
    allow_warp: bool,
    allow_controls: bool,
    allow_messages: bool,
    allow_audio: bool,
    allow_ramps: bool,
    allow_kits: bool,
    document: &'a Document,
    diagnostics: Diagnostics,
    project_id: Option<String>,
    project_score: Option<(BigRational, BigRational)>,
    project_meter: Option<MeterMap>,
    project_rate_hz: Option<BigRational>,
    nodes: BTreeMap<String, NodeDescriptor>,
    kit_nodes: BTreeMap<String, NodeV7>,
    convolve_nodes: BTreeMap<String, NodeV8>,
    audio_sources: BTreeMap<String, CoreAudioSource>,
    audio_clips: BTreeMap<String, AudioClipSource>,
    place_outputs: BTreeMap<String, u8>,
    control_nodes: BTreeMap<String, NodeV7>,
    modulations: Vec<ModulationV7>,
    references: BTreeMap<String, ReferenceTarget>,
    models: Models,
    /// How many of `diagnostics` are about values that no model holds: the
    /// pitches in a list of pitches.
    outside_models: usize,
    automation_writers: BTreeMap<String, Writer>,
    total_objects: usize,
    validated_gain_curves: BTreeSet<String>,
    validated_timbre_curves: BTreeSet<String>,
    validated_pressure_curves: BTreeSet<String>,
    core_node_articulations: BTreeMap<String, BTreeSet<String>>,
    instrument_nodes: &'a BTreeMap<String, InstrumentNodeDescriptor>,
}

impl<'a> Validator<'a> {
    fn new(
        document: &'a Document,
        instrument_nodes: &'a BTreeMap<String, InstrumentNodeDescriptor>,
    ) -> Self {
        Self {
            document,
            catalog: false,
            allow_ramps: false,
            allow_kits: false,
            allow_audio: false,
            allow_warp: false,
            allow_controls: false,
            allow_messages: false,
            diagnostics: Diagnostics::new(),
            project_id: None,
            project_score: None,
            project_meter: None,
            project_rate_hz: None,
            nodes: BTreeMap::new(),
            kit_nodes: BTreeMap::new(),
            convolve_nodes: BTreeMap::new(),
            audio_sources: BTreeMap::new(),
            audio_clips: BTreeMap::new(),
            place_outputs: BTreeMap::new(),
            control_nodes: BTreeMap::new(),
            modulations: Vec::new(),
            references: BTreeMap::new(),
            models: Models::default(),
            outside_models: 0,
            automation_writers: BTreeMap::new(),
            total_objects: 0,
            validated_gain_curves: BTreeSet::new(),
            validated_timbre_curves: BTreeSet::new(),
            validated_pressure_curves: BTreeSet::new(),
            core_node_articulations: BTreeMap::new(),
            instrument_nodes,
        }
    }

    fn validate(&mut self) {
        if self.document.version != 1 {
            self.push(
                DiagnosticCode::Version,
                format!("unsupported MaaC version {}", self.document.version),
                None,
                Vec::new(),
                Vec::new(),
            );
        }

        self.total_objects = self
            .document
            .objects()
            .map(|(_, object)| 1 + count_children(object))
            .sum();
        if self.total_objects > MAX_SOURCE_OBJECTS {
            self.push(
                DiagnosticCode::ResourceLimit,
                format!(
                    "source contains {} objects; the foundation limit is {}",
                    self.total_objects, MAX_SOURCE_OBJECTS
                ),
                None,
                Vec::new(),
                Vec::new(),
            );
        }

        let node_count = self
            .document
            .objects()
            .filter(|(_, object)| {
                object.kind == "node" || (self.allow_audio && object.kind == "audio")
            })
            .count();
        if node_count > MAX_SOURCE_NODES {
            self.push(
                DiagnosticCode::ResourceLimit,
                format!(
                    "source contains {node_count} nodes; the foundation limit is {}",
                    MAX_SOURCE_NODES
                ),
                None,
                Vec::new(),
                Vec::new(),
            );
        }

        let projects: Vec<Object> = self
            .document
            .objects()
            .filter_map(|(_, object)| (object.kind == "project").then_some(object.clone()))
            .collect();
        if projects.len() != 1 {
            self.push(
                DiagnosticCode::Range,
                format!(
                    "source must contain exactly one project, found {}",
                    projects.len()
                ),
                None,
                Vec::new(),
                Vec::new(),
            );
        } else {
            self.project_id = Some(projects[0].id.clone());
        }

        // Resolve the project clock and processor descriptors before validating
        // objects that refer to them.  Declaration order is explicitly
        // irrelevant in MaaC.
        let objects: Vec<Object> = self
            .document
            .objects()
            .map(|(_, object)| object.clone())
            .collect();
        if let Some(project) = self
            .project_id
            .as_ref()
            .and_then(|id| self.document.object(id))
            .cloned()
        {
            self.validate_project(&project);
        }
        if self.allow_kits {
            for object in objects.iter().filter(|object| object.kind == "asset") {
                self.validate_deferred_object(object, std::slice::from_ref(&object.id));
            }
        }
        if self.allow_audio {
            for object in objects.iter().filter(|object| object.kind == "audio") {
                self.validate_deferred_object(object, std::slice::from_ref(&object.id));
            }
            self.collect_place_outputs(&objects);
        }
        for object in objects.iter().filter(|object| object.kind == "node") {
            self.validate_node(object, std::slice::from_ref(&object.id));
        }
        if let Some(project) = self
            .project_id
            .as_ref()
            .and_then(|id| self.document.object(id))
            .cloned()
        {
            self.validate_project_output(&project);
        }

        // Validate every object before resolving reachability.  A malformed
        // unused node/curve must never disappear merely because it is not
        // connected to project.output.
        for object in &objects {
            if object.kind == "project"
                || object.kind == "node"
                || (self.allow_kits && object.kind == "asset")
                || (self.allow_audio && object.kind == "audio")
            {
                continue;
            }
            self.validate_top_level_object(object);
        }
        self.validate_pattern_cycles();
        self.validate_connections();
        self.populate_reference_index();
    }

    fn validate_top_level_object(&mut self, object: &Object) {
        let path = vec![object.id.clone()];
        match object.kind.as_str() {
            "project" => {
                self.check_schema(
                    object,
                    &path,
                    &["score", "rate", "tempo", "meter"],
                    &[
                        "score", "rate", "tempo", "meter", "output", "tail", "seed", "requires",
                        "label",
                    ],
                    &[],
                );
                self.reject_children(object, &path);
            }
            "tempo" => self.validate_tempo(object, &path),
            "meter" => self.validate_meter(object, &path),
            "tuning" => self.validate_tuning(object, &path),
            "pattern" => self.validate_pattern(object, &path),
            "track" => self.validate_track(object, &path),
            "place" => self.validate_place(object, &path),
            "curve" => self.validate_curve(object, &path),
            "automation" => self.validate_automation(object, &path),
            "node" => self.validate_node(object, &path),
            "connect" => self.validate_connect(object, &path),
            "region" => self.validate_region(object, &path),
            "groove" => self.validate_groove(object, &path),
            "vary" => self.validate_vary(object, &path),
            "voicing" => self.validate_voicing(object, &path),
            "vibrato" => self.validate_vibrato(object, &path),
            "harmony" => self.validate_harmony(object, &path),
            "voicings" => self.validate_voicings(object, &path),
            "modulate" | "asset" | "audio" | "extension" | "hit" | "message" | "expression" => {
                self.validate_deferred_object(object, &path)
            }
            "note" | "chord" | "use" | "phrase" | "override" | "insert" => {
                self.check_schema(object, &path, &[], &[], &[]);
                let nesting_hint = match object.kind.as_str() {
                    "note" | "chord" | "use" | "phrase" => {
                        "place it inside a `pattern { ... }` block"
                    }
                    "override" | "insert" => "place it inside a `place { ... }` block",
                    _ => "place it inside its declaring parent block",
                };
                self.push(
                    DiagnosticCode::Capability,
                    format!(
                        "{} is only valid in its declared nesting location; hint: {nesting_hint}",
                        object.kind
                    ),
                    Some(object.kind_span),
                    path.clone(),
                    Vec::new(),
                );
            }
            _ => {
                self.check_schema(object, &path, &[], &[], &[]);
                self.push(
                    DiagnosticCode::UnknownKind,
                    format!("unknown top-level object kind {:?}", object.kind),
                    Some(object.kind_span),
                    path.clone(),
                    Vec::new(),
                );
            }
        }

        // Only the explicitly listed container objects consume children.  A
        // parser still preserves children on every object, so reject them
        // here for maps, routing, regions, and unknown/misplaced declarations
        // instead of silently dropping a malformed nested subtree.
        if !matches!(
            object.kind.as_str(),
            "project"
                | "pattern"
                | "track"
                | "place"
                | "modulate"
                | "asset"
                | "audio"
                | "extension"
                | "hit"
                | "message"
                | "expression"
        ) {
            self.reject_children(object, &path);
        }
    }

    fn check_schema(
        &mut self,
        object: &Object,
        path: &[String],
        required: &[&str],
        allowed: &[&str],
        _allowed_children: &[&str],
    ) {
        for required_name in required {
            if !object.fields.contains_key(*required_name) {
                self.push(
                    DiagnosticCode::Range,
                    format!("{} requires field `{required_name}`", object.kind),
                    Some(object.span),
                    path.to_vec(),
                    vec![(*required_name).to_owned()],
                );
            }
        }
        for (name, field) in &object.fields {
            if name == "label" {
                self.expect_string(field, path, "label");
                continue;
            }
            if !allowed.iter().any(|allowed_name| *allowed_name == name) {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("unknown field `{name}` on {}", object.kind),
                    Some(field.span),
                    path.to_vec(),
                    vec![name.clone()],
                );
            }
        }
    }

    /// How many diagnostics so far are about what a model holds. A reader
    /// keeps a model when this is the same before and after it reads.
    fn reported(&self) -> usize {
        self.diagnostics.len() - self.outside_models
    }

    /// `check_schema` against the fields the object's kind declares.
    fn check_declared(&mut self, object: &Object, path: &[String], fields: &[SourceField]) {
        let required: Vec<&str> = fields
            .iter()
            .filter(|field| field.is_required())
            .map(|field| field.name)
            .collect();
        let allowed: Vec<&str> = fields.iter().map(|field| field.name).collect();
        self.check_schema(object, path, &required, &allowed, &[]);
    }

    /// Report `message` as `E_RANGE` at `field` unless its value is `valid`.
    fn within(&mut self, valid: bool, message: &str, field: &Field, path: &[String]) -> bool {
        if !valid {
            self.push(
                DiagnosticCode::Range,
                message,
                Some(field.value.span),
                path.to_vec(),
                vec![field.name.clone()],
            );
        }
        valid
    }

    fn reject_children(&mut self, object: &Object, path: &[String]) {
        let children: Vec<Object> = object.children.values().cloned().collect();
        for child in &children {
            self.validate_misplaced_child(child, path);
        }
    }

    fn validate_misplaced_child(&mut self, child: &Object, parent_path: &[String]) {
        let path = child_path(parent_path, &child.id);
        if is_known_kind(&child.kind) {
            self.push(
                DiagnosticCode::Capability,
                format!(
                    "{} `{}` is not allowed inside this object",
                    child.kind, child.id
                ),
                Some(child.kind_span),
                path.clone(),
                Vec::new(),
            );
            self.check_schema(child, &path, &[], &[], &[]);
        } else {
            self.push(
                DiagnosticCode::UnknownKind,
                format!("unknown nested object kind {:?}", child.kind),
                Some(child.kind_span),
                path.clone(),
                Vec::new(),
            );
        }
        self.reject_children(child, &path);
    }

    fn validate_deferred_object(&mut self, object: &Object, path: &[String]) {
        let (required, allowed): (&[&str], &[&str]) = match object.kind.as_str() {
            "modulate" => (
                &["target", "from", "amount"],
                &["target", "from", "amount", "label"],
            ),
            // `validate_asset_shape` reports `path` or `hash` beside `builtin`.
            "asset" if object.fields.contains_key("builtin") => (
                &["kind", "builtin"],
                &["kind", "builtin", "path", "hash", "label"],
            ),
            "asset" => (
                &["kind", "path", "hash"],
                &[
                    "kind", "path", "hash", "format", "rate", "channels", "frames", "label",
                ],
            ),
            "audio" => (
                &["asset", "at", "source", "mode"],
                &[
                    "asset",
                    "at",
                    "source",
                    "mode",
                    "speed",
                    "reverse",
                    "gain",
                    "fade_in",
                    "fade_out",
                    "fade_shape",
                    "track",
                    "warp",
                    "processor",
                    "label",
                ],
            ),
            "extension" => (
                &["namespace", "schema", "render_affecting", "data"],
                &["namespace", "schema", "render_affecting", "data", "label"],
            ),
            "hit" => (
                &["at", "key"],
                &["at", "key", "velocity", "onset_offset", "order", "label"],
            ),
            "message" => (
                &["at", "protocol", "bytes"],
                &["at", "protocol", "bytes", "onset_offset", "order", "label"],
            ),
            "expression" => (&["kind"], &["kind", "curve", "vibrato", "label"]),
            _ => (&[], &["label"]),
        };
        self.check_schema(object, path, required, allowed, &[]);
        match object.kind.as_str() {
            "hit" => self.validate_hit_shape(object, path),
            "message" => self.validate_message_shape(object, path),
            "expression" => self.validate_expression_shape(object, path),
            "modulate" => self.validate_modulate_shape(object, path),
            "asset" => self.validate_asset_shape(object, path),
            "audio" => self.validate_audio_shape(object, path),
            "extension" => self.validate_extension_shape(object, path),
            _ => {}
        }
        self.reject_children(object, path);
        if self.allow_controls && object.kind == "modulate" && path.len() == 1 {
            return;
        }
        if self.allow_audio && object.kind == "audio" && path.len() == 1 {
            self.validate_audio_transport(object, path);
            return;
        }
        if self.allow_messages && object.kind == "message" && path.len() > 1 {
            return;
        }
        if self.allow_kits {
            if object.kind == "hit" && path.len() > 1 {
                return;
            }
            if object.kind == "asset"
                && object
                    .field("kind")
                    .and_then(|field| field.value.as_symbol())
                    == Some("audio")
            {
                self.validate_core_audio(object, path);
                return;
            }
        }
        let unsupported_extension = object.kind == "extension"
            && object
                .field("namespace")
                .and_then(|field| field.value.as_string())
                .is_some_and(|namespace| !crate::extensions::is_supported(namespace));
        if unsupported_extension {
            // Reported at its namespace by `validate_extension_shape`.
            return;
        }
        self.push(
            DiagnosticCode::Capability,
            format!(
                "{} is recognized but outside the foundation capability profile",
                object.kind
            ),
            Some(object.kind_span),
            path.to_vec(),
            Vec::new(),
        );
    }

    fn validate_project(&mut self, object: &Object) {
        let path = vec![object.id.clone()];
        self.check_schema(
            object,
            &path,
            &["score", "rate", "tempo", "meter"],
            &[
                "score", "rate", "tempo", "meter", "output", "tail", "seed", "requires", "label",
            ],
            &[],
        );
        self.reject_children(object, &path);
        self.project_meter = self.resolve_project_meter(object);
        let score = object.field("score").and_then(|field| {
            let items = match &field.value.kind {
                ValueKind::List(items) if items.len() == 2 => items,
                ValueKind::List(_) => {
                    self.push(
                        DiagnosticCode::Range,
                        "project.score must contain exactly two positions",
                        Some(field.value.span),
                        path.clone(),
                        vec!["score".into()],
                    );
                    return None;
                }
                _ => {
                    self.push(
                        DiagnosticCode::Unit,
                        "project.score must be a list of q positions",
                        Some(field.value.span),
                        path.clone(),
                        vec!["score".into()],
                    );
                    return None;
                }
            };
            let start = self.position_q(&items[0], &path, "score")?;
            let end = self.position_q(&items[1], &path, "score")?;
            if start >= end {
                self.push(
                    DiagnosticCode::Interval,
                    "project.score start must be before score end",
                    Some(field.value.span),
                    path.clone(),
                    vec!["score".into()],
                );
                return None;
            }
            Some((start, end))
        });
        self.project_score = score;

        if let Some(field) = object.field("rate") {
            if let Some(rate) = self.quantity(field, &[Unit::Hz], &path, "rate") {
                if rate <= BigRational::zero() || !is_integer(&rate) {
                    self.push(
                        DiagnosticCode::Range,
                        "project.rate must be a positive integer Hz value",
                        Some(field.value.span),
                        path.clone(),
                        vec!["rate".into()],
                    );
                }
                self.project_rate_hz = Some(rate);
            }
        }
        if let Some(field) = object.field("tempo") {
            self.expect_object_ref(field, "tempo", &["tempo"], &path);
        }
        if let Some(field) = object.field("meter") {
            self.expect_object_ref(field, "meter", &["meter"], &path);
        }
        if let Some(field) = object.field("tail") {
            if let Some(tail) = self.quantity(field, &[Unit::S, Unit::Ms], &path, "tail") {
                if tail < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "project.tail must be nonnegative",
                        Some(field.value.span),
                        path.clone(),
                        vec!["tail".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("seed") {
            if let Some(seed) = self.number(field, &path, "seed") {
                if seed < BigRational::zero() || !is_integer(&seed) {
                    self.push(
                        DiagnosticCode::Range,
                        "project.seed must be an unsigned 64-bit integer",
                        Some(field.value.span),
                        path.clone(),
                        vec!["seed".into()],
                    );
                } else if seed.numer().to_u64().is_none() {
                    self.push(
                        DiagnosticCode::Range,
                        "project.seed exceeds the unsigned 64-bit range",
                        Some(field.value.span),
                        path.clone(),
                        vec!["seed".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("requires") {
            if let ValueKind::List(items) = &field.value.kind {
                for item in items {
                    if let ValueKind::String(capability) = &item.kind {
                        if !crate::extensions::is_supported(capability) {
                            self.push(
                                DiagnosticCode::Capability,
                                format!(
                                    "unsupported required capability `{capability}`; hint: supported capabilities are \"maac.production/1\", \"maac.takes/1\", \"maac.takes/2\""
                                ),
                                Some(item.span),
                                path.clone(),
                                vec!["requires".into()],
                            );
                        }
                    }
                    if !matches!(item.kind, ValueKind::String(_)) {
                        self.push(
                            DiagnosticCode::Unit,
                            "project.requires entries must be exact identifier strings",
                            Some(item.span),
                            path.clone(),
                            vec!["requires".into()],
                        );
                    }
                }
            } else {
                self.push(
                    DiagnosticCode::Unit,
                    "project.requires must be a list",
                    Some(field.value.span),
                    path,
                    vec!["requires".into()],
                );
            }
        }
    }

    fn validate_project_output(&mut self, object: &Object) {
        let path = vec![object.id.clone()];
        if let Some(field) = object.field("output") {
            self.expect_port_ref(
                field,
                "output",
                Some(PortDirection::Output),
                Some(PortKind::Audio),
                &path,
            );
        }
    }

    fn validate_tempo(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &["points"], &["points", "label"], &[]);
        let Some(field) = object.field("points") else {
            return;
        };
        let ValueKind::List(points) = &field.value.kind else {
            self.push_type(field, path, "points", "a list of tempo points");
            return;
        };
        if points.is_empty() {
            self.push(
                DiagnosticCode::Tempo,
                "tempo.points must be nonempty",
                Some(field.value.span),
                path.to_vec(),
                vec!["points".into()],
            );
        }
        if points.len() > MAX_SOURCE_TEMPO_POINTS {
            self.push(
                DiagnosticCode::ResourceLimit,
                "tempo.points exceeds the source limit",
                Some(field.value.span),
                path.to_vec(),
                vec!["points".into()],
            );
        }
        let mut prev2: Option<(BigRational, BigRational, Option<&str>)> = None;
        let mut prev1: Option<(BigRational, BigRational, Option<&str>)> = None;
        for (index, point) in points.iter().enumerate() {
            let point_path = field_path(path, "points");
            let ValueKind::Tuple(items) = &point.kind else {
                self.push_type_value(point, &point_path, "tempo point tuple");
                continue;
            };
            if items.len() != 3 {
                self.push(
                    DiagnosticCode::Tempo,
                    "tempo points must be (q, bpm, shape)",
                    Some(point.span),
                    point_path.clone(),
                    vec![index.to_string()],
                );
                continue;
            }
            let Some(position) = self.quantity_at(
                &items[0],
                &[Unit::Q],
                &point_path,
                &[index.to_string()],
                "tempo point position",
            ) else {
                continue;
            };
            let Some(bpm) = self.quantity_at(
                &items[1],
                &[Unit::Bpm],
                &point_path,
                &[index.to_string()],
                "tempo BPM",
            ) else {
                continue;
            };
            if bpm <= BigRational::zero() {
                self.push(
                    DiagnosticCode::Tempo,
                    "tempo BPM must be positive",
                    Some(items[1].span),
                    point_path.clone(),
                    vec![index.to_string()],
                );
            }
            let shape = items[2].as_symbol();
            if let Some((ref p1_pos, ref p1_bpm, p1_shape)) = prev1 {
                if position < *p1_pos {
                    self.push(
                        DiagnosticCode::Tempo,
                        "tempo point positions must be strictly increasing",
                        Some(items[0].span),
                        point_path.clone(),
                        vec![index.to_string()],
                    );
                } else if position == *p1_pos {
                    let valid_jump = self.allow_ramps
                        && prev2.as_ref().is_some_and(|(p2_pos, _, p2_shape)| {
                            p2_pos < p1_pos && *p2_shape == Some("linear")
                        })
                        && p1_shape == Some("step")
                        && bpm != *p1_bpm;
                    if !valid_jump {
                        self.push(
                            DiagnosticCode::Tempo,
                            "tempo point positions must strictly increase unless jumping from a linear ramp's step end to a new BPM",
                            Some(items[0].span),
                            point_path.clone(),
                            vec![index.to_string()],
                        );
                    }
                }
            }
            prev2 = prev1;
            prev1 = Some((position, bpm, shape));
            if !matches!(shape, Some("step" | "linear")) {
                self.push(
                    DiagnosticCode::Tempo,
                    "tempo shape must be step or linear",
                    Some(items[2].span),
                    point_path.clone(),
                    vec![index.to_string()],
                );
            } else if shape == Some("linear") && !self.allow_ramps {
                self.push(
                    DiagnosticCode::Capability,
                    "linear tempo ramps are outside the foundation capability profile",
                    Some(items[2].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
            if index + 1 == points.len() && shape != Some("step") {
                self.push(
                    DiagnosticCode::Tempo,
                    "the final tempo point must use step shape",
                    Some(items[2].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
        }
    }

    fn validate_meter(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &["points"], &["points", "label"], &[]);
        let Some(field) = object.field("points") else {
            return;
        };
        let ValueKind::List(points) = &field.value.kind else {
            self.push_type(field, path, "points", "a list of meter points");
            return;
        };
        if points.is_empty() {
            self.push(
                DiagnosticCode::Range,
                "meter.points must be nonempty",
                Some(field.value.span),
                path.to_vec(),
                vec!["points".into()],
            );
            return;
        }
        let mut previous: Option<BigRational> = None;
        let mut previous_meter: Option<(BigRational, BigRational, BigRational)> = None;
        for (index, point) in points.iter().enumerate() {
            let point_path = field_path(path, "points");
            let ValueKind::Tuple(items) = &point.kind else {
                self.push_type_value(point, &point_path, "meter point tuple");
                continue;
            };
            if items.len() != 3 {
                self.push(
                    DiagnosticCode::Range,
                    "meter points must be (q, numerator, denominator)",
                    Some(point.span),
                    point_path.clone(),
                    vec![index.to_string()],
                );
                continue;
            }
            let Some(position) = self.quantity_at(
                &items[0],
                &[Unit::Q],
                &point_path,
                &[index.to_string()],
                "meter point position",
            ) else {
                continue;
            };
            if index == 0 && !position.is_zero() {
                self.push(
                    DiagnosticCode::MeterBoundary,
                    "the first meter point must be at 0q",
                    Some(items[0].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
            if let Some(previous) = &previous {
                if position <= *previous {
                    self.push(
                        DiagnosticCode::MeterBoundary,
                        "meter point positions must be strictly increasing",
                        Some(items[0].span),
                        path.to_vec(),
                        vec!["points".into()],
                    );
                }
            }
            previous = Some(position.clone());
            let Some(numerator) = self.integer_at(
                &items[1],
                &point_path,
                &[index.to_string()],
                "meter numerator",
            ) else {
                continue;
            };
            let Some(denominator) = self.integer_at(
                &items[2],
                &point_path,
                &[index.to_string()],
                "meter denominator",
            ) else {
                continue;
            };
            if numerator <= BigRational::zero()
                || denominator <= BigRational::zero()
                || !is_integer(&numerator)
                || !is_integer(&denominator)
            {
                self.push(
                    DiagnosticCode::Range,
                    "meter numerator and denominator must be positive integers",
                    Some(point.span),
                    path.to_vec(),
                    vec!["points".into(), index.to_string()],
                );
            } else if !denominator
                .numer()
                .to_u64()
                .is_some_and(|value| value <= 1024 && value.is_power_of_two())
            {
                self.push(
                    DiagnosticCode::Range,
                    "meter denominator must be a power of two <= 1024",
                    Some(items[2].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            } else {
                if let Some((previous_position, previous_numerator, previous_denominator)) =
                    &previous_meter
                {
                    if position > *previous_position {
                        let bar_length = previous_numerator
                            * BigRational::from_integer(BigInt::from(4))
                            / previous_denominator;
                        let bars = (position.clone() - previous_position) / bar_length;
                        if !is_integer(&bars) {
                            self.push(
                                DiagnosticCode::MeterBoundary,
                                "meter changes must occur on a preceding-meter bar boundary",
                                Some(items[0].span),
                                path.to_vec(),
                                vec!["points".into()],
                            );
                        }
                    }
                }
                previous_meter = Some((position, numerator, denominator));
            }
        }
    }

    fn validate_tuning(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["period", "steps", "reference_index", "reference_frequency"],
            &[
                "period",
                "steps",
                "reference_index",
                "reference_frequency",
                "label",
            ],
            &[],
        );
        let period_value = if let Some(field) = object.field("period") {
            let Some(period) = self.quantity(field, &[Unit::Ct], path, "period") else {
                return;
            };
            if period <= BigRational::zero() {
                self.push(
                    DiagnosticCode::Range,
                    "tuning.period must be positive",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["period".into()],
                );
            }
            Some(period)
        } else {
            None
        };
        if let Some(field) = object.field("steps") {
            let ValueKind::List(items) = &field.value.kind else {
                self.push_type(field, path, "steps", "a list of cents");
                return;
            };
            if items.is_empty() {
                self.push(
                    DiagnosticCode::Range,
                    "tuning.steps must be nonempty",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["steps".into()],
                );
            }
            let mut previous: Option<BigRational> = None;
            for (index, item) in items.iter().enumerate() {
                let Some(value) = self.quantity_at(
                    item,
                    &[Unit::Ct],
                    path,
                    &["steps".into(), index.to_string()],
                    "tuning step",
                ) else {
                    continue;
                };
                if index == 0 && !value.is_zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "tuning.steps must begin at 0ct",
                        Some(item.span),
                        path.to_vec(),
                        vec!["steps".into()],
                    );
                }
                if let Some(period) = &period_value {
                    if value >= *period {
                        self.push(
                            DiagnosticCode::Range,
                            "tuning.steps must remain below tuning.period",
                            Some(item.span),
                            path.to_vec(),
                            vec!["steps".into()],
                        );
                    }
                }
                if let Some(previous) = &previous {
                    if value <= *previous {
                        self.push(
                            DiagnosticCode::Range,
                            "tuning.steps must be strictly increasing",
                            Some(item.span),
                            path.to_vec(),
                            vec!["steps".into()],
                        );
                    }
                }
                previous = Some(value);
            }
        }
        if let Some(field) = object.field("reference_index") {
            self.integer(field, path, "reference_index");
        }
        if let Some(field) = object.field("reference_frequency") {
            if let Some(value) =
                self.quantity(field, &[Unit::Hz, Unit::KHz], path, "reference_frequency")
            {
                if value <= BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "tuning.reference_frequency must be positive",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["reference_frequency".into()],
                    );
                }
            }
        }
    }

    fn validate_pattern(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &["length"], &["length", "label"], &[]);
        let length = object
            .field("length")
            .and_then(|field| self.quantity(field, &[Unit::Q], path, "length"));
        if let Some(length) = &length {
            if length <= &BigRational::zero() {
                self.push(
                    DiagnosticCode::Range,
                    "pattern.length must be positive",
                    object.field("length").map(|field| field.value.span),
                    path.to_vec(),
                    vec!["length".into()],
                );
            }
        }
        // Notes in succession (§9): `at = after(id, rest)`.
        let (placed, errors) = crate::succession::resolve(object);
        for error in errors {
            self.push(
                error.code,
                error.message,
                Some(error.span),
                child_path(path, &error.child),
                vec!["at".into()],
            );
        }
        let children: Vec<Object> = object.children.values().cloned().collect();
        for child in &children {
            let child_path = child_path(path, &child.id);
            match child.kind.as_str() {
                "note" => self.validate_note(child, &child_path),
                "chord" => self.validate_chord(child, &child_path),
                "use" => self.validate_use(child, &child_path),
                "phrase" => self.validate_phrase(child, &child_path),
                "hit" | "message" => self.validate_deferred_object(child, &child_path),
                "audio" if self.allow_audio => self.validate_pattern_audio(child, &child_path),
                _ => self.validate_misplaced_child(child, path),
            }
            if let Some(length) = &length {
                // Pattern-local onsets are q-only; `bar` is reported by the
                // child's own validator, never lowered through the meter here.
                let written = child
                    .field("at")
                    .filter(|field| matches!(field.value.kind, ValueKind::Quantity { .. }))
                    .and_then(|field| self.position_q_value(&field.value, &child_path, "at"));
                if let Some(at) = written.or_else(|| placed.get(&child.id).cloned()) {
                    if at >= *length {
                        self.push(
                            DiagnosticCode::Interval,
                            "pattern child onset must be before pattern length",
                            child.field("at").map(|field| field.value.span),
                            child_path,
                            vec!["at".into()],
                        );
                    }
                }
            }
        }
    }

    fn validate_note(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["at", "dur", "pitch"],
            &[
                "at",
                "dur",
                "pitch",
                "velocity",
                "release_velocity",
                "onset_offset",
                "release_offset",
                "order",
                "label",
                "slur",
                "slide",
            ],
            &[],
        );
        self.validate_note_gate(object, path);
        self.validate_join_fields(object, path);
        self.validate_note_pitch(object, path);
        self.validate_unit_range_field(
            object,
            path,
            "velocity",
            BigRational::zero(),
            BigRational::one(),
        );
        self.validate_unit_range_field(
            object,
            path,
            "release_velocity",
            BigRational::zero(),
            BigRational::one(),
        );
        self.validate_seconds(object, path, "onset_offset");
        self.validate_seconds(object, path, "release_offset");
        self.validate_note_rest(object, path);
    }

    /// A chord leaf: simultaneous notes sharing one onset and gate. Per-note
    /// fields are one value for every member or a list with one per pitch.
    fn validate_chord(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["at", "dur"],
            &[
                "at",
                "dur",
                "pitches",
                "voicing",
                "harmony_offset",
                "top",
                "bottom",
                "pick",
                "velocity",
                "release_velocity",
                "onset_offset",
                "release_offset",
                "order",
                "strum",
                "stagger",
                "tilt",
                "label",
                "slur",
                "slide",
            ],
            &[],
        );
        self.validate_note_gate(object, path);
        self.validate_join_fields(object, path);
        self.validate_strum(object, path);
        self.validate_quantity_field(object, path, "harmony_offset", &[Unit::Q]);
        if let Some(field) = object.field("harmony_offset") {
            if object.field("pitches").is_some() || object.field("voicing").is_some() {
                self.push(
                    DiagnosticCode::Range,
                    "chord.harmony_offset cannot sit beside `pitches` or `voicing`",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["harmony_offset".into()],
                );
            }
        }
        let members = self.validate_played(object, path);
        if let Some(members) = members {
            self.validate_tilt(object, path, members);
        }
        for name in [
            "velocity",
            "release_velocity",
            "onset_offset",
            "release_offset",
        ] {
            let Some(field) = object.field(name) else {
                continue;
            };
            let values: Vec<&Value> = match &field.value.kind {
                ValueKind::List(items) => {
                    if members.is_some_and(|members| members != items.len()) {
                        self.push(
                            DiagnosticCode::Range,
                            format!("chord.{name} must have one entry per pitch"),
                            Some(field.value.span),
                            path.to_vec(),
                            vec![name.into()],
                        );
                    }
                    items.iter().collect()
                }
                _ => vec![&field.value],
            };
            for value in values {
                if name.ends_with("velocity") {
                    self.validate_unit_range_value(
                        value,
                        path,
                        name,
                        BigRational::zero(),
                        BigRational::one(),
                    );
                } else {
                    self.validate_seconds_value(value, path, name);
                }
            }
        }
        self.validate_note_rest(object, path);
    }

    /// A vibrato's cycle curve: normalized, dimensionless, `step` or `linear`,
    /// and ending on the value it starts with so that cycles join. Returns
    /// whether curve `id` is one.
    fn validate_cycle(&mut self, id: &str, field: &Field, path: &[String]) -> bool {
        let Some(curve) = self.document.object(id) else {
            return false;
        };
        let clock = curve.field("clock").and_then(|f| f.value.as_symbol());
        let points: Vec<Value> = match curve.field("points").map(|f| &f.value.kind) {
            Some(ValueKind::List(points)) => points.clone(),
            _ => Vec::new(),
        };
        let mut problems: Vec<(DiagnosticCode, String)> = Vec::new();
        if clock.is_some_and(|clock| clock != "normalized") {
            problems.push((
                DiagnosticCode::Unit,
                format!("cycle curve `{id}` must use the normalized clock"),
            ));
        }
        let mut values = Vec::new();
        for point in &points {
            let ValueKind::Tuple(items) = &point.kind else {
                continue;
            };
            match items.get(1).map(|value| &value.kind) {
                Some(ValueKind::Number(value)) => values.push(value.clone()),
                Some(_) => {
                    problems.push((
                        DiagnosticCode::Unit,
                        format!("cycle curve `{id}` values must be dimensionless numbers"),
                    ));
                    values.clear();
                    break;
                }
                None => {}
            }
            if items.get(2).and_then(Value::as_symbol) == Some("exponential") {
                problems.push((
                    DiagnosticCode::Range,
                    format!("cycle curve `{id}` must use step or linear segments"),
                ));
            }
        }
        if values.len() == points.len() && values.first() != values.last() {
            problems.push((
                DiagnosticCode::Range,
                format!("cycle curve `{id}` must end on the value it starts with"),
            ));
        }
        let cycle = problems.is_empty();
        for (code, message) in problems {
            self.push(
                code,
                message,
                Some(field.value.span),
                path.to_vec(),
                vec!["shape".into()],
            );
        }
        cycle
    }

    /// The nonnegative onset and positive gate shared by notes and chords.
    fn validate_note_gate(&mut self, object: &Object, path: &[String]) {
        // A note in succession is placed, and checked, with its pattern.
        if let Some(field) = object
            .field("at")
            .filter(|_| !crate::succession::follows(object))
        {
            if let Some(value) = self.quantity(field, &[Unit::Q], path, "at") {
                if value < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "note.at must be nonnegative",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["at".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("dur") {
            if let Some(value) = self.quantity(field, &[Unit::Q], path, "dur") {
                if value <= BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "note.dur must be positive",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["dur".into()],
                    );
                }
            }
        }
    }

    /// `order` and the expression children shared by notes and chords.
    fn validate_note_rest(&mut self, object: &Object, path: &[String]) {
        self.validate_order(object, path);
        let children: Vec<Object> = object.children.values().cloned().collect();
        let mut expression_kinds = std::collections::HashSet::new();
        for child in &children {
            let child_path = child_path(path, &child.id);
            if child.kind == "expression" {
                if let Some(kind) = child.field("kind").and_then(|f| f.value.as_symbol()) {
                    if !expression_kinds.insert(kind) {
                        self.push(
                            DiagnosticCode::Range,
                            "duplicate note expression kind",
                            Some(child.span),
                            child_path.clone(),
                            Vec::new(),
                        );
                    }
                }
                if matches!(
                    child.field("kind").and_then(|f| f.value.as_symbol()),
                    Some("pitch" | "gain" | "timbre" | "pressure")
                ) {
                    self.check_schema(
                        child,
                        &child_path,
                        &["kind"],
                        &["kind", "curve", "vibrato", "label"],
                        &[],
                    );
                    self.validate_expression_shape(child, &child_path);
                    self.reject_children(child, &child_path);
                } else {
                    self.validate_deferred_object(child, &child_path);
                }
            } else {
                self.validate_misplaced_child(child, path);
            }
        }
    }

    fn validate_use(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["pattern", "at"],
            &[
                "pattern",
                "at",
                "count",
                "stretch",
                "transpose",
                "boundary",
                "voicing",
                "harmony",
                "voicings",
                "harmony_offset",
                "velocity_ramp",
                "articulation",
                "label",
            ],
            &[],
        );
        if let Some(field) = object.field("pattern") {
            self.expect_object_ref(field, "pattern", &["pattern"], path);
        }
        self.validate_supply(object, path);
        self.validate_velocity_ramp(object, path);
        self.validate_articulation_field(object, path, None);
        let mut at = None;
        if let Some(field) = object.field("at") {
            if let Some(value) = self.quantity(field, &[Unit::Q], path, "at") {
                if value < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "use.at must be nonnegative",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["at".into()],
                    );
                } else {
                    at = Some(value);
                }
            }
        }
        self.validate_positive_integer_field(object, path, "count");
        self.validate_positive_dimensionless_field(object, path, "stretch");
        self.validate_quantity_field(object, path, "transpose", &[Unit::Ct]);
        self.validate_enum_field(object, path, "boundary", &["spill", "cut"]);
        self.validate_use_fits(object, path, at.as_ref());
        self.reject_children(object, path);
    }

    fn validate_place(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["pattern", "track", "at"],
            &[
                "pattern",
                "track",
                "at",
                "count",
                "stretch",
                "transpose",
                "boundary",
                "groove",
                "vary",
                "voicing",
                "harmony",
                "voicings",
                "harmony_offset",
                "velocity_ramp",
                "articulation",
                "label",
            ],
            &[],
        );
        if let Some(field) = object.field("pattern") {
            self.expect_object_ref(field, "pattern", &["pattern"], path);
        }
        if let Some(field) = object.field("track") {
            self.expect_object_ref(field, "track", &["track"], path);
        }
        if let Some(field) = object.field("groove") {
            self.expect_object_ref(field, "groove", &["groove"], path);
        }
        if let Some(field) = object.field("vary") {
            self.expect_object_ref(field, "vary", &["vary"], path);
        }
        self.validate_supply(object, path);
        self.validate_velocity_ramp(object, path);
        let target_node = self.place_target_node_id(object);
        self.validate_articulation_field(object, path, target_node.as_deref());
        let mut at = None;
        if let Some(field) = object.field("at") {
            if let Some(value) = self.position_q_value(&field.value, path, "at") {
                let outside = self
                    .project_score
                    .as_ref()
                    .is_some_and(|(start, end)| value < *start || value >= *end);
                if outside {
                    self.push(
                        DiagnosticCode::Interval,
                        "place.at must fall inside project.score",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["at".into()],
                    );
                } else {
                    at = Some(value);
                }
            }
        }
        self.validate_positive_integer_field(object, path, "count");
        self.validate_positive_dimensionless_field(object, path, "stretch");
        self.validate_quantity_field(object, path, "transpose", &[Unit::Ct]);
        self.validate_enum_field(object, path, "boundary", &["spill", "cut"]);
        self.validate_place_fits(object, path, at.as_ref());
        self.validate_place_target(object, path);
        self.validate_place_destination(object, path);
        let children: Vec<Object> = object.children.values().cloned().collect();
        for child in &children {
            let child_path = child_path(path, &child.id);
            match child.kind.as_str() {
                "override" => self.validate_override(child, &child_path),
                "insert" => self.validate_insert(child, &child_path),
                "automation" => self.validate_place_automation(child, &child_path),
                _ => self.validate_misplaced_child(child, path),
            }
        }
    }

    fn validate_velocity_ramp(&mut self, object: &Object, path: &[String]) {
        let Some(field) = object.field("velocity_ramp") else {
            return;
        };
        let ValueKind::Tuple(items) = &field.value.kind else {
            self.push(
                DiagnosticCode::Unit,
                "velocity_ramp must be a two-number tuple `(from, to)`",
                Some(field.value.span),
                path.to_vec(),
                vec!["velocity_ramp".into()],
            );
            return;
        };
        if items.len() != 2 {
            self.push(
                DiagnosticCode::Unit,
                "velocity_ramp must have exactly two dimensionless endpoints `(from, to)`",
                Some(field.value.span),
                path.to_vec(),
                vec!["velocity_ramp".into()],
            );
            return;
        }
        let max_scale = BigRational::from_integer(4.into());
        for item in items {
            let ValueKind::Number(value) = &item.kind else {
                self.push(
                    DiagnosticCode::Unit,
                    "velocity_ramp endpoints must be dimensionless numbers",
                    Some(item.span),
                    path.to_vec(),
                    vec!["velocity_ramp".into()],
                );
                return;
            };
            if value < &BigRational::zero() || value > &max_scale {
                self.push(
                    DiagnosticCode::Range,
                    "velocity_ramp endpoints must be from 0 to 4",
                    Some(item.span),
                    path.to_vec(),
                    vec!["velocity_ramp".into()],
                );
                return;
            }
        }
    }

    fn place_target_node_id(&self, place: &Object) -> Option<String> {
        let track_id = match &place.field("track")?.value.kind {
            ValueKind::Reference(reference)
                if reference.path.len() == 1 && reference.port.is_none() =>
            {
                &reference.path[0]
            }
            _ => return None,
        };
        let track = self.document.object(track_id)?;
        if track.kind != "track" {
            return None;
        }
        match &track.field("target")?.value.kind {
            ValueKind::Reference(reference) if reference.path.len() == 1 => {
                Some(reference.path[0].clone())
            }
            _ => None,
        }
    }

    fn validate_articulation_field(
        &mut self,
        object: &Object,
        path: &[String],
        target_node: Option<&str>,
    ) {
        let Some(field) = object.field("articulation") else {
            return;
        };
        let Some(name) = self.expect_string(field, path, "articulation") else {
            return;
        };
        if name.trim().is_empty() {
            self.push(
                DiagnosticCode::Range,
                "articulation must be a non-empty string",
                Some(field.value.span),
                path.to_vec(),
                vec!["articulation".into()],
            );
            return;
        }
        if let Some(node_id) = target_node {
            let declared = if let Some(inst) = self.instrument_nodes.get(node_id) {
                inst.articulations.contains(&name)
            } else if let Some(artics) = self.core_node_articulations.get(node_id) {
                artics.contains(&name)
            } else if self.nodes.contains_key(node_id) {
                false
            } else {
                // Unknown target node is already diagnosed by track validation.
                true
            };
            if !declared {
                self.push(
                    DiagnosticCode::Reference,
                    format!(
                        "unknown articulation `{name}` on node `{node_id}`; declare `articulation {name} {{ ... }}` on the node or its instrument"
                    ),
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["articulation".into()],
                );
            }
        }
    }

    /// An automation in a placement (§12): `at` is a musical offset from the
    /// placement, or from the event that `event` names, and may be negative.
    fn validate_place_automation(&mut self, object: &Object, path: &[String]) {
        self.reject_children(object, path);
        self.check_schema(
            object,
            path,
            &["target", "curve"],
            &["target", "curve", "at", "event", "label"],
            &[],
        );
        if let Some(field) = object.field("event") {
            self.expect_string(field, path, "event");
        }
        if let Some(field) = object.field("at") {
            self.quantity(field, &[Unit::Q], path, "at");
        }
        let target = object
            .field("target")
            .and_then(|field| self.expect_parameter_ref(field, path, Writer::Automation));
        if let Some(field) = object.field("curve") {
            let clock = self
                .expect_object_ref(field, "curve", &["curve"], path)
                .and_then(|target| match target {
                    ReferenceTarget::Object { id, .. } => self.document.object(&id),
                    _ => None,
                })
                .and_then(|curve| curve.field("clock"))
                .and_then(|field| field.value.as_symbol());
            if clock == Some("normalized") {
                self.push(
                    DiagnosticCode::Capability,
                    "normalized curves cannot be automation; hint: use clock = score or clock = seconds for automation curves (clock = normalized is for per-note expression)",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["curve".into()],
                );
            }
        }
        if let Some(target) = target {
            self.check_curve_target_units(object, path, target);
        }
    }

    fn validate_override(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["event"],
            &["event", "set", "delete", "label"],
            &[],
        );
        if let Some(field) = object.field("event") {
            self.expect_string(field, path, "event");
        }
        let has_set = object.field("set").is_some();
        let has_delete = object.field("delete").is_some();
        if has_set == has_delete {
            self.push(
                DiagnosticCode::Range,
                "override requires exactly one of set or delete",
                Some(object.span),
                path.to_vec(),
                Vec::new(),
            );
        }
        if let Some(field) = object.field("set") {
            self.validate_override_record(field, path);
        }
        if let Some(field) = object.field("delete") {
            if !matches!(field.value.kind, ValueKind::Boolean(true)) {
                self.push(
                    DiagnosticCode::Range,
                    "override.delete must be true",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["delete".into()],
                );
            }
        }
        self.reject_children(object, path);
    }

    fn validate_override_record(&mut self, field: &Field, path: &[String]) {
        let ValueKind::Record(fields) = &field.value.kind else {
            self.push_type(field, path, "set", "a record");
            return;
        };
        // §23: replacements report at `["set", name]`; `push` moves the
        // trailing `set` into the field path.
        let set_path = field_path(path, "set");
        for (name, replacement) in fields {
            // Which kind the override names shows at its occurrence; here a
            // field is one that some kind this source may hold takes.
            let kinds = [
                (true, Replaced::Note),
                (self.allow_kits, Replaced::Hit),
                (self.allow_messages, Replaced::Message),
                (self.allow_audio, Replaced::Audio),
            ];
            if !kinds
                .iter()
                .any(|(held, kind)| *held && kind.refusal(name).is_none())
            {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("override.set cannot replace `{name}`"),
                    Some(replacement.span),
                    path.to_vec(),
                    vec!["set".into(), name.clone()],
                );
                continue;
            }
            match name.as_str() {
                "key" | "protocol" => {
                    self.expect_string(replacement, &set_path, name);
                }
                "bytes" => {
                    let ValueKind::List(items) = &replacement.value.kind else {
                        self.push_type_value(
                            &replacement.value,
                            &field_path(&set_path, name),
                            "a list of byte integers",
                        );
                        continue;
                    };
                    for (index, item) in items.iter().enumerate() {
                        let at = ["set".to_owned(), "bytes".to_owned(), index.to_string()];
                        if let Some(value) = self.integer_at(item, path, &at, "message byte") {
                            if value < BigRational::zero()
                                || value > BigRational::from_integer(BigInt::from(255))
                            {
                                self.push(
                                    DiagnosticCode::Range,
                                    "message bytes must be in 0..255",
                                    Some(item.span),
                                    path.to_vec(),
                                    vec!["set".into(), "bytes".into()],
                                );
                            }
                        }
                    }
                }
                "at" | "dur" => {
                    if let Some(value) =
                        self.quantity_value(&replacement.value, &[Unit::Q], &set_path, name)
                    {
                        if name == "dur" && value <= BigRational::zero()
                            || name == "at" && value < BigRational::zero()
                        {
                            self.push(
                                DiagnosticCode::Range,
                                format!("override.set.{name} is outside its valid range"),
                                Some(replacement.value.span),
                                path.to_vec(),
                                vec!["set".into(), name.clone()],
                            );
                        }
                    }
                }
                "velocity" | "release_velocity" => self.validate_unit_range_value(
                    &replacement.value,
                    &set_path,
                    name,
                    BigRational::zero(),
                    BigRational::one(),
                ),
                "onset_offset" | "release_offset" => {
                    self.validate_seconds_value(&replacement.value, &set_path, name);
                }
                "gain"
                    if self
                        .number_value(&replacement.value, &set_path, name)
                        .is_some_and(|gain| gain < BigRational::zero()) =>
                {
                    self.push(
                        DiagnosticCode::Range,
                        "override.set.gain must be nonnegative",
                        Some(replacement.value.span),
                        path.to_vec(),
                        vec!["set".into(), name.clone()],
                    );
                }
                "fade_in" | "fade_out"
                    if self
                        .quantity_value(&replacement.value, &[Unit::S, Unit::Ms], &set_path, name)
                        .is_some_and(|fade| fade < BigRational::zero()) =>
                {
                    self.push(
                        DiagnosticCode::Range,
                        format!("override.set.{name} must be nonnegative"),
                        Some(replacement.value.span),
                        path.to_vec(),
                        vec!["set".into(), name.clone()],
                    );
                }
                "fade_shape"
                    if !matches!(
                        replacement.value.as_symbol(),
                        Some("linear" | "equal_power")
                    ) =>
                {
                    self.push(
                        DiagnosticCode::Range,
                        "override.set.fade_shape must be linear or equal_power",
                        Some(replacement.value.span),
                        path.to_vec(),
                        vec!["set".into(), name.clone()],
                    );
                }
                "order" => self.validate_set_order(&replacement.value, path),
                "pitch" => self.validate_override_pitch(&replacement.value, path, &set_path),
                "label" if !matches!(replacement.value.kind, ValueKind::String(_)) => {
                    self.push_type_value(
                        &replacement.value,
                        &field_path(&set_path, name),
                        "string label",
                    );
                }
                "label" => {}
                _ => {}
            }
        }
    }

    fn validate_insert(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &[], &["label"], &[]);
        if object.children.len() != 1 {
            self.push(
                DiagnosticCode::Range,
                "insert must contain exactly one note, hit, message, or audio leaf",
                Some(object.span),
                path.to_vec(),
                Vec::new(),
            );
        }
        let children: Vec<Object> = object.children.values().cloned().collect();
        for child in &children {
            let child_path = child_path(path, &child.id);
            if let Some(field) = child
                .field("at")
                .filter(|_| crate::succession::follows(child))
            {
                self.push(
                    DiagnosticCode::Range,
                    "an inserted leaf has no note before it to follow",
                    Some(field.value.span),
                    child_path.clone(),
                    vec!["at".into()],
                );
            }
            match child.kind.as_str() {
                "note" => self.validate_note(child, &child_path),
                "hit" | "message" => self.validate_deferred_object(child, &child_path),
                "audio" if self.allow_audio => self.validate_pattern_audio(child, &child_path),
                _ => self.validate_misplaced_child(child, path),
            }
        }
    }

    fn validate_curve(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["clock", "points"],
            &["clock", "points", "label"],
            &[],
        );
        let clock = object.field("clock").and_then(|field| {
            let Some(clock) = field.value.as_symbol() else {
                self.push_type(field, path, "clock", "score, seconds, or normalized");
                return None;
            };
            if !matches!(clock, "score" | "seconds" | "normalized") {
                self.push(
                    DiagnosticCode::Range,
                    "curve.clock must be score, seconds, or normalized",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["clock".into()],
                );
                return None;
            }
            Some(clock)
        });
        let Some(field) = object.field("points") else {
            return;
        };
        let ValueKind::List(points) = &field.value.kind else {
            self.push_type(field, path, "points", "a list of curve points");
            return;
        };
        if points.is_empty() {
            self.push(
                DiagnosticCode::Range,
                "curve.points must be nonempty",
                Some(field.value.span),
                path.to_vec(),
                vec!["points".into()],
            );
            return;
        }
        if points.len() > MAX_SOURCE_CURVE_POINTS {
            self.push(
                DiagnosticCode::ResourceLimit,
                "curve.points exceeds the source limit",
                Some(field.value.span),
                path.to_vec(),
                vec!["points".into()],
            );
        }
        let mut previous: Option<BigRational> = None;
        let mut value_dimension: Option<Option<CurveDimension>> = None;
        for (index, point) in points.iter().enumerate() {
            let ValueKind::Tuple(items) = &point.kind else {
                self.push_type_value(point, path, "curve point tuple");
                continue;
            };
            if items.len() != 3 {
                self.push(
                    DiagnosticCode::Range,
                    "curve points must be (position, value, shape)",
                    Some(point.span),
                    path.to_vec(),
                    vec!["points".into()],
                );
                continue;
            }
            let at = ["points".to_owned(), index.to_string()];
            let position = match clock {
                Some("score") => {
                    self.quantity_at(&items[0], &[Unit::Q], path, &at, "curve position")
                }
                Some("seconds") => {
                    self.quantity_at(&items[0], &[Unit::S, Unit::Ms], path, &at, "curve position")
                }
                Some("normalized") => self.number_at(&items[0], path, &at, "curve position"),
                _ => None,
            };
            if let Some(position) = position {
                if index == 0 && !position.is_zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "the first curve position must be zero",
                        Some(items[0].span),
                        path.to_vec(),
                        vec!["points".into()],
                    );
                }
                if let Some(previous) = &previous {
                    if position <= *previous {
                        self.push(
                            DiagnosticCode::Range,
                            "curve positions must be strictly increasing",
                            Some(items[0].span),
                            path.to_vec(),
                            vec!["points".into()],
                        );
                    }
                }
                previous = Some(position.clone());
                if clock == Some("normalized")
                    && index + 1 == points.len()
                    && position != BigRational::one()
                {
                    self.push(
                        DiagnosticCode::Range,
                        "normalized curves must end at 1",
                        Some(items[0].span),
                        path.to_vec(),
                        vec!["points".into()],
                    );
                }
            }
            let dimension = value_dimension_of(&items[1]);
            if dimension.is_none() {
                self.push(
                    DiagnosticCode::Unit,
                    "curve point values must be numeric or explicitly unit-valued",
                    Some(items[1].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
            match value_dimension {
                None => value_dimension = Some(dimension),
                Some(None) if dimension.is_some() => value_dimension = Some(dimension),
                Some(Some(previous_dimension))
                    if dimension.is_some_and(|current| current != previous_dimension) =>
                {
                    self.push(
                        DiagnosticCode::Unit,
                        "curve point values must use one compatible unit",
                        Some(items[1].span),
                        path.to_vec(),
                        vec!["points".into()],
                    );
                }
                _ => {}
            }
            let Some(shape) = items[2].as_symbol() else {
                self.push_type_value(&items[2], path, "curve interpolation shape");
                continue;
            };
            if !matches!(shape, "step" | "linear" | "exponential") {
                self.push(
                    DiagnosticCode::Range,
                    "curve shape must be step, linear, or exponential",
                    Some(items[2].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
            if index + 1 == points.len() && shape != "step" {
                self.push(
                    DiagnosticCode::Range,
                    "the final curve shape must be step",
                    Some(items[2].span),
                    path.to_vec(),
                    vec!["points".into()],
                );
            }
            if shape == "exponential" {
                if matches!(
                    dimension,
                    Some(CurveDimension::Decibels | CurveDimension::Cents)
                ) {
                    self.push(
                        DiagnosticCode::Range,
                        "exponential interpolation is forbidden for dB and cents curves",
                        Some(items[2].span),
                        path.to_vec(),
                        vec!["points".into()],
                    );
                }
                if index + 1 < points.len() {
                    if let (Some(start), Some(end)) = (
                        numeric_value(&items[1]),
                        numeric_value(&points[index + 1].tuple_item(1)),
                    ) {
                        if start <= BigRational::zero() || end <= BigRational::zero() {
                            self.push(
                                DiagnosticCode::Range,
                                "exponential curve endpoints must be positive",
                                Some(point.span),
                                path.to_vec(),
                                vec!["points".into()],
                            );
                        }
                    }
                }
            }
        }
    }

    fn validate_automation(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["target", "curve", "at"],
            &["target", "curve", "at", "label"],
            &[],
        );
        let target = object
            .field("target")
            .and_then(|field| self.expect_parameter_ref(field, path, Writer::Automation));
        let curve_clock = object.field("curve").and_then(|field| {
            let target = self.expect_object_ref(field, "curve", &["curve"], path);
            target
                .and_then(|target| {
                    self.document.object(match &target {
                        ReferenceTarget::Object { id, .. } => id.as_str(),
                        _ => "",
                    })
                })
                .and_then(|curve| curve.field("clock"))
                .and_then(|field| field.value.as_symbol())
        });
        if let Some(field) = object.field("at") {
            match curve_clock {
                Some("score") => {
                    self.position_q_value(&field.value, path, "at");
                }
                Some("seconds") => match field.value.kind {
                    ValueKind::Call { .. } => {
                        self.position_q_value(&field.value, path, "at");
                    }
                    _ => {
                        self.quantity(field, &[Unit::Q, Unit::S, Unit::Ms], path, "at");
                    }
                },
                Some("normalized") => self.push(
                    DiagnosticCode::Capability,
                    "normalized curves cannot be global automation; hint: use clock = score or clock = seconds for automation curves (clock = normalized is for per-note expression)",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["curve".into()],
                ),
                _ => {}
            }
        }
        if let Some(target) = target {
            self.check_curve_target_units(object, path, target);
        }
    }

    fn validate_node(&mut self, object: &Object, path: &[String]) {
        if self.allow_controls
            && object
                .field("type")
                .and_then(|f| f.value.as_string())
                .is_some_and(|kind| matches!(kind, "core.lfo/1" | "core.constant/1"))
        {
            self.validate_control_node(object, path);
            return;
        }

        if let Some(instrument) = self.instrument_nodes.get(&object.id).cloned() {
            if instrument.input_channels.is_some() {
                self.check_schema(
                    object,
                    path,
                    &["effect"],
                    &["effect", "preset", "params", "label"],
                    &[],
                );
                self.reject_children(object, path);
            } else {
                self.check_schema(
                    object,
                    path,
                    &["instrument"],
                    &["instrument", "preset", "config", "params", "label"],
                    &[],
                );
                for child in object.children.values() {
                    if child.kind == "articulation" {
                        let cp = child_path(path, &child.id);
                        self.check_schema(child, &cp, &[], &["params", "label"], &[]);
                        self.reject_children(child, &cp);
                        let _ = self.record_field(child, "params", &cp);
                    } else {
                        self.validate_misplaced_child(child, path);
                    }
                }
            }
            let mut config = BTreeMap::new();
            config.insert(
                "channels".into(),
                BigRational::from_integer(BigInt::from(instrument.channels)),
            );
            if let Some(input_channels) = instrument.input_channels {
                config.insert(
                    "inputs".into(),
                    BigRational::from_integer(BigInt::from(input_channels)),
                );
            }
            let params = object
                .field("params")
                .and_then(|field| match &field.value.kind {
                    ValueKind::Record(fields) => Some(
                        fields
                            .iter()
                            .map(|(name, field)| (name.clone(), value_type(&field.value)))
                            .collect(),
                    ),
                    _ => None,
                })
                .unwrap_or_default();
            self.nodes.insert(
                object.id.clone(),
                NodeDescriptor {
                    id: object.id.clone(),
                    processor: if instrument.input_channels.is_some() {
                        ProcessorKind::Effect
                    } else {
                        ProcessorKind::Instrument
                    },
                    config,
                    params,
                },
            );
            return;
        }
        self.check_schema(
            object,
            path,
            &["type"],
            &[
                "type",
                "config",
                "params",
                "implementation",
                "state",
                "label",
            ],
            &[],
        );
        let Some(type_field) = object.field("type") else {
            self.reject_children(object, path);
            return;
        };
        let Some(processor_name) = type_field.value.as_string() else {
            self.reject_children(object, path);
            self.push_type(type_field, path, "type", "a processor identifier string");
            return;
        };
        if self.allow_kits && processor_name == "core.kit/1" {
            self.reject_children(object, path);
            self.validate_kit_node(object, path);
            return;
        }
        if processor_name == "fx.convolve/1" {
            self.reject_children(object, path);
            self.validate_convolve_node(object, type_field, path);
            return;
        }
        if matches!(
            processor_name,
            "fx.eq/1" | "fx.compressor/1" | "fx.reverb/1" | "fx.limiter/1"
        ) {
            self.reject_children(object, path);
            let required = self.project_id.as_ref().and_then(|id| self.document.object(id)).and_then(|project| project.field("requires")).is_some_and(|field| matches!(&field.value.kind, ValueKind::List(items) if items.iter().any(|item| item.as_string() == Some("maac.production/1"))));
            if !required {
                self.push(
                    DiagnosticCode::Capability,
                    "native production processors require maac.production/1; hint: add requires = [\"maac.production/1\"]; to the project",
                    Some(type_field.value.span),
                    path.to_vec(),
                    vec!["type".into()],
                );
            }
            match production_node(object) {
                Ok(node) => {
                    let (processor, channels) = match node.processor {
                        Processor::Eq { channels, mode } => (ProcessorKind::Eq(mode), channels),
                        Processor::Compressor {
                            channels,
                            sidechain_channels,
                        } => (ProcessorKind::Compressor(sidechain_channels), channels),
                        Processor::Reverb { channels, .. } => (ProcessorKind::Reverb, channels),
                        Processor::Limiter { channels, .. } => (ProcessorKind::Limiter, channels),
                        _ => unreachable!(),
                    };
                    let params = object
                        .field("params")
                        .and_then(|f| {
                            if let ValueKind::Record(fields) = &f.value.kind {
                                Some(
                                    fields
                                        .iter()
                                        .map(|(k, v)| (k.clone(), value_type(&v.value)))
                                        .collect(),
                                )
                            } else {
                                None
                            }
                        })
                        .unwrap_or_default();
                    self.nodes.insert(
                        object.id.clone(),
                        NodeDescriptor {
                            id: object.id.clone(),
                            processor,
                            config: BTreeMap::from([(
                                "channels".into(),
                                BigRational::from_integer(channels.into()),
                            )]),
                            params,
                        },
                    );
                }
                Err(error) => self.diagnostics.push(error),
            }
            return;
        }
        let Some(processor) = ProcessorKind::parse(processor_name) else {
            self.reject_children(object, path);
            self.validate_generic_node_records(object, path);
            let hint = if processor_name.starts_with("synth.") {
                "synth.* processors are only valid inside an `instrument` or `effect` graph"
            } else if processor_name.starts_with("production.") {
                "native production processors use the `fx.*` prefix: fx.eq/1, fx.compressor/1, fx.reverb/1, fx.limiter/1, fx.convolve/1 (with requires = [\"maac.production/1\"] on the project)"
            } else {
                "supported project processors are core.* (sine, kit, onepole, pan, sum, gain, fader, matrix, delay, noise) and fx.eq/1, fx.compressor/1, fx.reverb/1, fx.limiter/1, fx.convolve/1 (with requires = [\"maac.production/1\"])"
            };
            self.push(
                DiagnosticCode::Capability,
                format!(
                    "processor `{processor_name}` is outside the foundation capability profile; hint: {hint}"
                ),
                Some(type_field.value.span),
                path.to_vec(),
                vec!["type".into()],
            );
            return;
        };
        if object.field("implementation").is_some() || object.field("state").is_some() {
            self.push(
                DiagnosticCode::Capability,
                "core processors cannot declare implementation or state",
                Some(object.span),
                path.to_vec(),
                Vec::new(),
            );
        }
        let config = self.record_field(object, "config", path).cloned();
        let params = self.record_field(object, "params", path).cloned();
        if matches!(
            processor,
            ProcessorKind::OnePole
                | ProcessorKind::Gain
                | ProcessorKind::Fader
                | ProcessorKind::Sum
        ) && object.field("config").is_none()
        {
            self.push(
                DiagnosticCode::Range,
                format!("{} requires config.channels", processor.as_str()),
                Some(object.span),
                path.to_vec(),
                vec!["config".into(), "channels".into()],
            );
        } else if processor == ProcessorKind::Matrix && object.field("config").is_none() {
            self.push(
                DiagnosticCode::Range,
                "core.matrix/1 requires config.inputs, config.outputs, and config.coefficients",
                Some(object.span),
                path.to_vec(),
                vec!["config".into()],
            );
        } else if processor == ProcessorKind::Delay && object.field("config").is_none() {
            self.push(
                DiagnosticCode::Range,
                "core.delay/1 requires config.channels and config.frames",
                Some(object.span),
                path.to_vec(),
                vec!["config".into()],
            );
        } else if processor == ProcessorKind::Noise && object.field("config").is_none() {
            self.push(
                DiagnosticCode::Range,
                "core.noise/1 requires config.channels",
                Some(object.span),
                path.to_vec(),
                vec!["config".into()],
            );
        }
        let config_map = config
            .as_ref()
            .map(|record| self.validate_processor_config(processor, record, path))
            .unwrap_or_default();
        let param_types = params
            .as_ref()
            .map(|record| self.validate_processor_params(processor, record, path))
            .unwrap_or_default();
        if processor == ProcessorKind::Sine {
            let mut artics = BTreeSet::new();
            for child in object.children.values() {
                if child.kind == "articulation" {
                    let cp = child_path(path, &child.id);
                    self.check_schema(child, &cp, &[], &["params", "label"], &[]);
                    self.reject_children(child, &cp);
                    if let Some(record) = self.record_field(child, "params", &cp).cloned() {
                        self.validate_processor_params(processor, &record, &cp);
                    }
                    artics.insert(child.id.clone());
                } else {
                    self.validate_misplaced_child(child, path);
                }
            }
            if !artics.is_empty() {
                self.core_node_articulations
                    .insert(object.id.clone(), artics);
            }
        } else {
            self.reject_children(object, path);
        }
        self.nodes.insert(
            object.id.clone(),
            NodeDescriptor {
                id: object.id.clone(),
                processor,
                config: config_map,
                params: param_types,
            },
        );
    }

    fn node_ports(&self, id: &str) -> Option<Vec<PortDescriptor>> {
        if self.control_nodes.contains_key(id) {
            return Some(vec![PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Control,
                channels: 1,
                accepts_multiple: false,
                zero_default: true,
            }]);
        }

        if let Some(node) = self.nodes.get(id) {
            return Some(ports_for(node.processor, &node.config));
        }
        if let Some(channels) = self
            .audio_clips
            .get(id)
            .map(|clip| clip.channels)
            .or_else(|| self.place_outputs.get(id).copied())
        {
            return Some(vec![PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels: u32::from(channels),
                accepts_multiple: false,
                zero_default: true,
            }]);
        }
        let node = self.kit_nodes.get(id)?;
        let ProcessorV7::Kit { channels, .. } = &node.processor else {
            return None;
        };
        Some(vec![
            PortDescriptor {
                name: "events",
                direction: PortDirection::Input,
                kind: PortKind::Events,
                channels: 0,
                accepts_multiple: true,
                zero_default: true,
            },
            PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels: u32::from(*channels),
                accepts_multiple: false,
                zero_default: true,
            },
        ])
    }

    fn kit_level(&mut self, value: &Value, path: &[String]) -> Option<BigRational> {
        let level = self.number_value(value, path, "level")?;
        if level < BigRational::zero() || level.to_f64().is_none_or(|v| !v.is_finite()) {
            self.push(
                DiagnosticCode::Range,
                "kit level must be nonnegative and engine-finite",
                Some(value.span),
                path.to_vec(),
                vec!["level".into()],
            );
            return None;
        }
        Some(level)
    }

    fn bounded_integer(
        &mut self,
        field: &Field,
        path: &[String],
        name: &str,
        min: u64,
        max: u64,
    ) -> Option<u64> {
        let value = self.integer(field, path, name)?;
        let integer = value
            .to_integer()
            .to_u64()
            .filter(|v| is_integer(&value) && *v >= min && *v <= max);
        if integer.is_none() {
            self.push(
                DiagnosticCode::Range,
                format!("{name} must be an integer in [{min},{max}]"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
        }
        integer
    }

    fn validate_core_audio(&mut self, object: &Object, path: &[String]) {
        // Generic asset shape validation has already checked all required fields and the hash syntax.
        let (Some(format), Some(rate), Some(channels), Some(frames), Some(source_path), Some(hash)) = (
            object.field("format"),
            object.field("rate"),
            object.field("channels"),
            object.field("frames"),
            object.field("path"),
            object.field("hash"),
        ) else {
            return;
        };
        let Some(format_value) = format.value.as_string() else {
            return;
        };
        if format_value != crate::audio_asset::CORE_AUDIO_FORMAT {
            self.push(
                DiagnosticCode::Capability,
                "unsupported core audio format",
                Some(format.value.span),
                path.to_vec(),
                vec!["format".into()],
            );
            return;
        }
        let rate_value = self.quantity(rate, &[Unit::Hz], path, "rate");
        let rate_hz = rate_value.as_ref().and_then(|value| {
            value
                .to_integer()
                .to_u32()
                .filter(|rate| *rate > 0 && is_integer(value))
        });
        if rate_hz.is_none() {
            self.push(
                DiagnosticCode::Range,
                "core audio rate must be a positive u32 integer Hz value",
                Some(rate.value.span),
                path.to_vec(),
                vec!["rate".into()],
            );
        }
        let channels = self.bounded_integer(channels, path, "channels", 1, 2);
        let frames = self.bounded_integer(frames, path, "frames", 0, u64::MAX);
        let (Some(rate_hz), Some(channels), Some(frames), Some(source_path), Some(hash)) = (
            rate_hz,
            channels,
            frames,
            source_path.value.as_string(),
            hash.value.as_string(),
        ) else {
            return;
        };
        self.audio_sources.insert(
            object.id.clone(),
            CoreAudioSource {
                path: source_path.into(),
                hash: hash.into(),
                format: format_value.into(),
                rate_hz,
                channels: channels as u8,
                frames,
            },
        );
        if self.audio_sources.len() > crate::bundle::MAX_BUNDLE_ASSETS {
            self.push(
                DiagnosticCode::ResourceLimit,
                "audio asset count exceeds bundle limit",
                Some(object.span),
                path.to_vec(),
                vec![],
            );
        }
    }

    fn validate_kit_node(&mut self, object: &Object, path: &[String]) {
        self.reject_children(object, path);
        for name in ["implementation", "state"] {
            if let Some(field) = object.field(name) {
                self.push(
                    DiagnosticCode::Capability,
                    "core kit cannot declare implementation or state",
                    Some(field.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
        let Some(config_field) = object.field("config") else {
            self.push(
                DiagnosticCode::Range,
                "core.kit/1 requires config",
                Some(object.span),
                path.to_vec(),
                vec!["config".into()],
            );
            return;
        };
        let ValueKind::Record(config) = &config_field.value.kind else {
            self.push_type(config_field, path, "config", "a record");
            return;
        };
        for (name, field) in config {
            if !matches!(name.as_str(), "channels" | "voices" | "samples") {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("unknown kit config field `{name}`"),
                    Some(field.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            }
        }
        for name in ["channels", "samples"] {
            if !config.contains_key(name) {
                self.push(
                    DiagnosticCode::Range,
                    format!("kit config requires {name}"),
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), name.into()],
                );
            }
        }
        // Config values report at `["config", name]`.
        let config_path = field_path(path, "config");
        let channels = config
            .get("channels")
            .and_then(|f| self.bounded_integer(f, &config_path, "channels", 1, 2));
        let voices = match config.get("voices") {
            Some(field) => self.bounded_integer(
                field,
                &config_path,
                "voices",
                1,
                u64::from(crate::plan::PlanLimits::MAX_VOICES),
            ),
            None => Some(64),
        };
        let Some(samples_field) = config.get("samples") else {
            return;
        };
        let ValueKind::List(items) = &samples_field.value.kind else {
            self.push_type(samples_field, path, "samples", "a nonempty list");
            return;
        };
        if items.is_empty() {
            self.push(
                DiagnosticCode::Range,
                "kit samples must be nonempty",
                Some(samples_field.span),
                path.to_vec(),
                vec!["samples".into()],
            );
        }
        let mut keys = BTreeSet::new();
        let mut samples = Vec::new();
        for item in items {
            let ValueKind::Record(record) = &item.kind else {
                self.push_type_value(item, path, "a sample record");
                continue;
            };
            for (name, field) in record {
                if !matches!(name.as_str(), "key" | "asset") {
                    self.push(
                        DiagnosticCode::UnknownField,
                        format!("unknown kit sample field `{name}`"),
                        Some(field.span),
                        path.to_vec(),
                        vec!["samples".into(), name.clone()],
                    );
                }
            }
            for name in ["key", "asset"] {
                if !record.contains_key(name) {
                    self.push(
                        DiagnosticCode::Range,
                        format!("kit sample requires {name}"),
                        Some(item.span),
                        path.to_vec(),
                        vec!["samples".into(), name.into()],
                    );
                }
            }
            let key = record
                .get("key")
                .and_then(|field| self.expect_string(field, path, "key"));
            let asset = record
                .get("asset")
                .and_then(|field| self.expect_object_ref(field, "asset", &["asset"], path));
            if let Some(key) = &key {
                if !keys.insert(key.clone()) {
                    self.push(
                        DiagnosticCode::DuplicateId,
                        "kit sample keys must be unique",
                        Some(item.span),
                        path.to_vec(),
                        vec!["samples".into(), "key".into()],
                    );
                }
            }
            if let Some(ReferenceTarget::Object { id, .. }) = asset {
                match self.audio_sources.get(&id) {
                    Some(asset) if Some(u64::from(asset.channels)) == channels => {
                        if let Some(key) = key {
                            samples.push(KitSampleRef { key, asset: id });
                        }
                    }
                    Some(_) => self.push(
                        DiagnosticCode::PortType,
                        "kit sample channels must match kit",
                        Some(item.span),
                        path.to_vec(),
                        vec!["samples".into()],
                    ),
                    None => self.push(
                        DiagnosticCode::Reference,
                        "kit sample must reference a valid core audio asset",
                        Some(item.span),
                        path.to_vec(),
                        vec!["samples".into()],
                    ),
                }
            }
        }
        let mut params = BTreeMap::from([("level".into(), BigRational::one())]);
        if let Some(field) = object.field("params") {
            if let ValueKind::Record(values) = &field.value.kind {
                for (name, field) in values {
                    if name != "level" {
                        self.push(
                            DiagnosticCode::UnknownField,
                            format!("unknown kit parameter `{name}`"),
                            Some(field.span),
                            path.to_vec(),
                            vec!["params".into(), name.clone()],
                        );
                    } else if let Some(value) = self.kit_level(&field.value, path) {
                        params.insert(name.clone(), value);
                    }
                }
            } else {
                self.push_type(field, path, "params", "a record");
            }
        }
        if let (Some(channels), Some(voices)) = (channels, voices) {
            self.kit_nodes.insert(
                object.id.clone(),
                NodeV7 {
                    id: object.id.clone(),
                    processor: ProcessorV7::Kit {
                        channels: channels as u8,
                        voices: voices as u32,
                        samples,
                    },
                    params,
                },
            );
        }
    }

    fn convolve_frame_pair(
        &mut self,
        field: &Field,
        name: &str,
        path: &[String],
        asset_frames: u64,
    ) -> Option<[u64; 2]> {
        let ValueKind::List(items) = &field.value.kind else {
            self.push(
                DiagnosticCode::Unit,
                format!("config.{name} requires [start frame, end frame]"),
                Some(field.value.span),
                path.to_vec(),
                vec!["config".into(), name.into()],
            );
            return None;
        };
        if items.len() != 2 {
            self.push(
                DiagnosticCode::Range,
                format!("config.{name} requires [start frame, end frame]"),
                Some(field.value.span),
                path.to_vec(),
                vec!["config".into(), name.into()],
            );
            return None;
        }
        let mut out = [0u64; 2];
        for (idx, item) in items.iter().enumerate() {
            match &item.kind {
                ValueKind::Quantity {
                    value,
                    unit: Unit::Frame,
                } if value.is_integer() => match value.to_integer().to_u64() {
                    Some(v) => out[idx] = v,
                    None => {
                        self.push(
                            DiagnosticCode::Range,
                            format!("config.{name} frames must be nonnegative integers"),
                            Some(item.span),
                            path.to_vec(),
                            vec!["config".into(), name.into()],
                        );
                        return None;
                    }
                },
                _ => {
                    self.push(
                        DiagnosticCode::Unit,
                        format!("config.{name} endpoints require integer frames"),
                        Some(item.span),
                        path.to_vec(),
                        vec!["config".into(), name.into()],
                    );
                    return None;
                }
            }
        }
        let [start, end] = out;
        if start >= end || end > asset_frames {
            self.push(
                DiagnosticCode::Range,
                format!("config.{name} must satisfy 0 <= start < end <= {asset_frames} frames"),
                Some(field.value.span),
                path.to_vec(),
                vec!["config".into(), name.into()],
            );
            return None;
        }
        let len = end - start;
        if len > crate::convolve::MAX_FX_CONVOLVE_FRAMES {
            self.push(
                DiagnosticCode::ResourceLimit,
                format!(
                    "config.{name} length {len} frames exceeds {}",
                    crate::convolve::MAX_FX_CONVOLVE_FRAMES
                ),
                Some(field.value.span),
                path.to_vec(),
                vec!["config".into(), name.into()],
            );
            return None;
        }
        Some(out)
    }

    fn validate_convolve_node(&mut self, object: &Object, type_field: &Field, path: &[String]) {
        let required = self
            .project_id
            .as_ref()
            .and_then(|id| self.document.object(id))
            .and_then(|project| project.field("requires"))
            .is_some_and(|field| {
                matches!(
                    &field.value.kind,
                    ValueKind::List(items)
                        if items.iter().any(|item| item.as_string() == Some("maac.production/1"))
                )
            });
        if !required {
            self.push(
                DiagnosticCode::Capability,
                "native production processors require maac.production/1; hint: add requires = [\"maac.production/1\"]; to the project",
                Some(type_field.value.span),
                path.to_vec(),
                vec!["type".into()],
            );
        }
        for name in ["implementation", "state"] {
            if let Some(field) = object.field(name) {
                self.push(
                    DiagnosticCode::Capability,
                    "native processors cannot declare implementation or state",
                    Some(field.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
        let Some(config_field) = object.field("config") else {
            self.push(
                DiagnosticCode::Range,
                "fx.convolve/1 requires config",
                Some(object.span),
                path.to_vec(),
                vec!["config".into()],
            );
            return;
        };
        let ValueKind::Record(config) = &config_field.value.kind else {
            self.push_type(config_field, path, "config", "a record");
            return;
        };
        let allowed_config = [
            "channels",
            "ir",
            "slice",
            "ir_left",
            "ir_right",
            "slice_left",
            "slice_right",
            "predelay",
        ];
        for (name, field) in config {
            if !allowed_config.contains(&name.as_str()) {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("unknown fx.convolve/1 config field `{name}`"),
                    Some(field.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            }
        }
        let config_path = field_path(path, "config");
        let channels = match config.get("channels") {
            Some(field) => self
                .bounded_integer(field, &config_path, "channels", 1, 2)
                .map(|c| c as u8),
            None => {
                self.push(
                    DiagnosticCode::Range,
                    "fx.convolve/1 requires config.channels",
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), "channels".into()],
                );
                None
            }
        };

        // Optional predelay: 0ms..=250ms, exact round(48000 * predelay).
        let predelay_frames = if let Some(field) = config.get("predelay") {
            let at = ["config".to_owned(), "predelay".to_owned()];
            if let Some(seconds) =
                self.quantity_at(&field.value, &[Unit::S, Unit::Ms], path, &at, "predelay")
            {
                if seconds < BigRational::zero() || seconds > BigRational::new(1.into(), 4.into()) {
                    self.push(
                        DiagnosticCode::Range,
                        "fx.convolve/1 config.predelay must be within 0ms..=250ms",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), "predelay".into()],
                    );
                    None
                } else {
                    (seconds * BigRational::from_integer(48_000.into())
                        + BigRational::new(1.into(), 2.into()))
                    .floor()
                    .to_integer()
                    .to_u32()
                }
            } else {
                None
            }
        } else {
            Some(0u32)
        };

        let has_single = config.contains_key("ir") || config.contains_key("slice");
        let has_pair = config.contains_key("ir_left")
            || config.contains_key("ir_right")
            || config.contains_key("slice_left")
            || config.contains_key("slice_right");

        let ir_ref = if has_single && has_pair {
            self.push(
                DiagnosticCode::Conflict,
                "fx.convolve/1 config.ir and config.ir_left/ir_right are mutually exclusive",
                Some(config_field.span),
                path.to_vec(),
                vec!["config".into()],
            );
            None
        } else if has_single {
            let Some(ir_field) = config.get("ir") else {
                self.push(
                    DiagnosticCode::Range,
                    "fx.convolve/1 config.slice requires config.ir",
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), "ir".into()],
                );
                return;
            };
            let target = self.expect_object_ref(ir_field, "ir", &["asset"], &config_path);
            if let Some(ReferenceTarget::Object { id, .. }) = target {
                if let Some(asset) = self.audio_sources.get(&id).cloned() {
                    let mut ok = true;
                    if asset.rate_hz != crate::convolve::CONVOLVE_RATE_HZ {
                        self.push(
                            DiagnosticCode::Range,
                            format!(
                                "fx.convolve/1 IR asset `{id}` must be {} Hz, got {} Hz",
                                crate::convolve::CONVOLVE_RATE_HZ,
                                asset.rate_hz
                            ),
                            Some(ir_field.value.span),
                            path.to_vec(),
                            vec!["config".into(), "ir".into()],
                        );
                        ok = false;
                    }
                    if let Some(ch) = channels {
                        if asset.channels != 1 && asset.channels != ch {
                            self.push(
                                DiagnosticCode::PortType,
                                format!(
                                    "fx.convolve/1 IR asset `{id}` has {} channels, incompatible with channels = {ch}",
                                    asset.channels
                                ),
                                Some(ir_field.value.span),
                                path.to_vec(),
                                vec!["config".into(), "ir".into()],
                            );
                            ok = false;
                        }
                    }
                    let slice = if let Some(slice_field) = config.get("slice") {
                        match self.convolve_frame_pair(slice_field, "slice", path, asset.frames) {
                            Some(pair) => Some(pair),
                            None => {
                                ok = false;
                                None
                            }
                        }
                    } else {
                        if asset.frames == 0 {
                            self.push(
                                DiagnosticCode::Range,
                                format!(
                                    "fx.convolve/1 IR asset `{id}` must contain at least 1 frame"
                                ),
                                Some(ir_field.value.span),
                                path.to_vec(),
                                vec!["config".into(), "ir".into()],
                            );
                            ok = false;
                        } else if asset.frames > crate::convolve::MAX_FX_CONVOLVE_FRAMES {
                            self.push(
                                DiagnosticCode::ResourceLimit,
                                format!(
                                    "fx.convolve/1 IR asset `{id}` has {} frames, exceeding {}",
                                    asset.frames,
                                    crate::convolve::MAX_FX_CONVOLVE_FRAMES
                                ),
                                Some(ir_field.value.span),
                                path.to_vec(),
                                vec!["config".into(), "ir".into()],
                            );
                            ok = false;
                        }
                        None
                    };
                    ok.then_some(ConvolveIrRef::Single { asset: id, slice })
                } else {
                    self.push(
                        DiagnosticCode::Reference,
                        format!("fx.convolve/1 IR asset `{id}` must be an audio asset"),
                        Some(ir_field.value.span),
                        path.to_vec(),
                        vec!["config".into(), "ir".into()],
                    );
                    None
                }
            } else {
                None
            }
        } else if has_pair {
            let mut ok = true;
            if channels.is_some_and(|ch| ch != 2) {
                self.push(
                    DiagnosticCode::PortType,
                    "true-stereo fx.convolve/1 (ir_left/ir_right) requires config.channels = 2",
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), "channels".into()],
                );
                ok = false;
            }
            let Some(left_field) = config.get("ir_left") else {
                self.push(
                    DiagnosticCode::Range,
                    "true-stereo fx.convolve/1 requires both config.ir_left and config.ir_right",
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), "ir_left".into()],
                );
                return;
            };
            let Some(right_field) = config.get("ir_right") else {
                self.push(
                    DiagnosticCode::Range,
                    "true-stereo fx.convolve/1 requires both config.ir_left and config.ir_right",
                    Some(config_field.span),
                    path.to_vec(),
                    vec!["config".into(), "ir_right".into()],
                );
                return;
            };
            let left_target =
                self.expect_object_ref(left_field, "ir_left", &["asset"], &config_path);
            let right_target =
                self.expect_object_ref(right_field, "ir_right", &["asset"], &config_path);
            let mut check_stereo_ir = |target: Option<ReferenceTarget>,
                                       field: &Field,
                                       field_name: &str,
                                       slice_name: &str|
             -> Option<(String, Option<[u64; 2]>)> {
                let ReferenceTarget::Object { id, .. } = target? else {
                    return None;
                };
                let Some(asset) = self.audio_sources.get(&id).cloned() else {
                    self.push(
                        DiagnosticCode::Reference,
                        format!("fx.convolve/1 IR asset `{id}` must be an audio asset"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), field_name.into()],
                    );
                    return None;
                };
                let mut side_ok = true;
                if asset.rate_hz != crate::convolve::CONVOLVE_RATE_HZ {
                    self.push(
                        DiagnosticCode::Range,
                        format!(
                            "fx.convolve/1 IR asset `{id}` must be {} Hz, got {} Hz",
                            crate::convolve::CONVOLVE_RATE_HZ,
                            asset.rate_hz
                        ),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), field_name.into()],
                    );
                    side_ok = false;
                }
                if asset.channels != 2 {
                    self.push(
                        DiagnosticCode::PortType,
                        format!(
                            "true-stereo fx.convolve/1 config.{field_name} asset `{id}` must be stereo (2 channels), got {}",
                            asset.channels
                        ),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), field_name.into()],
                    );
                    side_ok = false;
                }
                let slice = if let Some(slice_field) = config.get(slice_name) {
                    match self.convolve_frame_pair(slice_field, slice_name, path, asset.frames) {
                        Some(pair) => Some(pair),
                        None => {
                            side_ok = false;
                            None
                        }
                    }
                } else {
                    if asset.frames == 0 {
                        self.push(
                            DiagnosticCode::Range,
                            format!("fx.convolve/1 IR asset `{id}` must contain at least 1 frame"),
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["config".into(), field_name.into()],
                        );
                        side_ok = false;
                    } else if asset.frames > crate::convolve::MAX_FX_CONVOLVE_FRAMES {
                        self.push(
                            DiagnosticCode::ResourceLimit,
                            format!(
                                "fx.convolve/1 IR asset `{id}` has {} frames, exceeding {}",
                                asset.frames,
                                crate::convolve::MAX_FX_CONVOLVE_FRAMES
                            ),
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["config".into(), field_name.into()],
                        );
                        side_ok = false;
                    }
                    None
                };
                side_ok.then_some((id, slice))
            };
            let left_res = check_stereo_ir(left_target, left_field, "ir_left", "slice_left");
            let right_res = check_stereo_ir(right_target, right_field, "ir_right", "slice_right");
            match (ok, left_res, right_res) {
                (true, Some((left, slice_left)), Some((right, slice_right))) => {
                    Some(ConvolveIrRef::TrueStereo {
                        left,
                        right,
                        slice_left,
                        slice_right,
                    })
                }
                _ => None,
            }
        } else {
            self.push(
                DiagnosticCode::Range,
                "fx.convolve/1 requires config.ir or both config.ir_left and config.ir_right",
                Some(config_field.span),
                path.to_vec(),
                vec!["config".into()],
            );
            None
        };

        // Optional params: mix in [0, 1] (default 1), gain in [-48dB, 24dB] (default 0dB).
        let mut params = BTreeMap::from([
            ("mix".into(), BigRational::one()),
            ("gain".into(), BigRational::zero()),
        ]);
        let mut param_types = BTreeMap::new();
        if let Some(params_field) = object.field("params") {
            if let ValueKind::Record(fields) = &params_field.value.kind {
                for (name, field) in fields {
                    param_types.insert(name.clone(), value_type(&field.value));
                    let at = ["params".to_owned(), name.clone()];
                    match name.as_str() {
                        "mix" => match &field.value.kind {
                            ValueKind::Number(n) => {
                                if *n < BigRational::zero() || *n > BigRational::one() {
                                    self.push(
                                        DiagnosticCode::Range,
                                        "fx.convolve/1 params.mix must be in [0, 1]",
                                        Some(field.value.span),
                                        path.to_vec(),
                                        vec!["params".into(), "mix".into()],
                                    );
                                } else {
                                    params.insert("mix".into(), n.clone());
                                }
                            }
                            _ => self.push(
                                DiagnosticCode::Unit,
                                "fx.convolve/1 params.mix must be a dimensionless number",
                                Some(field.value.span),
                                path.to_vec(),
                                vec!["params".into(), "mix".into()],
                            ),
                        },
                        "gain" => {
                            if let Some(db) =
                                self.quantity_at(&field.value, &[Unit::Db], path, &at, "gain")
                            {
                                let min = BigRational::from_integer(BigInt::from(-48));
                                let max = BigRational::from_integer(BigInt::from(24));
                                if db < min || db > max {
                                    self.push(
                                        DiagnosticCode::Range,
                                        "fx.convolve/1 params.gain must be in [-48dB, 24dB]",
                                        Some(field.value.span),
                                        path.to_vec(),
                                        vec!["params".into(), "gain".into()],
                                    );
                                } else {
                                    params.insert("gain".into(), db);
                                }
                            }
                        }
                        _ => self.push(
                            DiagnosticCode::UnknownField,
                            format!("unknown fx.convolve/1 parameter `{name}`"),
                            Some(field.span),
                            path.to_vec(),
                            vec!["params".into(), name.clone()],
                        ),
                    }
                }
            } else {
                self.push_type(params_field, path, "params", "a record");
            }
        }

        if let Some(ch) = channels {
            self.nodes.insert(
                object.id.clone(),
                NodeDescriptor {
                    id: object.id.clone(),
                    processor: ProcessorKind::Convolve,
                    config: BTreeMap::from([(
                        "channels".into(),
                        BigRational::from_integer(ch.into()),
                    )]),
                    params: param_types,
                },
            );
            if let (Some(ir), Some(predelay_frames)) = (ir_ref, predelay_frames) {
                self.convolve_nodes.insert(
                    object.id.clone(),
                    NodeV8 {
                        id: object.id.clone(),
                        processor: ProcessorV8::Convolve {
                            channels: ch,
                            ir,
                            predelay_frames,
                        },
                        params,
                    },
                );
            }
        }
    }

    fn validate_generic_node_records(&mut self, object: &Object, path: &[String]) {
        for name in ["config", "params"] {
            if let Some(field) = object.field(name) {
                if !matches!(field.value.kind, ValueKind::Record(_)) {
                    self.push_type(field, path, name, "a record");
                }
            }
        }
    }

    fn validate_processor_config(
        &mut self,
        processor: ProcessorKind,
        fields: &BTreeMap<String, Field>,
        path: &[String],
    ) -> BTreeMap<String, BigRational> {
        let allowed: &[&str] = match processor {
            ProcessorKind::Sine => &["voices"],
            ProcessorKind::OnePole | ProcessorKind::Gain | ProcessorKind::Fader => &["channels"],
            ProcessorKind::Matrix => &["inputs", "outputs", "coefficients"],
            ProcessorKind::Delay => &["channels", "frames"],
            ProcessorKind::Noise => &["channels", "seed"],
            ProcessorKind::Pan => &[],
            ProcessorKind::Sum => &["channels"],
            ProcessorKind::Instrument
            | ProcessorKind::Effect
            | ProcessorKind::Eq(_)
            | ProcessorKind::Compressor(_)
            | ProcessorKind::Reverb
            | ProcessorKind::Limiter
            | ProcessorKind::Convolve => &[],
        };
        let mut result = BTreeMap::new();
        for (name, field) in fields {
            if !allowed.contains(&name.as_str()) {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("unknown config field `{name}` for {}", processor.as_str()),
                    Some(field.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
                continue;
            }
            if processor == ProcessorKind::Matrix && name == "coefficients" {
                continue;
            }
            if processor == ProcessorKind::Noise && name == "seed" {
                if let Some(seed) =
                    self.bounded_integer(field, &field_path(path, "config"), name, 0, u64::MAX)
                {
                    result.insert(name.clone(), BigRational::from_integer(seed.into()));
                }
                continue;
            }
            let at = ["config".to_owned(), name.clone()];
            let Some(value) = self.number_at(&field.value, path, &at, name) else {
                continue;
            };
            if value <= BigRational::zero() || !is_integer(&value) {
                self.push(
                    DiagnosticCode::Range,
                    format!("config.{name} must be a positive integer"),
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else if processor == ProcessorKind::Gain
                && value > BigRational::from_integer(2.into())
            {
                self.push(
                    DiagnosticCode::Range,
                    "config.channels must be 1 or 2",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else if processor == ProcessorKind::Fader
                && value > BigRational::from_integer(2.into())
            {
                self.push(
                    DiagnosticCode::Capability,
                    "core.fader/1 supports only 1 or 2 channels",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else if processor == ProcessorKind::Matrix
                && value > BigRational::from_integer(2.into())
            {
                self.push(
                    DiagnosticCode::Capability,
                    "core.matrix/1 supports only mono or stereo dimensions",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else if processor == ProcessorKind::Delay
                && name == "channels"
                && value > BigRational::from_integer(2.into())
            {
                self.push(
                    DiagnosticCode::Capability,
                    "core.delay/1 supports only 1 or 2 channels",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else if processor == ProcessorKind::Noise
                && name == "channels"
                && value > BigRational::from_integer(2.into())
            {
                self.push(
                    DiagnosticCode::Capability,
                    "core.noise/1 supports only 1 or 2 channels",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), name.clone()],
                );
            } else {
                result.insert(name.clone(), value);
            }
        }
        match processor {
            ProcessorKind::Sine if !fields.contains_key("voices") => {}
            ProcessorKind::OnePole
            | ProcessorKind::Gain
            | ProcessorKind::Fader
            | ProcessorKind::Sum
                if !fields.contains_key("channels") =>
            {
                self.push(
                    DiagnosticCode::Range,
                    "processor config requires channels",
                    None,
                    path.to_vec(),
                    vec!["config".into(), "channels".into()],
                )
            }
            ProcessorKind::Matrix => {
                for name in ["inputs", "outputs", "coefficients"] {
                    if !fields.contains_key(name) {
                        self.push(
                            DiagnosticCode::Range,
                            format!("processor config requires {name}"),
                            None,
                            path.to_vec(),
                            vec!["config".into(), name.into()],
                        );
                    }
                }
            }
            ProcessorKind::Delay => {
                for name in ["channels", "frames"] {
                    if !fields.contains_key(name) {
                        self.push(
                            DiagnosticCode::Range,
                            format!("processor config requires {name}"),
                            None,
                            path.to_vec(),
                            vec!["config".into(), name.into()],
                        );
                    }
                }
            }
            ProcessorKind::Noise if !fields.contains_key("channels") => self.push(
                DiagnosticCode::Range,
                "processor config requires channels",
                None,
                path.to_vec(),
                vec!["config".into(), "channels".into()],
            ),
            _ => {}
        }
        if processor == ProcessorKind::Matrix {
            let inputs = result.get("inputs").and_then(|value| value.to_usize());
            let outputs = result.get("outputs").and_then(|value| value.to_usize());
            if let Some(field) = fields.get("coefficients") {
                self.validate_matrix_coefficients(field, path, inputs, outputs);
            }
        }
        result
    }

    fn validate_matrix_coefficients(
        &mut self,
        field: &Field,
        path: &[String],
        inputs: Option<usize>,
        outputs: Option<usize>,
    ) {
        let ValueKind::List(rows) = &field.value.kind else {
            self.push_type(field, path, "coefficients", "an outputs-by-inputs matrix");
            return;
        };
        if let Some(outputs) = outputs {
            if rows.len() != outputs {
                self.push(
                    DiagnosticCode::Range,
                    "config.coefficients must have one row per output channel",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["config".into(), "coefficients".into()],
                );
            }
        }
        for row in rows {
            let ValueKind::List(coefficients) = &row.kind else {
                self.push_type_value(row, path, "a matrix row list");
                continue;
            };
            if let Some(inputs) = inputs {
                if coefficients.len() != inputs {
                    self.push(
                        DiagnosticCode::Range,
                        "config.coefficients rows must have one value per input channel",
                        Some(row.span),
                        path.to_vec(),
                        vec!["config".into(), "coefficients".into()],
                    );
                }
            }
            for coefficient in coefficients {
                let ValueKind::Number(value) = &coefficient.kind else {
                    self.push_type_value(coefficient, path, "a finite dimensionless number");
                    continue;
                };
                if !value.to_f64().is_some_and(f64::is_finite) {
                    self.push(
                        DiagnosticCode::Nonfinite,
                        "matrix coefficients must be finite",
                        Some(coefficient.span),
                        path.to_vec(),
                        vec!["config".into(), "coefficients".into()],
                    );
                }
            }
        }
    }

    fn validate_processor_params(
        &mut self,
        processor: ProcessorKind,
        fields: &BTreeMap<String, Field>,
        path: &[String],
    ) -> BTreeMap<String, ValueType> {
        let allowed: &[&str] = match processor {
            ProcessorKind::Sine => &["attack", "release", "level"],
            ProcessorKind::OnePole => &["cutoff"],
            ProcessorKind::Gain => &["gain"],
            ProcessorKind::Fader => &["level"],
            ProcessorKind::Matrix => &[],
            ProcessorKind::Delay => &[],
            ProcessorKind::Noise => &[],
            ProcessorKind::Pan => &["pan"],
            ProcessorKind::Sum => &[],
            ProcessorKind::Instrument
            | ProcessorKind::Effect
            | ProcessorKind::Eq(_)
            | ProcessorKind::Compressor(_)
            | ProcessorKind::Reverb
            | ProcessorKind::Limiter
            | ProcessorKind::Convolve => &[],
        };
        let mut result = BTreeMap::new();
        for (name, field) in fields {
            // §23: a parameter's field path is `["params", name]`.
            let at = ["params".to_owned(), name.clone()];
            if !allowed.contains(&name.as_str()) {
                self.push(
                    DiagnosticCode::UnknownField,
                    format!("unknown parameter `{name}` for {}", processor.as_str()),
                    Some(field.span),
                    path.to_vec(),
                    vec!["params".into(), name.clone()],
                );
                continue;
            }
            let valid = match (processor, name.as_str()) {
                (ProcessorKind::Sine, "attack" | "release") => self
                    .quantity_at(&field.value, &[Unit::S, Unit::Ms], path, &at, name)
                    .is_some_and(|v| {
                        if v < BigRational::zero() {
                            self.push(
                                DiagnosticCode::Range,
                                format!("params.{name} must be nonnegative"),
                                Some(field.value.span),
                                path.to_vec(),
                                vec!["params".into(), name.into()],
                            );
                            false
                        } else {
                            true
                        }
                    }),
                (ProcessorKind::Sine, "level") | (ProcessorKind::Gain, "gain") => {
                    self.number_nonnegative(field, path, name)
                }
                (ProcessorKind::Fader, "level") => {
                    self
                    .quantity_at(&field.value, &[Unit::Db], path, &at, name)
                    .is_some()
                }
                (ProcessorKind::OnePole, "cutoff") => self
                    .quantity_at(&field.value, &[Unit::Hz, Unit::KHz], path, &at, name)
                    .is_some_and(|v| {
                        if v <= BigRational::zero() {
                            self.push(
                                DiagnosticCode::Range,
                                "onepole cutoff must be positive",
                                Some(field.value.span),
                                path.to_vec(),
                                vec!["params".into(), name.into()],
                            );
                            false
                        } else if self
                            .project_rate_hz
                            .as_ref()
                            .is_some_and(|rate| v * BigRational::from_integer(BigInt::from(2)) >= *rate)
                        {
                            self.push(
                                DiagnosticCode::Range,
                                "onepole cutoff must be strictly below the engine Nyquist frequency",
                                Some(field.value.span),
                                path.to_vec(),
                                vec!["params".into(), name.into()],
                            );
                            false
                        } else {
                            true
                        }
                    }),
                (ProcessorKind::Pan, "pan") => {
                    self.number_at(&field.value, path, &at, name).is_some()
                }
                (ProcessorKind::Instrument | ProcessorKind::Effect, _) => false,
                _ => false,
            };
            if valid {
                result.insert(name.clone(), value_type(&field.value));
            }
        }
        result
    }

    fn validate_connect(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &["from", "to"], &["from", "to", "label"], &[]);
        let from = object.field("from").and_then(|field| {
            self.expect_port_ref(field, "from", Some(PortDirection::Output), None, path)
        });
        let to = object.field("to").and_then(|field| {
            self.expect_port_ref(field, "to", Some(PortDirection::Input), None, path)
        });
        if let (Some(from), Some(to)) = (from, to) {
            if from.kind != to.kind || from.channels != to.channels {
                self.push(
                    DiagnosticCode::PortType,
                    "connection ports must have matching kind and channel count",
                    Some(object.span),
                    path.to_vec(),
                    Vec::new(),
                );
            }
        }
    }

    fn validate_region(&mut self, object: &Object, path: &[String]) {
        self.check_schema(object, path, &["span"], &["span", "label"], &[]);
        let Some(field) = object.field("span") else {
            return;
        };
        let ValueKind::List(items) = &field.value.kind else {
            self.push_type(field, path, "span", "a two-position q list");
            return;
        };
        if items.len() != 2 {
            self.push(
                DiagnosticCode::Interval,
                "region.span must contain two positions",
                Some(field.value.span),
                path.to_vec(),
                vec!["span".into()],
            );
            return;
        }
        let (Some(start), Some(end)) = (
            self.position_q_value(&items[0], path, "span"),
            self.position_q_value(&items[1], path, "span"),
        ) else {
            return;
        };
        if start >= end {
            self.push(
                DiagnosticCode::Interval,
                "region span start must be before end",
                Some(field.value.span),
                path.to_vec(),
                vec!["span".into()],
            );
        }
        let outside = self
            .project_score
            .as_ref()
            .is_some_and(|(score_start, score_end)| start < *score_start || end > *score_end);
        if outside {
            self.push(
                DiagnosticCode::Interval,
                "region span must lie within project.score",
                Some(field.value.span),
                path.to_vec(),
                vec!["span".into()],
            );
        }
    }

    fn validate_hit_shape(&mut self, object: &Object, path: &[String]) {
        if let Some(field) = object.field("at") {
            if let Some(value) = self.quantity(field, &[Unit::Q], path, "at") {
                if value < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "hit.at must be nonnegative",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["at".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("key") {
            self.expect_string(field, path, "key");
        }
        self.validate_unit_range_field(
            object,
            path,
            "velocity",
            BigRational::zero(),
            BigRational::one(),
        );
        self.validate_seconds(object, path, "onset_offset");
        self.validate_order(object, path);
    }

    fn validate_message_shape(&mut self, object: &Object, path: &[String]) {
        if let Some(field) = object.field("at") {
            if let Some(value) = self.quantity(field, &[Unit::Q], path, "at") {
                if value < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "message.at must be nonnegative",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["at".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("protocol") {
            self.expect_string(field, path, "protocol");
        }
        if let Some(field) = object.field("bytes") {
            let ValueKind::List(items) = &field.value.kind else {
                self.push_type(field, path, "bytes", "a list of byte integers");
                return;
            };
            for (index, item) in items.iter().enumerate() {
                let at = ["bytes".to_owned(), index.to_string()];
                if let Some(value) = self.integer_at(item, path, &at, "message byte") {
                    if value < BigRational::zero()
                        || value > BigRational::from_integer(BigInt::from(255))
                    {
                        self.push(
                            DiagnosticCode::Range,
                            "message bytes must be in 0..255",
                            Some(item.span),
                            path.to_vec(),
                            vec!["bytes".into()],
                        );
                    }
                }
            }
        }
        self.validate_seconds(object, path, "onset_offset");
        self.validate_order(object, path);
    }

    /// A pitch expression may name a `vibrato`, alone or after a
    /// seconds-clock curve that ends by the vibrato's delay; every
    /// expression names a curve, a vibrato or both.
    fn validate_expression_vibrato(&mut self, object: &Object, path: &[String]) {
        let curve = object.field("curve");
        let Some(field) = object.field("vibrato") else {
            if curve.is_none() {
                self.push(
                    DiagnosticCode::Range,
                    "expression requires field `curve` or `vibrato`",
                    Some(object.span),
                    path.to_vec(),
                    vec!["curve".into()],
                );
            }
            return;
        };
        if object.field("kind").and_then(|f| f.value.as_symbol()) != Some("pitch") {
            self.push(
                DiagnosticCode::Range,
                "only a pitch expression may name a vibrato",
                Some(field.value.span),
                path.to_vec(),
                vec!["vibrato".into()],
            );
            return;
        }
        let Some(ReferenceTarget::Object { id, .. }) =
            self.expect_object_ref(field, "vibrato", &["vibrato"], path)
        else {
            return;
        };
        let Some(curve) = curve else {
            return;
        };
        let Some(curve_object) = curve
            .value
            .reference()
            .and_then(|reference| reference.path.first())
            .and_then(|curve_id| self.document.object(curve_id))
            .filter(|object| object.kind == "curve")
        else {
            return;
        };
        if curve_object
            .field("clock")
            .and_then(|f| f.value.as_symbol())
            .is_some_and(|clock| clock != "seconds")
        {
            self.push(
                DiagnosticCode::Unit,
                "a pitch expression with a vibrato requires a seconds-clock curve",
                Some(curve.value.span),
                path.to_vec(),
                vec!["curve".into()],
            );
            return;
        }
        let last = match curve_object.field("points").map(|f| &f.value.kind) {
            Some(ValueKind::List(points)) => points.last().and_then(|point| match &point.kind {
                ValueKind::Tuple(items) => items.first().and_then(seconds_of),
                _ => None,
            }),
            _ => None,
        };
        let delay = self
            .document
            .object(&id)
            .and_then(|vibrato| vibrato.field("delay"))
            .map_or(Some(BigRational::zero()), |delay| seconds_of(&delay.value));
        if let (Some(last), Some(delay)) = (last, delay) {
            if last > delay {
                self.push(
                    DiagnosticCode::Range,
                    format!("vibrato `{id}` must start at or after the curve's last point"),
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["vibrato".into()],
                );
            }
        }
    }

    fn validate_expression_shape(&mut self, object: &Object, path: &[String]) {
        if object.field("kind").is_some() {
            self.validate_enum_field(
                object,
                path,
                "kind",
                &["pitch", "gain", "pressure", "timbre"],
            );
        }
        self.validate_expression_vibrato(object, path);
        if let Some(field) = object.field("curve") {
            self.expect_object_ref(field, "curve", &["curve"], path);
            let kind = object.field("kind").and_then(|f| f.value.as_symbol());
            if matches!(kind, Some("pitch" | "gain" | "timbre" | "pressure")) {
                let curve_id = field.value.reference().and_then(|r| r.path.first());
                let points = curve_id
                    .and_then(|id| self.document.object(id))
                    .and_then(|c| c.field("points"))
                    .and_then(|f| match &f.value.kind {
                        ValueKind::List(points) => Some(points),
                        _ => None,
                    });
                let expected = if kind == Some("pitch") {
                    CurveDimension::Cents
                } else {
                    CurveDimension::Number
                };
                if points
                    .and_then(|p| p.first())
                    .is_some_and(|point| match &point.kind {
                        ValueKind::Tuple(items) => {
                            items.get(1).and_then(value_dimension_of) != Some(expected)
                        }
                        _ => false,
                    })
                {
                    self.push(
                        DiagnosticCode::Unit,
                        if kind == Some("pitch") {
                            "pitch expression curve values must use cents"
                        } else if kind == Some("pressure") {
                            "pressure expression curve values must be dimensionless"
                        } else if kind == Some("timbre") {
                            "timbre expression curve values must be dimensionless"
                        } else {
                            "gain expression curve values must be dimensionless"
                        },
                        Some(field.span),
                        path.to_vec(),
                        vec!["curve".into()],
                    );
                }
                let validate_unit_interval =
                    match kind {
                        Some("timbre") => curve_id
                            .is_some_and(|id| self.validated_timbre_curves.insert(id.clone())),
                        Some("pressure") => curve_id
                            .is_some_and(|id| self.validated_pressure_curves.insert(id.clone())),
                        _ => false,
                    };
                if validate_unit_interval {
                    if let Some(points) = points {
                        for point in points {
                            if let ValueKind::Tuple(items) = &point.kind {
                                if let Some(Value {
                                    kind: ValueKind::Number(value),
                                    ..
                                }) = items.get(1)
                                {
                                    if value < &BigRational::zero() || value > &BigRational::one() {
                                        self.push(
                                            DiagnosticCode::Range,
                                            if kind == Some("pressure") {
                                                "pressure expression values must be within 0..=1"
                                            } else {
                                                "timbre expression values must be within 0..=1"
                                            },
                                            Some(point.span),
                                            path.to_vec(),
                                            vec!["curve".into()],
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                // Curves can have many note consumers; scan gain ranges only once.
                if kind == Some("gain")
                    && curve_id.is_some_and(|id| self.validated_gain_curves.insert(id.clone()))
                {
                    if let Some(points) = points {
                        for point in points {
                            if let ValueKind::Tuple(items) = &point.kind {
                                if let Some(Value {
                                    kind: ValueKind::Number(gain),
                                    ..
                                }) = items.get(1)
                                {
                                    if gain < &BigRational::zero() {
                                        self.push(
                                            DiagnosticCode::Range,
                                            "gain expression values must be nonnegative",
                                            Some(point.span),
                                            path.to_vec(),
                                            vec!["curve".into()],
                                        );
                                    } else if !gain.to_f64().is_some_and(f64::is_finite) {
                                        self.push(
                                            DiagnosticCode::Nonfinite,
                                            "gain expression values must be finite",
                                            Some(point.span),
                                            path.to_vec(),
                                            vec!["curve".into()],
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn control_number(
        &mut self,
        value: BigRational,
        field: &Field,
        path: &[String],
        finite: bool,
    ) -> Option<BigRational> {
        if value.numer().bits() > 4096 || value.denom().bits() > 4096 {
            self.push(
                DiagnosticCode::ResourceLimit,
                "control rational exceeds bit allowance",
                Some(field.value.span),
                path.to_vec(),
                Vec::new(),
            );
            return None;
        }
        if finite
            && !value
                .to_f64()
                .is_some_and(|v| v.is_finite() && (v != 0. || value.is_zero()))
        {
            self.push(
                DiagnosticCode::Nonfinite,
                "control numeric value is not engine-representable",
                Some(field.value.span),
                path.to_vec(),
                Vec::new(),
            );
            return None;
        }
        Some(value)
    }
    fn validate_control_node(&mut self, object: &Object, path: &[String]) {
        self.reject_children(object, path);
        let lfo = object.field("type").and_then(|f| f.value.as_string()) == Some("core.lfo/1");
        self.check_schema(
            object,
            path,
            &["type"],
            if lfo {
                &["type", "config", "label"]
            } else {
                &["type", "config", "params", "label"]
            },
            &[],
        );
        let mut params = BTreeMap::new();
        let processor = if lfo {
            let Some(config) = self.record_field(object, "config", path).cloned() else {
                self.push(
                    DiagnosticCode::Range,
                    "LFO config with period is required",
                    Some(object.span),
                    path.to_vec(),
                    vec!["config".into()],
                );
                return;
            };
            for (name, field) in &config {
                if !matches!(name.as_str(), "period" | "wave" | "phase") {
                    self.push(
                        DiagnosticCode::UnknownField,
                        "unknown LFO config field",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), name.clone()],
                    );
                }
            }
            let Some(field) = config.get("period") else {
                self.push(
                    DiagnosticCode::Range,
                    "LFO period is required",
                    Some(object.span),
                    path.to_vec(),
                    vec!["config".into(), "period".into()],
                );
                return;
            };
            let clock = if matches!(field.value.kind, ValueKind::Quantity { unit: Unit::Q, .. }) {
                ControlClock::Score
            } else {
                ControlClock::Seconds
            };
            let Some(period) = self
                .quantity(field, &[Unit::Q, Unit::S], path, "period")
                .and_then(|v| self.control_number(v, field, path, false))
            else {
                return;
            };
            if period <= BigRational::zero() {
                self.push(
                    DiagnosticCode::Range,
                    "LFO period must be positive",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["period".into()],
                );
                return;
            }
            let wave = match config.get("wave") {
                None => LfoWave::Sine,
                Some(field) => match field.value.as_symbol() {
                    Some("sine") => LfoWave::Sine,
                    Some("triangle") => LfoWave::Triangle,
                    Some("saw") => LfoWave::Saw,
                    Some("square") => LfoWave::Square,
                    _ => {
                        self.push(
                            DiagnosticCode::Range,
                            "LFO wave must be sine, triangle, saw or square",
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["wave".into()],
                        );
                        return;
                    }
                },
            };
            let phase = if let Some(field) = config.get("phase") {
                let Some(phase) = self
                    .number(field, path, "phase")
                    .and_then(|v| self.control_number(v, field, path, false))
                else {
                    return;
                };
                BigRational::new(
                    phase.numer().mod_floor(phase.denom()),
                    phase.denom().clone(),
                )
            } else {
                BigRational::zero()
            };
            ProcessorV7::Lfo {
                config: LfoConfig {
                    clock,
                    period,
                    wave,
                    phase,
                },
            }
        } else {
            if let Some(config) = self.record_field(object, "config", path).cloned() {
                for (name, field) in config {
                    self.push(
                        DiagnosticCode::UnknownField,
                        format!("constant config has no field `{name}`"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["config".into(), name],
                    );
                }
            }
            if let Some(fields) = self.record_field(object, "params", path).cloned() {
                for (name, field) in fields {
                    if name != "value" {
                        self.push(
                            DiagnosticCode::UnknownField,
                            "constant has only value parameter",
                            Some(field.value.span),
                            path.to_vec(),
                            vec![name],
                        );
                        continue;
                    }
                    if let Some(value) = self
                        .number(&field, path, "value")
                        .and_then(|v| self.control_number(v, &field, path, true))
                    {
                        params.insert("value".into(), value);
                    }
                }
            }
            params
                .entry("value".into())
                .or_insert_with(BigRational::zero);
            ProcessorV7::Constant {}
        };
        self.control_nodes.insert(
            object.id.clone(),
            NodeV7 {
                id: object.id.clone(),
                processor,
                params,
            },
        );
    }
    fn validate_core_modulation(&mut self, object: &Object, path: &[String]) {
        let target = object
            .field("target")
            .and_then(|f| self.resolve_parameter_ref(f, path, None));
        let from = object.field("from").and_then(|f| {
            self.expect_port_ref(
                f,
                "from",
                Some(PortDirection::Output),
                Some(PortKind::Control),
                path,
            )?;
            f.value.reference().cloned()
        });
        let Some(ReferenceTarget::Parameter {
            node,
            parameter,
            unit,
            ..
        }) = target
        else {
            return;
        };
        let Some(field) = object.field("amount") else {
            return;
        };
        let amount = match unit {
            ParameterUnit::Dimensionless => self.number(field, path, "amount"),
            ParameterUnit::Seconds => self.quantity(field, &[Unit::S], path, "amount"),
            ParameterUnit::Hertz => self.quantity(field, &[Unit::Hz], path, "amount"),
            ParameterUnit::Decibels => self.quantity(field, &[Unit::Db], path, "amount"),
            ParameterUnit::Quarter => self.quantity(field, &[Unit::Q], path, "amount"),
        }
        .and_then(|v| self.control_number(v, field, path, true));
        if let (Some(from), Some(amount)) = (from, amount) {
            self.modulations.push(ModulationV7 {
                id: object.id.clone(),
                from: crate::plan::PortRef {
                    node: from.path[0].clone(),
                    port: from.port.unwrap_or_default(),
                },
                target: crate::plan::PortRef {
                    node,
                    port: parameter,
                },
                amount,
            });
        }
    }

    fn validate_modulate_shape(&mut self, object: &Object, path: &[String]) {
        if self.allow_controls {
            self.validate_core_modulation(object, path);
            return;
        }

        if let Some(field) = object.field("target") {
            self.expect_parameter_ref(field, path, Writer::Modulation);
        }
        if let Some(field) = object.field("from") {
            self.expect_port_ref(
                field,
                "from",
                Some(PortDirection::Output),
                Some(PortKind::Control),
                path,
            );
        }
        if let Some(field) = object.field("amount") {
            self.number_or_quantity(field, path, "amount");
        }
    }

    fn validate_asset_shape(&mut self, object: &Object, path: &[String]) {
        let kind = object
            .field("kind")
            .and_then(|field| field.value.as_symbol())
            .map(str::to_owned);
        if kind.is_some() {
            self.validate_enum_field(
                object,
                path,
                "kind",
                &["audio", "blob", "descriptor", "module"],
            );
        }
        if let Some(field) = object.field("builtin") {
            self.validate_builtin_descriptor(object, field, kind.as_deref(), path);
            return;
        }
        if let Some(field) = object.field("path") {
            self.expect_string(field, path, "path");
        }
        if let Some(field) = object.field("hash") {
            if let Some(hash) = self.expect_string(field, path, "hash") {
                let valid = hash.len() == "sha256:".len() + 64
                    && hash.starts_with("sha256:")
                    && hash["sha256:".len()..]
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'));
                if !valid {
                    self.push(
                        DiagnosticCode::Hash,
                        "asset.hash must be sha256: followed by 64 lowercase hexadecimal digits",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["hash".into()],
                    );
                }
            }
        }
        if kind.as_deref() == Some("audio") {
            for name in ["format", "rate", "channels", "frames"] {
                if object.field(name).is_none() {
                    self.push(
                        DiagnosticCode::Range,
                        format!("audio asset requires field `{name}`"),
                        Some(object.span),
                        path.to_vec(),
                        vec![name.into()],
                    );
                }
            }
            if let Some(field) = object.field("format") {
                self.expect_string(field, path, "format");
            }
            if let Some(field) = object.field("rate") {
                if let Some(rate) = self.quantity(field, &[Unit::Hz, Unit::KHz], path, "rate") {
                    if rate <= BigRational::zero() || !is_integer(&rate) {
                        self.push(
                            DiagnosticCode::Range,
                            "audio asset rate must be a positive integer Hz value",
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["rate".into()],
                        );
                    }
                }
            }
            if let Some(field) = object.field("channels") {
                if let Some(channels) = self.integer(field, path, "channels") {
                    if channels <= BigRational::zero() {
                        self.push(
                            DiagnosticCode::Range,
                            "audio asset channels must be positive",
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["channels".into()],
                        );
                    }
                }
            }
            if let Some(field) = object.field("frames") {
                if let Some(frames) = self.integer(field, path, "frames") {
                    if frames < BigRational::zero() {
                        self.push(
                            DiagnosticCode::Range,
                            "audio asset frames must be nonnegative",
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["frames".into()],
                        );
                    }
                }
            }
        } else {
            for name in ["format", "rate", "channels", "frames"] {
                if let Some(field) = object.field(name) {
                    self.push(
                        DiagnosticCode::UnknownField,
                        format!("asset.{name} is only valid when kind = audio"),
                        Some(field.span),
                        path.to_vec(),
                        vec![name.into()],
                    );
                }
            }
        }
    }

    /// §14.3: warp_preserve requires an explicit stretch processor. Only the
    /// core reference algorithm is executable; a module asset or unknown
    /// identity is refused, never replaced by rate warping.
    fn validate_stretch_processor(&mut self, object: &Object, path: &[String]) {
        let Some(field) = object.field("processor") else {
            self.push(
                DiagnosticCode::Range,
                "warp_preserve requires a stretch processor",
                Some(object.span),
                path.to_vec(),
                vec!["processor".into()],
            );
            return;
        };
        match &field.value.kind {
            ValueKind::String(id) if id == crate::warp_clip::CORE_STRETCH_OLA => {}
            ValueKind::String(id) => self.push(
                DiagnosticCode::Capability,
                format!("stretch processor `{id}` is not supported"),
                Some(field.value.span),
                path.to_vec(),
                vec!["processor".into()],
            ),
            ValueKind::Reference(_) => self.push(
                DiagnosticCode::Capability,
                "module-asset stretch processors are an unsupported extension",
                Some(field.value.span),
                path.to_vec(),
                vec!["processor".into()],
            ),
            _ => self.push_type(
                field,
                path,
                "processor",
                "a stretch identifier or module asset",
            ),
        }
    }

    fn validate_audio_transport(&mut self, object: &Object, path: &[String]) {
        if let Some(channels) = self.validate_transport_recipe(object, path) {
            self.audio_clips.insert(
                object.id.clone(),
                AudioClipSource {
                    channels,
                    object: object.clone(),
                },
            );
        }
    }

    /// §9/§14: an `audio` leaf inside a pattern or placement insert. It uses
    /// the top-level transport fields except `track`, and its `at` is a
    /// local musical position. The placement's `out` port carries it.
    fn validate_pattern_audio(&mut self, object: &Object, path: &[String]) {
        self.check_schema(
            object,
            path,
            &["asset", "at", "source", "mode"],
            &[
                "asset",
                "at",
                "source",
                "mode",
                "speed",
                "reverse",
                "gain",
                "fade_in",
                "fade_out",
                "fade_shape",
                "warp",
                "processor",
                "label",
            ],
            &[],
        );
        if let Some(field) = object.field("at") {
            match &field.value.kind {
                ValueKind::Quantity {
                    value,
                    unit: Unit::Q,
                } => {
                    if *value < BigRational::zero() {
                        self.push(
                            DiagnosticCode::Range,
                            "pattern audio.at must be nonnegative",
                            Some(field.value.span),
                            path.to_vec(),
                            vec!["at".into()],
                        );
                    }
                }
                _ => self.push(
                    DiagnosticCode::Unit,
                    "pattern audio.at must be a local q position",
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["at".into()],
                ),
            }
        }
        self.validate_audio_shape(object, path);
        self.reject_children(object, path);
        if !self.catalog {
            self.validate_transport_recipe(object, path);
        }
    }

    /// Collect each placement's audio leaf widths through its pattern's
    /// finite `use` graph and its inserts. One width gives the placement an
    /// `out` port; mixed widths are refused rather than silently remixed.
    fn collect_place_outputs(&mut self, objects: &[Object]) {
        fn leaf_width(validator: &Validator<'_>, leaf: &Object) -> Option<u8> {
            let asset = leaf.field("asset")?.value.reference()?;
            if asset.path.len() != 1 || asset.port.is_some() {
                return None;
            }
            validator
                .audio_sources
                .get(&asset.path[0])
                .map(|source| source.channels)
        }
        fn pattern_widths(
            validator: &Validator<'_>,
            id: &str,
            visiting: &mut BTreeSet<String>,
            widths: &mut BTreeSet<u8>,
            found: &mut bool,
        ) {
            if !visiting.insert(id.to_owned()) || visiting.len() > crate::syntax::MAX_NESTING_DEPTH
            {
                return;
            }
            if let Some(pattern) = validator
                .document
                .object(id)
                .filter(|object| object.kind == "pattern")
            {
                for child in pattern.children.values() {
                    match child.kind.as_str() {
                        "audio" => {
                            *found = true;
                            widths.extend(leaf_width(validator, child));
                        }
                        "use" => {
                            if let Some(target) =
                                child.field("pattern").and_then(|f| ref_object_id(&f.value))
                            {
                                pattern_widths(validator, &target, visiting, widths, found);
                            }
                        }
                        _ => {}
                    }
                }
            }
            visiting.remove(id);
        }
        for place in objects.iter().filter(|object| object.kind == "place") {
            let mut widths = BTreeSet::new();
            let mut found = false;
            if let Some(pattern) = place.field("pattern").and_then(|f| ref_object_id(&f.value)) {
                pattern_widths(
                    self,
                    &pattern,
                    &mut BTreeSet::new(),
                    &mut widths,
                    &mut found,
                );
            }
            for leaf in place
                .children
                .values()
                .filter(|child| child.kind == "insert")
                .flat_map(|insert| insert.children.values())
                .filter(|leaf| leaf.kind == "audio")
            {
                found = true;
                widths.extend(leaf_width(self, leaf));
            }
            if !found {
                continue;
            }
            match widths.len() {
                0 => {}
                1 => {
                    self.place_outputs
                        .insert(place.id.clone(), *widths.first().unwrap());
                }
                _ => self.push(
                    DiagnosticCode::PortType,
                    "audio leaves reached by one placement must share a channel count",
                    Some(place.span),
                    vec![place.id.clone()],
                    Vec::new(),
                ),
            }
        }
    }

    /// Validate an audio transport's mode, asset, source, and warp recipe;
    /// on success return the asset's channel count.
    fn validate_transport_recipe(&mut self, object: &Object, path: &[String]) -> Option<u8> {
        let mode = object.field("mode").and_then(|f| f.value.as_symbol());
        let warp = self.allow_warp && is_warp_mode(mode);
        if !warp && mode != Some("rate") {
            self.push(
                DiagnosticCode::Capability,
                if self.allow_warp {
                    "only rate, warp_rate, and warp_preserve audio modes are supported"
                } else {
                    "only rate audio mode is supported"
                },
                Some(object.span),
                path.to_vec(),
                vec!["mode".into()],
            );
            return None;
        }
        let preserve = mode == Some("warp_preserve");
        let forbidden: &[&str] = match (warp, preserve) {
            (true, true) => &["speed", "reverse"],
            (true, false) => &["speed", "reverse", "processor"],
            (false, _) => &["warp", "processor"],
        };
        for &name in forbidden {
            if let Some(field) = object.field(name) {
                self.push(
                    DiagnosticCode::Range,
                    format!("{} audio forbids {name}", mode.unwrap_or("rate")),
                    Some(field.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
        if preserve {
            self.validate_stretch_processor(object, path);
        }
        let asset_id = object
            .field("asset")
            .and_then(|f| f.value.reference())
            .and_then(|r| (r.path.len() == 1 && r.port.is_none()).then(|| r.path[0].clone()))?;
        let Some(asset) = self.audio_sources.get(&asset_id).cloned() else {
            self.push(
                DiagnosticCode::Reference,
                "audio requires a supported core audio asset",
                Some(object.span),
                path.to_vec(),
                vec!["asset".into()],
            );
            return None;
        };
        let Some(Value {
            kind: ValueKind::List(items),
            ..
        }) = object.field("source").map(|f| &f.value)
        else {
            return None;
        };
        if items.len() != 2 {
            return None;
        }
        let frames: Option<Vec<u64>> = items
            .iter()
            .map(|item| match &item.kind {
                ValueKind::Quantity {
                    value,
                    unit: Unit::Frame,
                } if is_integer(value) => value.to_integer().to_u64(),
                _ => None,
            })
            .collect();
        let Some(frames) = frames else {
            self.push(
                DiagnosticCode::Range,
                "audio source frames must be u64 integers",
                Some(object.span),
                path.to_vec(),
                vec!["source".into()],
            );
            return None;
        };
        if frames[0] >= frames[1] || frames[1] > asset.frames {
            self.push(
                DiagnosticCode::Range,
                "audio source requires 0 <= a < b <= asset.frames",
                Some(object.span),
                path.to_vec(),
                vec!["source".into()],
            );
            return None;
        }
        if warp {
            self.validate_warp_recipe(object, path, frames[0], frames[1]);
        }
        Some(asset.channels)
    }

    fn validate_warp_recipe(&mut self, object: &Object, path: &[String], a: u64, b: u64) {
        if let Some(at) = object.field("at") {
            self.position_q_value(&at.value, path, "at");
        }
        let invalid = |this: &mut Self, message: &str| {
            this.push(
                DiagnosticCode::Range,
                message,
                Some(object.span),
                path.to_vec(),
                vec!["warp".into()],
            );
        };
        let Some(Value {
            kind: ValueKind::List(points),
            ..
        }) = object.field("warp").map(|f| &f.value)
        else {
            invalid(self, "warp_rate requires a warp anchor list");
            return;
        };
        if points.len() > 4096 {
            self.push(
                DiagnosticCode::ResourceLimit,
                "warp anchor allowance exceeded",
                Some(object.span),
                path.to_vec(),
                vec!["warp".into()],
            );
            return;
        }
        if points.len() < 2 {
            invalid(self, "warp requires at least two anchors");
            return;
        }
        let mut previous: Option<(BigRational, u64)> = None;
        for (index, point) in points.iter().enumerate() {
            // Each anchor reports at its own list position, `["warp", i]`.
            let at = ["warp".to_owned(), index.to_string()];
            let anchor = |this: &mut Self, code: DiagnosticCode, message: &str| {
                this.push(code, message, Some(point.span), path.to_vec(), at.to_vec());
            };
            let ValueKind::Tuple(pair) = &point.kind else {
                anchor(
                    self,
                    DiagnosticCode::Unit,
                    "warp anchors must be (local q, source frame) tuples",
                );
                return;
            };
            let [local, source] = pair.as_slice() else {
                anchor(
                    self,
                    DiagnosticCode::Range,
                    "warp anchors have exactly a local q and a source frame",
                );
                return;
            };
            let Some(q) = self.quantity_at(local, &[Unit::Q], path, &at, "warp local position")
            else {
                return;
            };
            let Some(frame) =
                self.quantity_at(source, &[Unit::Frame], path, &at, "warp source frame")
            else {
                return;
            };
            let Some(frame) = is_integer(&frame)
                .then(|| frame.to_integer().to_u64())
                .flatten()
            else {
                anchor(
                    self,
                    DiagnosticCode::Range,
                    "warp frames must be nonnegative u64 integers",
                );
                return;
            };
            if (index == 0 && (!q.is_zero() || frame != a))
                || previous
                    .as_ref()
                    .is_some_and(|(previous_q, previous_frame)| {
                        &q <= previous_q || frame <= *previous_frame
                    })
                || (index + 1 == points.len() && frame != b)
            {
                invalid(
                    self,
                    "warp requires endpoints (0,a), (L,b) and strictly increasing axes",
                );
                return;
            }
            previous = Some((q, frame));
        }
    }

    fn validate_audio_shape(&mut self, object: &Object, path: &[String]) {
        if let Some(field) = object.field("asset") {
            self.expect_object_ref(field, "asset", &["asset"], path);
        }
        if let Some(field) = object.field("at") {
            match &field.value.kind {
                ValueKind::Call { function, .. } if function == "bar" => {
                    self.position_q_value(&field.value, path, "at");
                }
                ValueKind::Quantity {
                    unit: Unit::Q | Unit::S | Unit::Ms,
                    ..
                } => {}
                _ => {
                    self.push_type(field, path, "at", "a q or seconds position");
                }
            }
        }
        if let Some(field) = object.field("source") {
            let valid = self.validate_pair(field, path, "source");
            if valid {
                if let ValueKind::List(items) = &field.value.kind {
                    for (index, item) in items.iter().enumerate() {
                        let at = ["source".to_owned(), index.to_string()];
                        if let Some(frame) =
                            self.quantity_at(item, &[Unit::Frame], path, &at, "source frame")
                        {
                            if frame < BigRational::zero() || !is_integer(&frame) {
                                self.push(
                                    DiagnosticCode::Range,
                                    "audio source frames must be nonnegative integers",
                                    Some(item.span),
                                    path.to_vec(),
                                    vec!["source".into()],
                                );
                            }
                        }
                    }
                }
            }
        }
        if object.field("mode").is_some() {
            self.validate_enum_field(
                object,
                path,
                "mode",
                &["rate", "warp_rate", "warp_preserve"],
            );
        }
        if let Some(field) = object.field("speed") {
            if let Some(speed) = self.number(field, path, "speed") {
                if speed <= BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "audio speed must be positive",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["speed".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("gain") {
            if let Some(gain) = self.number(field, path, "gain") {
                if gain < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        "audio gain must be nonnegative",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["gain".into()],
                    );
                }
            }
        }
        for name in ["fade_in", "fade_out"] {
            if let Some(field) = object.field(name) {
                if let Some(fade) = self.quantity(field, &[Unit::S, Unit::Ms], path, name) {
                    if fade < BigRational::zero() {
                        self.push(
                            DiagnosticCode::Range,
                            format!("audio {name} must be nonnegative"),
                            Some(field.value.span),
                            path.to_vec(),
                            vec![name.into()],
                        );
                    }
                }
            }
        }
        if let Some(field) = object.field("reverse") {
            self.expect_boolean(field, path, "reverse");
        }
        if object.field("fade_shape").is_some() {
            self.validate_enum_field(object, path, "fade_shape", &["linear", "equal_power"]);
        }
        if let Some(field) = object.field("track") {
            self.expect_object_ref(field, "track", &["track"], path);
        }
        if let Some(field) = object.field("processor") {
            // Core stretch identities are strings; the extension form names a
            // module asset. `validate_stretch_processor` owns warp_preserve.
            if !matches!(field.value.kind, ValueKind::String(_)) {
                self.expect_object_ref(field, "processor", &["asset"], path);
            }
        }
        if let Some(field) = object.field("warp") {
            // The native profile checks its bounded tuple list in one pass.
            if !(self.allow_warp
                && is_warp_mode(object.field("mode").and_then(|f| f.value.as_symbol())))
            {
                self.validate_pair_list(field, path, "warp");
            }
        }
    }

    /// A descriptor asset that names a built-in schema instead of a file
    /// (§14.1).
    fn validate_builtin_descriptor(
        &mut self,
        object: &Object,
        field: &Field,
        kind: Option<&str>,
        path: &[String],
    ) {
        for name in ["path", "hash"] {
            if let Some(mixed) = object.field(name) {
                self.push(
                    DiagnosticCode::Asset,
                    "an asset uses either `path` and `hash`, or `builtin`",
                    Some(mixed.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
        if kind.is_some_and(|kind| kind != "descriptor") {
            self.push(
                DiagnosticCode::Asset,
                "only a descriptor asset can name a built-in schema",
                Some(field.span),
                path.to_vec(),
                vec!["builtin".into()],
            );
        }
        if let Some(id) = self.expect_string(field, path, "builtin") {
            if crate::extensions::builtin_schema(&id).is_none() {
                self.push(
                    DiagnosticCode::Reference,
                    format!("unknown built-in schema `{id}`"),
                    Some(field.value.span),
                    path.to_vec(),
                    vec!["builtin".into()],
                );
            }
        }
    }

    fn validate_extension_shape(&mut self, object: &Object, path: &[String]) {
        if let Some(field) = object.field("namespace") {
            self.expect_string(field, path, "namespace");
        }
        if path.len() == 1 {
            for finding in crate::extensions::findings(self.document, object) {
                self.push(
                    finding.code,
                    finding.message,
                    Some(finding.span),
                    path.to_vec(),
                    vec!["namespace".into()],
                );
            }
        }
        if let Some(field) = object.field("schema") {
            self.expect_object_ref(field, "schema", &["asset"], path);
            // A built-in schema belongs to exactly one namespace.
            let document = self.document;
            let builtin = field
                .value
                .reference()
                .filter(|reference| reference.path.len() == 1 && reference.port.is_none())
                .and_then(|reference| document.object(&reference.path[0]))
                .and_then(|asset| asset.field("builtin"))
                .and_then(|builtin| builtin.value.as_string())
                .filter(|builtin| crate::extensions::builtin_schema(builtin).is_some());
            let namespace = object
                .field("namespace")
                .and_then(|namespace| namespace.value.as_string());
            if let (Some(builtin), Some(namespace)) = (builtin, namespace) {
                if builtin != namespace {
                    self.push(
                        DiagnosticCode::Asset,
                        format!("schema must be the built-in schema of `{namespace}`"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["schema".into()],
                    );
                }
            }
        }
        if let Some(field) = object.field("render_affecting") {
            self.expect_boolean(field, path, "render_affecting");
        }
        if let Some(field) = object.field("data") {
            if !matches!(field.value.kind, ValueKind::Record(_)) {
                self.push_type(field, path, "data", "a record");
            }
        }
    }

    fn validate_pattern_cycles(&mut self) {
        let patterns: BTreeSet<String> = self
            .document
            .objects()
            .filter_map(|(id, object)| (object.kind == "pattern").then_some(id.to_owned()))
            .collect();
        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for id in patterns {
            self.visit_pattern(&id, &mut visiting, &mut visited, 0);
        }
    }

    fn visit_pattern(
        &mut self,
        id: &str,
        visiting: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
        depth: usize,
    ) {
        if visited.contains(id) {
            return;
        }
        if depth >= crate::syntax::MAX_NESTING_DEPTH {
            self.push(
                DiagnosticCode::ResourceLimit,
                format!(
                    "pattern reference depth exceeds {}",
                    crate::syntax::MAX_NESTING_DEPTH
                ),
                self.document.object(id).map(|object| object.span),
                vec![id.into()],
                vec!["pattern".into()],
            );
            return;
        }
        visiting.insert(id.to_owned());
        // (use child ID, `pattern` field span, referenced pattern ID)
        let targets: Vec<(String, Span, String)> = self
            .document
            .object(id)
            .map(|pattern| {
                pattern
                    .children
                    .values()
                    .filter(|child| child.kind == "use")
                    .filter_map(|child| {
                        let field = child.field("pattern")?;
                        let target = ref_object_id(&field.value)?;
                        Some((child.id.clone(), field.span, target))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (use_id, span, target) in targets {
            if visiting.contains(&target) {
                // Report the `use` whose reference closes the cycle.
                self.push(
                    DiagnosticCode::PatternCycle,
                    format!("pattern reference graph contains a cycle through `{target}`"),
                    Some(span),
                    vec![id.to_owned(), use_id],
                    vec!["pattern".into()],
                );
                continue;
            }
            if self
                .document
                .object(&target)
                .is_some_and(|object| object.kind == "pattern")
            {
                self.visit_pattern(&target, visiting, visited, depth + 1);
            }
        }
        visiting.remove(id);
        visited.insert(id.to_owned());
    }

    fn validate_connections(&mut self) {
        let count = self
            .document
            .objects()
            .filter(|(_, object)| {
                object.kind == "connect" || (self.allow_controls && object.kind == "modulate")
            })
            .count();
        if count > MAX_SOURCE_CONNECTIONS {
            self.push(
                DiagnosticCode::ResourceLimit,
                "connection count exceeds source limit",
                None,
                Vec::new(),
                Vec::new(),
            );
        }
    }

    fn populate_reference_index(&mut self) {
        let objects: Vec<(String, Object)> = self
            .document
            .objects()
            .map(|(id, object)| (id.to_owned(), object.clone()))
            .collect();
        for (id, object) in objects {
            self.references.insert(
                format!("&{id}"),
                ReferenceTarget::Object {
                    id: id.to_owned(),
                    kind: object.kind.clone(),
                },
            );
            if (object.kind == "audio" && self.audio_clips.contains_key(&id))
                || (object.kind == "place" && self.place_outputs.contains_key(&id))
            {
                for port in self.node_ports(&id).unwrap_or_default() {
                    self.references.insert(
                        format!("&{id}:{}", port.name),
                        ReferenceTarget::Port {
                            node: id.clone(),
                            port: port.name.into(),
                            direction: port.direction,
                            kind: port.kind,
                            channels: port.channels,
                        },
                    );
                }
            }
            if self.control_nodes.contains_key(&id) {
                self.references.insert(
                    format!("&{id}:out"),
                    ReferenceTarget::Port {
                        node: id.clone(),
                        port: "out".into(),
                        direction: PortDirection::Output,
                        kind: PortKind::Control,
                        channels: 1,
                    },
                );
                if self
                    .control_nodes
                    .get(&id)
                    .is_some_and(|n| matches!(n.processor, ProcessorV7::Constant {}))
                {
                    self.references.insert(
                        format!("&{id}.params.value"),
                        ReferenceTarget::Parameter {
                            node: id.clone(),
                            parameter: "value".into(),
                            unit: ParameterUnit::Dimensionless,
                            range: RangePolicy::Error,
                            rate: ParameterRate::Sample,
                        },
                    );
                }
            }
            if object.kind == "node" {
                if self.kit_nodes.contains_key(&id) {
                    for port in self.node_ports(&id).unwrap_or_default() {
                        self.references.insert(
                            format!("&{id}:{}", port.name),
                            ReferenceTarget::Port {
                                node: id.clone(),
                                port: port.name.into(),
                                direction: port.direction,
                                kind: port.kind,
                                channels: port.channels,
                            },
                        );
                    }
                    self.references.insert(
                        format!("&{id}.params.level"),
                        ReferenceTarget::Parameter {
                            node: id.clone(),
                            parameter: "level".into(),
                            unit: ParameterUnit::Dimensionless,
                            range: RangePolicy::Error,
                            rate: ParameterRate::Sample,
                        },
                    );
                }
                if let Some(descriptor) = self.nodes.get(&id).cloned() {
                    for port in ports_for(descriptor.processor, &descriptor.config) {
                        self.references.insert(
                            format!("&{id}:{}", port.name),
                            ReferenceTarget::Port {
                                node: id.to_owned(),
                                port: port.name.to_owned(),
                                direction: port.direction,
                                kind: port.kind,
                                channels: port.channels,
                            },
                        );
                    }
                    for parameter in parameters_for(descriptor.processor) {
                        self.references.insert(
                            format!("&{id}.params.{}", parameter.name),
                            ReferenceTarget::Parameter {
                                node: id.to_owned(),
                                parameter: parameter.name.to_owned(),
                                unit: parameter.unit,
                                range: parameter.range,
                                rate: parameter.rate,
                            },
                        );
                    }
                    if let Some(instrument) = self.instrument_nodes.get(&id) {
                        for port in &instrument.output_ports {
                            self.references.insert(
                                format!("&{id}:{port}"),
                                ReferenceTarget::Port {
                                    node: id.to_owned(),
                                    port: port.clone(),
                                    direction: PortDirection::Output,
                                    kind: PortKind::Audio,
                                    channels: u32::from(instrument.channels),
                                },
                            );
                        }
                        for (name, spec) in &instrument.controls {
                            self.references.insert(
                                format!("&{id}.params.{name}"),
                                ReferenceTarget::Parameter {
                                    node: id.to_owned(),
                                    parameter: name.clone(),
                                    unit: graph_unit(spec.unit),
                                    range: RangePolicy::Error,
                                    rate: spec.rate,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    fn check_curve_target_units(
        &mut self,
        automation: &Object,
        path: &[String],
        target: ReferenceTarget,
    ) {
        let ReferenceTarget::Parameter { unit, node, .. } = target else {
            return;
        };
        let kit_level = self.kit_nodes.contains_key(&node);
        let Some(curve_ref) = automation
            .field("curve")
            .and_then(|field| field.value.reference())
        else {
            return;
        };
        let Some(curve_id) = self
            .document
            .object(
                curve_ref
                    .path
                    .first()
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
            .filter(|object| object.kind == "curve")
            .map(|object| object.id.clone())
        else {
            return;
        };
        let points: Vec<Value> = self
            .document
            .object(&curve_id)
            .and_then(|curve| curve.field("points"))
            .and_then(|field| match &field.value.kind {
                ValueKind::List(items) => Some(items.clone()),
                _ => None,
            })
            .unwrap_or_default();
        for point in &points {
            if let ValueKind::Tuple(items) = &point.kind {
                if let Some(value) = items.get(1) {
                    if kit_level {
                        self.kit_level(value, path);
                    }
                    let compatible = matches!(
                        (unit, value_dimension_of(value)),
                        (ParameterUnit::Dimensionless, Some(CurveDimension::Number))
                            | (ParameterUnit::Seconds, Some(CurveDimension::Seconds))
                            | (ParameterUnit::Hertz, Some(CurveDimension::Hertz))
                            | (ParameterUnit::Decibels, Some(CurveDimension::Decibels))
                            | (ParameterUnit::Quarter, Some(CurveDimension::QuarterNotes))
                    );
                    if !compatible {
                        self.push(
                            DiagnosticCode::Unit,
                            "automation curve values do not match target parameter units",
                            Some(value.span),
                            path.to_vec(),
                            vec!["curve".into()],
                        );
                    }
                }
            }
        }
    }

    fn expect_object_ref(
        &mut self,
        field: &Field,
        name: &str,
        expected: &[&str],
        path: &[String],
    ) -> Option<ReferenceTarget> {
        let Some(reference) = field.value.reference() else {
            self.push_type(field, path, name, "a reference");
            return None;
        };
        if reference.port.is_some() || reference.path.len() != 1 {
            self.push(
                DiagnosticCode::Reference,
                format!("{name} must reference one top-level object"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        }
        let id = &reference.path[0];
        let Some(object) = self.document.object(id) else {
            self.push(
                DiagnosticCode::Reference,
                format!("reference `{id}` does not resolve"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        };
        let object_kind = object.kind.clone();
        if !expected.contains(&object_kind.as_str()) {
            self.push(
                DiagnosticCode::Reference,
                format!(
                    "reference `{id}` has kind {object_kind}, expected {}",
                    expected.join(" or ")
                ),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        }
        Some(ReferenceTarget::Object {
            id: id.clone(),
            kind: object_kind,
        })
    }

    fn expect_port_ref(
        &mut self,
        field: &Field,
        name: &str,
        direction: Option<PortDirection>,
        kind: Option<PortKind>,
        path: &[String],
    ) -> Option<PortDescriptor> {
        let Some(reference) = field.value.reference() else {
            self.push_type(field, path, name, "a port reference");
            return None;
        };
        let Some(port_name) = reference.port.as_deref() else {
            self.push(
                DiagnosticCode::Reference,
                format!("{name} must include a port suffix"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        };
        if reference.path.len() != 1 {
            self.push(
                DiagnosticCode::Reference,
                format!("{name} must reference a top-level node port"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        }
        let node_id = &reference.path[0];
        let Some(ports) = self.node_ports(node_id) else {
            self.push(
                DiagnosticCode::Reference,
                format!(
                    "port reference `{node_id}:{port_name}` does not resolve to a supported node"
                ),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        };
        let port = ports
            .into_iter()
            .find(|port| port.name == port_name)
            .or_else(|| {
                let instrument = self.instrument_nodes.get(node_id)?;
                instrument
                    .output_ports
                    .iter()
                    .any(|port| port == port_name)
                    .then_some(PortDescriptor {
                        name: "piece",
                        direction: PortDirection::Output,
                        kind: PortKind::Audio,
                        channels: u32::from(instrument.channels),
                        accepts_multiple: false,
                        zero_default: true,
                    })
            });
        let Some(port) = port else {
            self.push(
                DiagnosticCode::Reference,
                format!("node `{node_id}` has no port `{port_name}`"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        };
        if direction.is_some_and(|expected| expected != port.direction) {
            self.push(
                DiagnosticCode::PortType,
                format!("port `{port_name}` has the wrong direction"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
        }
        if kind.is_some_and(|expected| expected != port.kind) {
            self.push(
                DiagnosticCode::PortType,
                format!("port `{port_name}` has the wrong kind"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
        }
        Some(port)
    }

    fn expect_parameter_ref(
        &mut self,
        field: &Field,
        path: &[String],
        writer: Writer,
    ) -> Option<ReferenceTarget> {
        self.resolve_parameter_ref(field, path, Some(writer))
    }
    fn resolve_parameter_ref(
        &mut self,
        field: &Field,
        path: &[String],
        writer: Option<Writer>,
    ) -> Option<ReferenceTarget> {
        let Some(reference) = field.value.reference() else {
            self.push_type(field, path, "target", "a node parameter reference");
            return None;
        };
        if reference.port.is_some() || reference.path.len() != 3 || reference.path[1] != "params" {
            self.push(
                DiagnosticCode::Reference,
                "parameter target must be &node.params.parameter",
                Some(field.value.span),
                path.to_vec(),
                vec!["target".into()],
            );
            return None;
        }
        let node_id = &reference.path[0];
        let parameter_name = &reference.path[2];
        let descriptor = self.nodes.get(node_id).cloned();
        let is_kit = self.kit_nodes.contains_key(node_id);
        let is_constant = self
            .control_nodes
            .get(node_id)
            .is_some_and(|n| matches!(n.processor, ProcessorV7::Constant {}));
        if descriptor.is_none() && !is_kit && !is_constant {
            self.push(
                DiagnosticCode::Reference,
                "parameter target node does not resolve to a supported node",
                Some(field.value.span),
                path.to_vec(),
                vec!["target".into()],
            );
            return None;
        };
        let is_instrument = descriptor.as_ref().is_some_and(|d| {
            matches!(
                d.processor,
                ProcessorKind::Instrument | ProcessorKind::Effect
            )
        });
        let parameter = if is_constant {
            (parameter_name == "value").then_some((
                ParameterUnit::Dimensionless,
                RangePolicy::Error,
                ParameterRate::Sample,
            ))
        } else if is_kit {
            (parameter_name == "level").then_some((
                ParameterUnit::Dimensionless,
                RangePolicy::Error,
                ParameterRate::Sample,
            ))
        } else if is_instrument {
            self.instrument_nodes
                .get(node_id)
                .and_then(|instrument| instrument.controls.get(parameter_name))
                .map(|spec| (graph_unit(spec.unit), RangePolicy::Error, spec.rate))
        } else {
            parameters_for(descriptor.as_ref().expect("known core node").processor)
                .into_iter()
                .find(|parameter| parameter.name == parameter_name)
                .map(|parameter| (parameter.unit, parameter.range, parameter.rate))
        };
        let Some((unit, range, rate)) = parameter else {
            self.push(
                DiagnosticCode::Reference,
                format!("node `{node_id}` has no parameter `{parameter_name}`"),
                Some(field.value.span),
                path.to_vec(),
                vec!["target".into()],
            );
            return None;
        };
        if is_instrument && rate == ParameterRate::Reset && writer.is_some() {
            self.push(
                DiagnosticCode::Capability,
                format!(
                    "instrument control `{parameter_name}` is reset-rate and cannot be automated"
                ),
                Some(field.value.span),
                path.to_vec(),
                vec!["target".into()],
            );
            return None;
        }
        let key = format!("{node_id}.{parameter_name}");
        // §12: one parameter may have several automations, which the plan
        // puts in time order and refuses if they overlap. A modulation
        // without controls replaces the parameter and stays its only writer.
        let conflict =
            writer.is_some_and(|writer| match self.automation_writers.insert(key, writer) {
                None => false,
                Some(earlier) => earlier == Writer::Modulation || writer == Writer::Modulation,
            });
        if conflict {
            self.push(
                DiagnosticCode::AutomationWriter,
                "a modulation cannot share a parameter with another writer",
                Some(field.value.span),
                path.to_vec(),
                vec!["target".into()],
            );
        }
        Some(ReferenceTarget::Parameter {
            node: node_id.clone(),
            parameter: parameter_name.clone(),
            unit,
            range,
            rate,
        })
    }

    fn record_field<'b>(
        &mut self,
        object: &'b Object,
        name: &str,
        path: &[String],
    ) -> Option<&'b BTreeMap<String, Field>> {
        let field = object.field(name)?;
        let ValueKind::Record(fields) = &field.value.kind else {
            self.push_type(field, path, name, "a record");
            return None;
        };
        Some(fields)
    }

    fn position_q(&mut self, value: &Value, path: &[String], name: &str) -> Option<BigRational> {
        self.position_q_value(value, path, name)
    }

    fn position_q_value(
        &mut self,
        value: &Value,
        path: &[String],
        name: &str,
    ) -> Option<BigRational> {
        match &value.kind {
            ValueKind::Quantity {
                value,
                unit: Unit::Q,
            } => Some(value.clone()),
            ValueKind::Call { function, args } if function == "bar" => {
                if args.len() == 2 {
                    let bar = self.number_value(&args[0], path, name);
                    let unit = self.number_value(&args[1], path, name);
                    if let (Some(bar), Some(unit)) = (bar, unit) {
                        return self.lower_bar(&bar, &unit, value, path, name);
                    }
                } else {
                    self.push(
                        DiagnosticCode::Range,
                        "bar requires two arguments",
                        Some(value.span),
                        path.to_vec(),
                        vec![name.into()],
                    );
                }
                None
            }
            _ => {
                self.push(
                    DiagnosticCode::Unit,
                    format!("{name} requires a q position"),
                    Some(value.span),
                    path.to_vec(),
                    vec![name.into()],
                );
                None
            }
        }
    }

    fn quantity(
        &mut self,
        field: &Field,
        units: &[Unit],
        path: &[String],
        name: &str,
    ) -> Option<BigRational> {
        self.quantity_value(&field.value, units, path, name)
    }

    fn quantity_value(
        &mut self,
        value: &Value,
        units: &[Unit],
        path: &[String],
        name: &str,
    ) -> Option<BigRational> {
        self.quantity_at(value, units, path, &[name.to_owned()], name)
    }

    /// `quantity_value` for a list item or nested value: diagnostics name
    /// `what` and carry the explicit §23 `field_path`, such as `["points", "1"]`.
    fn quantity_at(
        &mut self,
        value: &Value,
        units: &[Unit],
        path: &[String],
        field_path: &[String],
        what: &str,
    ) -> Option<BigRational> {
        let name = what;
        let ValueKind::Quantity {
            value: number,
            unit,
        } = &value.kind
        else {
            self.push(
                DiagnosticCode::Unit,
                format!("{name} requires an explicit unit"),
                Some(value.span),
                path.to_vec(),
                field_path.to_vec(),
            );
            return None;
        };
        let canonical = match unit {
            Unit::Ms if units.contains(&Unit::S) => {
                number / BigRational::from_integer(BigInt::from(1000))
            }
            Unit::KHz if units.contains(&Unit::Hz) => {
                number * BigRational::from_integer(BigInt::from(1000))
            }
            _ => number.clone(),
        };
        if !units.iter().any(|expected| {
            *expected == *unit
                || (*expected == Unit::S && *unit == Unit::Ms)
                || (*expected == Unit::Hz && *unit == Unit::KHz)
        }) {
            self.push(
                DiagnosticCode::Unit,
                format!(
                    "{name} requires {}",
                    units
                        .iter()
                        .map(|unit| unit.as_str())
                        .collect::<Vec<_>>()
                        .join(" or ")
                ),
                Some(value.span),
                path.to_vec(),
                field_path.to_vec(),
            );
            return None;
        }
        Some(canonical)
    }

    fn number(&mut self, field: &Field, path: &[String], name: &str) -> Option<BigRational> {
        self.number_value(&field.value, path, name)
    }

    /// Build the project's meter map when every point is well formed, so
    /// global `bar(b,u)` positions can be range-checked like `q` positions.
    /// Malformed meters are reported by `validate_meter` and leave bars
    /// unresolved here.
    fn resolve_project_meter(&self, project: &Object) -> Option<MeterMap> {
        let ValueKind::Reference(reference) = &project.field("meter")?.value.kind else {
            return None;
        };
        let [id] = reference.path.as_slice() else {
            return None;
        };
        let meter = self.document.objects.get(id)?;
        if meter.kind != "meter" {
            return None;
        }
        let ValueKind::List(points) = &meter.field("points")?.value.kind else {
            return None;
        };
        let mut resolved = Vec::with_capacity(points.len());
        for point in points {
            let ValueKind::Tuple(items) = &point.kind else {
                return None;
            };
            let [position, numerator, denominator] = items.as_slice() else {
                return None;
            };
            let ValueKind::Quantity {
                value: position,
                unit: Unit::Q,
            } = &position.kind
            else {
                return None;
            };
            let small = |value: &Value| match &value.kind {
                ValueKind::Number(number) if number.is_integer() => number.to_integer().to_u32(),
                _ => None,
            };
            resolved.push(MeterPoint::new(
                position.clone(),
                small(numerator)?,
                small(denominator)?,
            ));
        }
        MeterMap::new(resolved).ok()
    }

    fn lower_bar(
        &mut self,
        bar: &BigRational,
        unit: &BigRational,
        value: &Value,
        path: &[String],
        name: &str,
    ) -> Option<BigRational> {
        if !bar.is_integer() {
            self.push(
                DiagnosticCode::Range,
                "bar number must be an integer",
                Some(value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        }
        let Some(bar) = bar.to_integer().to_i64() else {
            self.push(
                DiagnosticCode::ResourceLimit,
                "bar number exceeds the signed 64-bit bound",
                Some(value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return None;
        };
        let meter = self.project_meter.as_ref()?;
        match meter.bar_to_q(bar, unit) {
            Ok(position) => Some(position),
            Err(error) => {
                let code = match error.code {
                    MusicErrorCode::Tempo => DiagnosticCode::Tempo,
                    MusicErrorCode::MeterBoundary => DiagnosticCode::MeterBoundary,
                    MusicErrorCode::Capability => DiagnosticCode::Capability,
                    MusicErrorCode::Nonfinite => DiagnosticCode::Nonfinite,
                    MusicErrorCode::ResourceLimit => DiagnosticCode::ResourceLimit,
                    MusicErrorCode::TimePrecision => DiagnosticCode::TimePrecision,
                    MusicErrorCode::Range | MusicErrorCode::Pitch => DiagnosticCode::Range,
                };
                self.push(
                    code,
                    error.message,
                    Some(value.span),
                    path.to_vec(),
                    vec![name.into()],
                );
                None
            }
        }
    }

    fn number_value(&mut self, value: &Value, path: &[String], name: &str) -> Option<BigRational> {
        self.number_at(value, path, &[name.to_owned()], name)
    }

    /// `number_value` reporting at an explicit field path.
    fn number_at(
        &mut self,
        value: &Value,
        path: &[String],
        field_path: &[String],
        what: &str,
    ) -> Option<BigRational> {
        let ValueKind::Number(number) = &value.kind else {
            self.push(
                DiagnosticCode::Unit,
                format!("{what} requires a dimensionless number"),
                Some(value.span),
                path.to_vec(),
                field_path.to_vec(),
            );
            return None;
        };
        Some(number.clone())
    }

    fn integer(&mut self, field: &Field, path: &[String], name: &str) -> Option<BigRational> {
        let value = self.number(field, path, name)?;
        if !is_integer(&value) {
            self.push(
                DiagnosticCode::Range,
                format!("{name} must be an integer"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            None
        } else {
            Some(value)
        }
    }

    /// `integer_value` reporting at an explicit field path.
    fn integer_at(
        &mut self,
        value: &Value,
        path: &[String],
        field_path: &[String],
        what: &str,
    ) -> Option<BigRational> {
        let number = self.number_at(value, path, field_path, what)?;
        if !is_integer(&number) {
            self.push(
                DiagnosticCode::Range,
                format!("{what} must be an integer"),
                Some(value.span),
                path.to_vec(),
                field_path.to_vec(),
            );
            None
        } else {
            Some(number)
        }
    }

    fn number_nonnegative(&mut self, field: &Field, path: &[String], name: &str) -> bool {
        self.number_at(&field.value, path, &["params".into(), name.into()], name)
            .is_some_and(|value| {
                if value < BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        format!("{name} must be nonnegative"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["params".into(), name.into()],
                    );
                    false
                } else {
                    true
                }
            })
    }

    fn number_or_quantity(&mut self, field: &Field, path: &[String], name: &str) {
        if !matches!(
            field.value.kind,
            ValueKind::Number(_) | ValueKind::Quantity { .. }
        ) {
            self.push_type(field, path, name, "a number or quantity");
        }
    }

    fn validate_unit_range_field(
        &mut self,
        object: &Object,
        path: &[String],
        name: &str,
        low: BigRational,
        high: BigRational,
    ) {
        if let Some(field) = object.field(name) {
            self.validate_unit_range_value(&field.value, path, name, low, high);
        }
    }

    fn validate_unit_range_value(
        &mut self,
        value: &Value,
        path: &[String],
        name: &str,
        low: BigRational,
        high: BigRational,
    ) {
        if let Some(number) = self.number_value(value, path, name) {
            if number < low || number > high {
                self.push(
                    DiagnosticCode::Range,
                    format!("{name} is outside its valid range"),
                    Some(value.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
    }

    fn validate_seconds(&mut self, object: &Object, path: &[String], name: &str) {
        if let Some(field) = object.field(name) {
            self.validate_seconds_value(&field.value, path, name);
        }
    }

    /// `slur`, a boolean, and `slide`, a duration from 0 s to 250 ms: how a
    /// connected note continues the note before it (§8.3).
    fn validate_join_fields(&mut self, object: &Object, path: &[String]) {
        if let Some(field) = object.field("slur") {
            self.expect_boolean(field, path, "slur");
        }
        if let Some(field) = object.field("slide") {
            if let Some(seconds) =
                self.quantity_value(&field.value, &[Unit::S, Unit::Ms], path, "slide")
            {
                if seconds < BigRational::zero() || seconds > BigRational::new(1.into(), 4.into()) {
                    self.push(
                        DiagnosticCode::Range,
                        "slide must be from 0s to 250ms",
                        Some(field.value.span),
                        path.to_vec(),
                        vec!["slide".into()],
                    );
                }
            }
        }
    }

    fn validate_seconds_value(&mut self, value: &Value, path: &[String], name: &str) {
        self.quantity_value(value, &[Unit::S, Unit::Ms], path, name);
    }

    fn validate_positive_integer_field(&mut self, object: &Object, path: &[String], name: &str) {
        if let Some(field) = object.field(name) {
            if let Some(value) = self.integer(field, path, name) {
                if value <= BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        format!("{name} must be positive"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec![name.into()],
                    );
                }
            }
        }
    }

    fn validate_positive_dimensionless_field(
        &mut self,
        object: &Object,
        path: &[String],
        name: &str,
    ) {
        if let Some(field) = object.field(name) {
            if let Some(value) = self.number(field, path, name) {
                if value <= BigRational::zero() {
                    self.push(
                        DiagnosticCode::Range,
                        format!("{name} must be positive"),
                        Some(field.value.span),
                        path.to_vec(),
                        vec![name.into()],
                    );
                }
            }
        }
    }

    fn validate_quantity_field(
        &mut self,
        object: &Object,
        path: &[String],
        name: &str,
        units: &[Unit],
    ) {
        if let Some(field) = object.field(name) {
            self.quantity(field, units, path, name);
        }
    }

    fn validate_enum_field(
        &mut self,
        object: &Object,
        path: &[String],
        name: &str,
        allowed: &[&str],
    ) {
        if let Some(field) = object.field(name) {
            let Some(symbol) = field.value.as_symbol() else {
                self.push_type(field, path, name, "an enum symbol");
                return;
            };
            if !allowed.contains(&symbol) {
                self.push(
                    DiagnosticCode::Range,
                    format!("{name} must be one of {}", allowed.join(", ")),
                    Some(field.value.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
    }

    fn validate_pair(&mut self, field: &Field, path: &[String], name: &str) -> bool {
        let ValueKind::List(items) = &field.value.kind else {
            self.push_type(field, path, name, "a two-item list");
            return false;
        };
        if items.len() != 2 {
            self.push(
                DiagnosticCode::Range,
                format!("{name} must contain two items"),
                Some(field.value.span),
                path.to_vec(),
                vec![name.into()],
            );
            return false;
        }
        true
    }

    fn validate_pair_list(&mut self, field: &Field, path: &[String], name: &str) {
        let ValueKind::List(items) = &field.value.kind else {
            self.push_type(field, path, name, "a list");
            return;
        };
        for item in items {
            if !matches!(item.kind, ValueKind::Tuple(ref tuple) if tuple.len() == 2) {
                self.push(
                    DiagnosticCode::Range,
                    format!("{name} entries must be two-item tuples"),
                    Some(item.span),
                    path.to_vec(),
                    vec![name.into()],
                );
            }
        }
    }

    fn expect_string(&mut self, field: &Field, path: &[String], name: &str) -> Option<String> {
        match &field.value.kind {
            ValueKind::String(value) => Some(value.clone()),
            _ => {
                self.push_type(field, path, name, "a string");
                None
            }
        }
    }

    fn expect_boolean(&mut self, field: &Field, path: &[String], name: &str) -> Option<bool> {
        match field.value.kind {
            ValueKind::Boolean(value) => Some(value),
            _ => {
                self.push_type(field, path, name, "a boolean");
                None
            }
        }
    }

    fn push_type(&mut self, field: &Field, path: &[String], name: &str, expected: &str) {
        self.push(
            DiagnosticCode::Unit,
            format!("{name} must be {expected}"),
            Some(field.value.span),
            path.to_vec(),
            vec![name.into()],
        );
    }

    fn push_type_value(&mut self, value: &Value, path: &[String], expected: &str) {
        self.push(
            DiagnosticCode::Unit,
            format!("value must be {expected}"),
            Some(value.span),
            path.to_vec(),
            Vec::new(),
        );
    }

    fn push(
        &mut self,
        code: DiagnosticCode,
        message: impl Into<String>,
        span: Option<Span>,
        object_path: Vec<String>,
        field_path: Vec<String>,
    ) {
        let (object_path, field_path) = self.split_source_path(object_path, field_path);
        self.diagnostics.push(
            Diagnostic::error(code, message, span)
                .object_path(object_path)
                .field_path(field_path),
        );
    }

    /// Keep only authored object/child IDs in the object path. Trailing
    /// segments that name fields or list positions move to the field path.
    fn split_source_path(
        &self,
        object_path: Vec<String>,
        field_path: Vec<String>,
    ) -> (Vec<String>, Vec<String>) {
        let Some(mut object) = object_path
            .first()
            .and_then(|id| self.document.objects.get(id))
        else {
            return (object_path, field_path);
        };
        let mut matched = 1;
        while let Some(child) = object_path
            .get(matched)
            .and_then(|id| object.children.get(id))
        {
            object = child;
            matched += 1;
        }
        if matched == object_path.len() {
            return (object_path, field_path);
        }
        let mut object_path = object_path;
        let mut moved = object_path.split_off(matched);
        moved.extend(field_path);
        (object_path, moved)
    }
}

fn count_children(object: &Object) -> usize {
    object
        .children
        .values()
        .map(|child| 1 + count_children(child))
        .sum()
}

fn is_known_kind(kind: &str) -> bool {
    matches!(
        kind,
        "project"
            | "tempo"
            | "meter"
            | "tuning"
            | "pattern"
            | "track"
            | "place"
            | "groove"
            | "vary"
            | "voicing"
            | "vibrato"
            | "harmony"
            | "voicings"
            | "curve"
            | "automation"
            | "modulate"
            | "asset"
            | "audio"
            | "node"
            | "connect"
            | "region"
            | "extension"
            | "note"
            | "chord"
            | "hit"
            | "message"
            | "use"
            | "phrase"
            | "expression"
            | "override"
            | "insert"
    )
}

fn child_path(parent: &[String], id: &str) -> Vec<String> {
    let mut path = parent.to_vec();
    path.push(id.to_owned());
    path
}

fn field_path(parent: &[String], field: &str) -> Vec<String> {
    let mut path = parent.to_vec();
    path.push(field.to_owned());
    path
}

fn is_integer(value: &BigRational) -> bool {
    value.denom() == &BigInt::from(1)
}

fn value_type(value: &Value) -> ValueType {
    match &value.kind {
        ValueKind::Number(_) => ValueType::Number,
        ValueKind::Quantity { unit, .. } => ValueType::Quantity(*unit),
        ValueKind::String(_) => ValueType::String,
        ValueKind::Symbol(_) => ValueType::Symbol,
        ValueKind::Boolean(_) => ValueType::Boolean,
        ValueKind::Reference(_) => ValueType::Reference,
        ValueKind::Call { .. } => ValueType::Call,
        ValueKind::List(_) => ValueType::List,
        ValueKind::Tuple(_) => ValueType::Tuple,
        ValueKind::Record(_) => ValueType::Record,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CurveDimension {
    Number,
    Seconds,
    Hertz,
    QuarterNotes,
    Frames,
    BeatsPerMinute,
    Cents,
    Decibels,
}

fn value_dimension_of(value: &Value) -> Option<CurveDimension> {
    match value.kind {
        ValueKind::Number(_) => Some(CurveDimension::Number),
        ValueKind::Quantity { unit, .. } => Some(match unit {
            Unit::S | Unit::Ms => CurveDimension::Seconds,
            Unit::Hz | Unit::KHz => CurveDimension::Hertz,
            Unit::Q => CurveDimension::QuarterNotes,
            Unit::Frame => CurveDimension::Frames,
            Unit::Bpm => CurveDimension::BeatsPerMinute,
            Unit::Ct => CurveDimension::Cents,
            Unit::Db => CurveDimension::Decibels,
        }),
        _ => None,
    }
}

/// A seconds or milliseconds quantity in seconds.
fn seconds_of(value: &Value) -> Option<BigRational> {
    match &value.kind {
        ValueKind::Quantity {
            value,
            unit: Unit::S,
        } => Some(value.clone()),
        ValueKind::Quantity {
            value,
            unit: Unit::Ms,
        } => Some(value / BigRational::from_integer(BigInt::from(1000))),
        _ => None,
    }
}

fn numeric_value(value: &Value) -> Option<BigRational> {
    match &value.kind {
        ValueKind::Number(value) => Some(value.clone()),
        ValueKind::Quantity { value, .. } => Some(value.clone()),
        _ => None,
    }
}

fn reference_key(reference: &Reference) -> String {
    let mut key = String::from("&");
    key.push_str(&reference.path.join("."));
    if let Some(port) = &reference.port {
        key.push(':');
        key.push_str(port);
    }
    key
}

fn ref_object_id(value: &Value) -> Option<String> {
    value.reference().and_then(|reference| {
        (reference.port.is_none() && reference.path.len() == 1).then(|| reference.path[0].clone())
    })
}

fn ports_for(
    processor: ProcessorKind,
    config: &BTreeMap<String, BigRational>,
) -> Vec<PortDescriptor> {
    if let Some(native) = native_kind_processor(processor) {
        let channels = config.get("channels").and_then(|v| v.to_u32()).unwrap_or(1);
        let mut ports = vec![
            PortDescriptor {
                name: "in",
                direction: PortDirection::Input,
                kind: PortKind::Audio,
                channels,
                accepts_multiple: false,
                zero_default: false,
            },
            PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels,
                accepts_multiple: false,
                zero_default: true,
            },
        ];
        if let Processor::Compressor {
            sidechain_channels: Some(sidechain),
            ..
        } = native
        {
            ports.push(PortDescriptor {
                name: "sidechain",
                direction: PortDirection::Input,
                kind: PortKind::Audio,
                channels: u32::from(sidechain),
                accepts_multiple: false,
                zero_default: false,
            });
        }
        return ports;
    }
    match processor {
        ProcessorKind::Eq(_)
        | ProcessorKind::Compressor(_)
        | ProcessorKind::Reverb
        | ProcessorKind::Limiter => {
            unreachable!()
        }
        ProcessorKind::Sine => vec![
            PortDescriptor {
                name: "events",
                direction: PortDirection::Input,
                kind: PortKind::Events,
                channels: 0,
                accepts_multiple: true,
                zero_default: true,
            },
            PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels: 1,
                accepts_multiple: false,
                zero_default: true,
            },
        ],
        ProcessorKind::OnePole
        | ProcessorKind::Gain
        | ProcessorKind::Fader
        | ProcessorKind::Delay
        | ProcessorKind::Convolve => {
            let channels = config
                .get("channels")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            vec![
                PortDescriptor {
                    name: "in",
                    direction: PortDirection::Input,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: false,
                    zero_default: false,
                },
                PortDescriptor {
                    name: "out",
                    direction: PortDirection::Output,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: false,
                    zero_default: true,
                },
            ]
        }
        ProcessorKind::Matrix => {
            let inputs = config
                .get("inputs")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            let outputs = config
                .get("outputs")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            vec![
                PortDescriptor {
                    name: "in",
                    direction: PortDirection::Input,
                    kind: PortKind::Audio,
                    channels: inputs,
                    accepts_multiple: false,
                    zero_default: false,
                },
                PortDescriptor {
                    name: "out",
                    direction: PortDirection::Output,
                    kind: PortKind::Audio,
                    channels: outputs,
                    accepts_multiple: false,
                    zero_default: true,
                },
            ]
        }
        ProcessorKind::Noise => {
            let channels = config
                .get("channels")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            vec![PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels,
                accepts_multiple: false,
                zero_default: true,
            }]
        }
        ProcessorKind::Pan => vec![
            PortDescriptor {
                name: "in",
                direction: PortDirection::Input,
                kind: PortKind::Audio,
                channels: 1,
                accepts_multiple: false,
                zero_default: false,
            },
            PortDescriptor {
                name: "out",
                direction: PortDirection::Output,
                kind: PortKind::Audio,
                channels: 2,
                accepts_multiple: false,
                zero_default: true,
            },
        ],
        ProcessorKind::Sum => {
            let channels = config
                .get("channels")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            vec![
                PortDescriptor {
                    name: "in",
                    direction: PortDirection::Input,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: true,
                    zero_default: true,
                },
                PortDescriptor {
                    name: "out",
                    direction: PortDirection::Output,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: false,
                    zero_default: true,
                },
            ]
        }
        ProcessorKind::Instrument => {
            let channels = config
                .get("channels")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            vec![
                PortDescriptor {
                    name: "events",
                    direction: PortDirection::Input,
                    kind: PortKind::Events,
                    channels: 0,
                    accepts_multiple: true,
                    zero_default: true,
                },
                PortDescriptor {
                    name: "out",
                    direction: PortDirection::Output,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: false,
                    zero_default: true,
                },
            ]
        }
        ProcessorKind::Effect => {
            let channels = config
                .get("channels")
                .and_then(|value| value.to_u32())
                .unwrap_or(1);
            let inputs = config
                .get("inputs")
                .and_then(|value| value.to_u32())
                .unwrap_or(channels);
            vec![
                PortDescriptor {
                    name: "in",
                    direction: PortDirection::Input,
                    kind: PortKind::Audio,
                    channels: inputs,
                    accepts_multiple: true,
                    zero_default: false,
                },
                PortDescriptor {
                    name: "out",
                    direction: PortDirection::Output,
                    kind: PortKind::Audio,
                    channels,
                    accepts_multiple: false,
                    zero_default: true,
                },
            ]
        }
    }
}

fn parameters_for(processor: ProcessorKind) -> Vec<ParameterDescriptor> {
    if let Some(native) = native_kind_processor(processor) {
        return crate::plan::production_defaults(&native)
            .keys()
            .map(|name| ParameterDescriptor {
                name: match name.as_str() {
                    "frequency" => "frequency",
                    "q" => "q",
                    "gain" => "gain",
                    "threshold" => "threshold",
                    "ratio" => "ratio",
                    "knee" => "knee",
                    "attack" => "attack",
                    "release" => "release",
                    "makeup" => "makeup",
                    "decay" => "decay",
                    "mix" => "mix",
                    "ceiling" => "ceiling",
                    _ => unreachable!(),
                },
                unit: match name.as_str() {
                    "frequency" => ParameterUnit::Hertz,
                    "gain" | "threshold" | "knee" | "makeup" | "ceiling" => ParameterUnit::Decibels,
                    "attack" | "release" | "decay" => ParameterUnit::Seconds,
                    _ => ParameterUnit::Dimensionless,
                },
                range: RangePolicy::Error,
                rate: ParameterRate::Sample,
            })
            .collect();
    }
    match processor {
        ProcessorKind::Eq(_)
        | ProcessorKind::Compressor(_)
        | ProcessorKind::Reverb
        | ProcessorKind::Limiter => {
            unreachable!()
        }
        ProcessorKind::Convolve => vec![
            ParameterDescriptor {
                name: "mix",
                unit: ParameterUnit::Dimensionless,
                range: RangePolicy::Error,
                rate: ParameterRate::Sample,
            },
            ParameterDescriptor {
                name: "gain",
                unit: ParameterUnit::Decibels,
                range: RangePolicy::Error,
                rate: ParameterRate::Sample,
            },
        ],
        ProcessorKind::Sine => vec![
            ParameterDescriptor {
                name: "attack",
                unit: ParameterUnit::Seconds,
                range: RangePolicy::Error,
                rate: ParameterRate::NoteOn,
            },
            ParameterDescriptor {
                name: "release",
                unit: ParameterUnit::Seconds,
                range: RangePolicy::Error,
                rate: ParameterRate::NoteOff,
            },
            ParameterDescriptor {
                name: "level",
                unit: ParameterUnit::Dimensionless,
                range: RangePolicy::Error,
                rate: ParameterRate::Sample,
            },
        ],
        ProcessorKind::OnePole => vec![ParameterDescriptor {
            name: "cutoff",
            unit: ParameterUnit::Hertz,
            range: RangePolicy::Error,
            rate: ParameterRate::Sample,
        }],
        ProcessorKind::Gain => vec![ParameterDescriptor {
            name: "gain",
            unit: ParameterUnit::Dimensionless,
            range: RangePolicy::Error,
            rate: ParameterRate::Sample,
        }],
        ProcessorKind::Fader => vec![ParameterDescriptor {
            name: "level",
            unit: ParameterUnit::Decibels,
            range: RangePolicy::Error,
            rate: ParameterRate::Sample,
        }],
        ProcessorKind::Matrix => Vec::new(),
        ProcessorKind::Delay => Vec::new(),
        ProcessorKind::Noise => Vec::new(),
        ProcessorKind::Pan => vec![ParameterDescriptor {
            name: "pan",
            unit: ParameterUnit::Dimensionless,
            range: RangePolicy::Clamp,
            rate: ParameterRate::Sample,
        }],
        ProcessorKind::Sum => Vec::new(),
        ProcessorKind::Instrument | ProcessorKind::Effect => Vec::new(),
    }
}

fn graph_unit(unit: GraphUnit) -> ParameterUnit {
    match unit {
        GraphUnit::Dimensionless => ParameterUnit::Dimensionless,
        GraphUnit::Seconds => ParameterUnit::Seconds,
        GraphUnit::Hertz => ParameterUnit::Hertz,
        GraphUnit::Quarter => ParameterUnit::Quarter,
    }
}

trait TupleItem {
    fn tuple_item(&self, index: usize) -> Value;
}

impl TupleItem for Value {
    fn tuple_item(&self, index: usize) -> Value {
        match &self.kind {
            ValueKind::Tuple(items) => items
                .get(index)
                .cloned()
                .unwrap_or_else(|| Value::new(ValueKind::Number(BigRational::zero()), self.span)),
            _ => Value::new(ValueKind::Number(BigRational::zero()), self.span),
        }
    }
}

fn native_kind_processor(kind: ProcessorKind) -> Option<Processor> {
    Some(match kind {
        ProcessorKind::Eq(mode) => Processor::Eq { channels: 1, mode },
        ProcessorKind::Compressor(sidechain_channels) => Processor::Compressor {
            channels: 1,
            sidechain_channels,
        },
        ProcessorKind::Reverb => Processor::Reverb {
            channels: 1,
            predelay_frames: 0,
            damping: BigRational::new(1.into(), 2.into()),
        },
        ProcessorKind::Limiter => Processor::Limiter {
            channels: 1,
            lookahead_frames: 72,
        },
        _ => return None,
    })
}

/// Validate and lower the native processor surface once for both source checking and compilation.
pub(crate) fn production_node(object: &Object) -> Result<crate::plan::Node, Diagnostic> {
    let error = |code, field: &str, message: &str| {
        let mut d = Diagnostic::error(
            code,
            message,
            object
                .field(field.split('.').next().unwrap_or(field))
                .map(|f| f.value.span)
                .or(Some(object.span)),
        );
        d.object_path = vec![object.id.clone()];
        d.field_path = field.split('.').map(str::to_owned).collect();
        d
    };
    let record = |field: &str| -> Result<BTreeMap<String, Field>, Diagnostic> {
        match object.field(field) {
            Some(f) => match &f.value.kind {
                ValueKind::Record(r) => Ok(r.clone()),
                _ => Err(error(DiagnosticCode::Unit, field, "expected a record")),
            },
            None if field == "params" => Ok(BTreeMap::new()),
            None => Err(error(
                DiagnosticCode::Range,
                field,
                "required config is missing",
            )),
        }
    };
    for name in ["implementation", "state"] {
        if object.field(name).is_some() {
            return Err(error(
                DiagnosticCode::Capability,
                name,
                "native processors cannot declare implementation or state",
            ));
        }
    }
    let config = record("config")?;
    let params = record("params")?;
    let number =
        |value: &Value, expected: Option<Unit>, path: &str| -> Result<BigRational, Diagnostic> {
            match (&value.kind, expected) {
                (ValueKind::Number(n), None) => Ok(n.clone()),
                (ValueKind::Quantity { value: n, unit }, Some(wanted)) if *unit == wanted => {
                    Ok(n.clone())
                }
                (
                    ValueKind::Quantity {
                        value: n,
                        unit: Unit::Ms,
                    },
                    Some(Unit::S),
                ) => Ok(n / BigRational::from_integer(1000.into())),
                (
                    ValueKind::Quantity {
                        value: n,
                        unit: Unit::KHz,
                    },
                    Some(Unit::Hz),
                ) => Ok(n * BigRational::from_integer(1000.into())),
                _ => Err(error(
                    DiagnosticCode::Unit,
                    path,
                    "wrong native parameter unit",
                )),
            }
        };
    let channel = |name: &str| -> Result<u8, Diagnostic> {
        let f = config.get(name).ok_or_else(|| {
            error(
                DiagnosticCode::Range,
                &format!("config.{name}"),
                "required channel count is missing",
            )
        })?;
        let n = number(&f.value, None, &format!("config.{name}"))?;
        if !n.is_integer() || n < BigRational::one() || n > BigRational::from_integer(2.into()) {
            return Err(error(
                DiagnosticCode::Range,
                &format!("config.{name}"),
                "channels must be 1 or 2",
            ));
        }
        Ok(n.to_integer().to_u8().unwrap())
    };
    let symbol = |name: &str, default: Option<&str>| -> Result<String, Diagnostic> {
        match config.get(name) {
            Some(f) => match &f.value.kind {
                ValueKind::Symbol(v) => Ok(v.clone()),
                _ => Err(error(
                    DiagnosticCode::Unit,
                    &format!("config.{name}"),
                    "expected symbol",
                )),
            },
            None => default.map(str::to_owned).ok_or_else(|| {
                error(
                    DiagnosticCode::Range,
                    &format!("config.{name}"),
                    "required configuration is missing",
                )
            }),
        }
    };
    let channels = channel("channels")?;
    let kind = object
        .field("type")
        .and_then(|f| f.value.as_string())
        .unwrap_or("");
    let (processor, allowed): (Processor, &[&str]) = match kind {
        "fx.eq/1" => {
            let mode = match symbol("mode", None)?.as_str() {
                "peak" => EqMode::Peak,
                "low_shelf" => EqMode::LowShelf,
                "high_shelf" => EqMode::HighShelf,
                "low_pass" => EqMode::LowPass,
                "high_pass" => EqMode::HighPass,
                _ => {
                    return Err(error(
                        DiagnosticCode::Range,
                        "config.mode",
                        "unknown EQ mode",
                    ))
                }
            };
            (Processor::Eq { channels, mode }, &["channels", "mode"])
        }
        "fx.compressor/1" => {
            let sidechain_channels = match symbol("detector", Some("internal"))?.as_str() {
                "internal" => None,
                "external" => Some(channel("sidechain_channels")?),
                _ => {
                    return Err(error(
                        DiagnosticCode::Range,
                        "config.detector",
                        "unknown detector",
                    ))
                }
            };
            let allowed: &[&str] = if sidechain_channels.is_some() {
                &["channels", "detector", "sidechain_channels"]
            } else {
                &["channels", "detector"]
            };
            (
                Processor::Compressor {
                    channels,
                    sidechain_channels,
                },
                allowed,
            )
        }
        "fx.reverb/1" => {
            let predelay = config
                .get("predelay")
                .map(|f| number(&f.value, Some(Unit::S), "config.predelay"))
                .transpose()?
                .unwrap_or_else(BigRational::zero);
            let damping = config
                .get("damping")
                .map(|f| number(&f.value, None, "config.damping"))
                .transpose()?
                .unwrap_or_else(|| BigRational::new(1.into(), 2.into()));
            if predelay < BigRational::zero()
                || predelay > BigRational::new(1.into(), 4.into())
                || damping < BigRational::zero()
                || damping > BigRational::one()
            {
                return Err(error(
                    DiagnosticCode::Range,
                    "config",
                    "reverb config is outside its range",
                ));
            }
            let frames = (predelay * BigRational::from_integer(48000.into()))
                .ceil()
                .to_integer()
                .to_u32()
                .unwrap();
            (
                Processor::Reverb {
                    channels,
                    predelay_frames: frames,
                    damping,
                },
                &["channels", "predelay", "damping"],
            )
        }
        "fx.limiter/1" => {
            // Lookahead is technical latency: 0.25 through 10 ms, rounded to
            // the nearest 48 kHz frame (12 through 480 frames).
            let lookahead = config
                .get("lookahead")
                .map(|f| number(&f.value, Some(Unit::S), "config.lookahead"))
                .transpose()?
                .unwrap_or_else(|| BigRational::new(3.into(), 2000.into()));
            if lookahead < BigRational::new(1.into(), 4000.into())
                || lookahead > BigRational::new(1.into(), 100.into())
            {
                return Err(error(
                    DiagnosticCode::Range,
                    "config.lookahead",
                    "limiter lookahead must be 0.25 through 10 ms",
                ));
            }
            let frames = (lookahead * BigRational::from_integer(48000.into())
                + BigRational::new(1.into(), 2.into()))
            .floor()
            .to_integer()
            .to_u32()
            .unwrap();
            (
                Processor::Limiter {
                    channels,
                    lookahead_frames: frames,
                },
                &["channels", "lookahead"],
            )
        }
        _ => {
            return Err(error(
                DiagnosticCode::Capability,
                "type",
                "unsupported production processor",
            ))
        }
    };
    for name in config.keys() {
        if !allowed.contains(&name.as_str()) {
            return Err(error(
                DiagnosticCode::UnknownField,
                &format!("config.{name}"),
                "unknown or inapplicable config field",
            ));
        }
    }
    let mut values = crate::plan::production_defaults(&processor);
    for (name, field) in params {
        if !processor.parameter_allowed(&name) {
            return Err(error(
                DiagnosticCode::UnknownField,
                &format!("params.{name}"),
                "unknown or inapplicable parameter",
            ));
        }
        let unit = match name.as_str() {
            "frequency" => Some(Unit::Hz),
            "gain" | "threshold" | "knee" | "makeup" | "ceiling" => Some(Unit::Db),
            "attack" | "release" | "decay" => Some(Unit::S),
            _ => None,
        };
        let value = number(&field.value, unit, &format!("params.{name}"))?;
        crate::plan::validate_parameter(&processor, &name, &value, &object.id, 48000)
            .map_err(|e| e.diagnostic())?;
        values.insert(name, value);
    }
    Ok(crate::plan::Node {
        id: object.id.clone(),
        processor,
        params: values,
    })
}

#[cfg(test)]
mod kit_profile_tests {
    use super::*;
    fn source(extra: &str) -> String {
        format!(
            r#"maac 1;
        project p {{ score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &mix:out; }}
        tempo clock {{ points = [(0q, 120bpm, step)]; }}
        meter metre {{ points = [(0q, 4, 4)]; }}
        asset sample {{ kind = audio; path = "sample.pcm"; hash = "sha256:{}"; format = "pcm_f32le_interleaved/1"; rate = 24kHz; channels = 1; frames = 0; }}
        node kit {{ type = "core.kit/1"; config = {{ channels = 1; samples = [{{ key = ""; asset = &sample; }}]; }}; }}
        node mix {{ type = "core.sum/1"; config = {{ channels = 1; }}; }}
        connect route {{ from = &kit:out; to = &mix:in; }}
        track t {{ target = &kit:events; }}
        pattern pat {{ length = 2q; hit h {{ at = 0q; key = ""; }} }}
        place place {{ pattern = &pat; track = &t; at = 0q; }}
        {extra}"#,
            "0".repeat(64)
        )
    }
    fn validate(input: &str) -> Result<SourceGraph, Diagnostics> {
        validate_source_with_kit_profile(&crate::parse(input).unwrap(), &BTreeMap::new(), true)
    }
    #[test]
    fn mixed_routes_references_and_level_automation() {
        for (clock, anchor, end) in [("score", "0q", "2q"), ("seconds", "0s", "2s")] {
            let input = source(&format!(
                r#"curve c {{ clock = {clock}; points = [(0{}, 0, linear), ({end}, 1, step)]; }} automation a {{ target = &kit.params.level; curve = &c; at = {anchor}; }}"#,
                if clock == "score" { "q" } else { "s" }
            ));
            let graph = validate(&input).unwrap();
            assert!(graph.node("kit").is_none());
            assert!(graph.kit_nodes().contains_key("kit"));
            assert_eq!(graph.audio_sources()["sample"].rate_hz, 24000);
            assert_eq!(graph.audio_sources()["sample"].frames, 0);
            let kit = &graph.kit_nodes()["kit"];
            assert_eq!(kit.params["level"], BigRational::one());
            assert!(
                matches!(&kit.processor, ProcessorV7::Kit { voices: 64, samples, .. } if samples.len() == 1 && samples[0].key.is_empty())
            );
            assert!(matches!(
                graph.resolve_text("&kit:out"),
                Some(ReferenceTarget::Port {
                    kind: PortKind::Audio,
                    channels: 1,
                    ..
                })
            ));
            assert!(matches!(
                graph.resolve_text("&kit.params.level"),
                Some(ReferenceTarget::Parameter {
                    rate: ParameterRate::Sample,
                    ..
                })
            ));
            assert!(validate_source(&crate::parse(&input).unwrap()).is_err());
        }
    }
    #[test]
    fn rejects_invalid_kit_config_assets_and_params_even_unused() {
        let valid = source("");
        assert!(validate(&valid.replace("channels = 1", "channels = 2")).is_ok());
        for (from, to) in [
            (
                "samples = [{ key = \"\"; asset = &sample; }]",
                "samples = []",
            ),
            (
                "samples = [{ key = \"\"; asset = &sample; }]",
                "samples = [{ key = \"\"; asset = &sample; }, { key = \"\"; asset = &sample; }]",
            ),
            ("asset = &sample", "asset = &missing"),
            ("asset = &sample", "asset = &mix"),
            ("asset = &sample", "asset = &sample:out"),
            ("channels = 1; samples", "channels = 2; samples"),
            ("channels = 1; samples", "voices = 0; channels = 1; samples"),
            (
                "channels = 1; samples",
                "voices = 1000001; channels = 1; samples",
            ),
            (
                "channels = 1; samples",
                "channels = 1; choke = true; samples",
            ),
            ("channels = 1; samples", "samples"),
            (
                "type = \"core.kit/1\";",
                "type = \"core.kit/1\"; params = { level = -1; };",
            ),
            (
                "type = \"core.kit/1\";",
                "type = \"core.kit/1\"; params = { attack = 1; };",
            ),
            ("pcm_f32le_interleaved/1", "wav"),
            ("rate = 24kHz", "rate = 4294967296Hz"),
            ("frames = 0", "frames = 18446744073709551616"),
            ("frames = 0", "frames = -1"),
            ("rate = 24kHz", "rate = 0Hz"),
            ("rate = 24kHz", "rate = 1.5Hz"),
            ("kind = audio", "kind = blob"),
        ] {
            assert_ne!(valid.replace(from, to), valid, "missing replacement {from}");
            assert!(validate(&valid.replace(from, to)).is_err(), "accepted {to}");
        }
    }
    #[test]
    fn validates_unused_declarations_and_parameter_references() {
        let huge = "9".repeat(400);
        assert!(validate(&source("").replace(
            "type = \"core.kit/1\";",
            &format!("type = \"core.kit/1\"; params = {{ level = {huge}; }};")
        ))
        .is_err());
        for extra in [
            r#"node unused { type = "core.kit/1"; config = { channels = 1; samples = [{ key = "unused"; asset = &missing; }]; }; }"#,
            r#"asset unused { kind = audio; path = "unused"; hash = "bad"; format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 1; frames = 0; }"#,
            r#"curve c { clock = score; points = [(0q, 1, step)]; } automation a { target = &kit.params.attack; curve = &c; at = 0q; }"#,
        ] {
            assert!(validate(&source(extra)).is_err(), "accepted {extra}");
        }
        // Two automations on one parameter that do not overlap (§12).
        assert!(validate(&source(
            r#"curve c { clock = score; points = [(0q, 1, step)]; } automation a { target = &kit.params.level; curve = &c; at = 0q; } automation b { target = &kit.params.level; curve = &c; at = 1q; }"#
        ))
        .is_ok());
        assert!(validate(&source("").replace("from = &kit:out", "from = &kit:events")).is_err());
        assert!(validate(&source("").replace("output = &mix:out", "output = &kit:out")).is_ok());
        // An override may give a hit another key that the kit has (§11).
        let rekeyed = |key: &str| {
            source("").replace(
                "place place { pattern = &pat; track = &t; at = 0q; }",
                &format!(
                    r#"place place {{ pattern = &pat; track = &t; at = 0q; override o {{ event = "0/h"; set = {{ key = "{key}"; }}; }} }}"#
                ),
            )
        };
        assert!(validate(&rekeyed("")).is_ok());
        assert!(validate(&rekeyed("other")).is_err());
    }
    #[test]
    fn hit_schema_and_unsupported_objects_remain_strict() {
        for extra in [
            "message m { at = 0q; protocol = midi1; bytes = [1]; }",
            "audio clip { asset = &sample; at = 0q; source = [0frame, 1frame]; mode = rate; }",
        ] {
            assert!(validate(&source(extra)).is_err());
        }
        assert!(
            validate(&source("").replace("hit h { at = 0q;", "hit h { dur = 1q; at = 0q;"))
                .is_err()
        );
        assert!(validate(&source("hit bad { at = 0q; key = \"\"; }")).is_err());
        assert!(validate(&source(r#"curve c { clock = score; points = [(0q, -1, linear), (2q, 1, step)]; } automation a { target = &kit.params.level; curve = &c; at = 0q; }"#)).is_err());
    }
}

#[cfg(test)]
mod audio_profile_tests {
    use super::*;
    fn source(extra: &str) -> String {
        format!(
            r#"maac 1;
project p {{ score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &clip:out; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
audio clip {{ asset = &sample; at = bar(1, 1); source = [0frame, 4frame]; mode = rate; track = &group; }}
track group {{}}
asset sample {{ kind = audio; path = "sample.pcm"; hash = "sha256:{}"; format = "pcm_f32le_interleaved/1"; rate = 24kHz; channels = 2; frames = 4; }}
{extra}"#,
            "0".repeat(64)
        )
    }
    fn validate(input: &str) -> Result<SourceGraph, Diagnostics> {
        validate_source_with_audio_profile(&crate::parse(input).unwrap(), &BTreeMap::new(), true)
    }
    #[test]
    fn warp_profile_accepts_score_anchors_and_keeps_rate_gate() {
        for anchor in ["0q", "bar(1, 1)"] {
            let input = source("").replace("bar(1, 1)", anchor).replace(
                "mode = rate;",
                "mode = warp_rate; warp = [(0q, 0frame), (1q, 4frame)];",
            );
            assert!(validate(&input).is_err());
            let graph = validate_source_with_warp_profile(
                &crate::parse(&input).unwrap(),
                &BTreeMap::new(),
                true,
            )
            .unwrap();
            assert_eq!(graph.audio_clips()["clip"].channels, 2);
        }
    }

    #[test]
    fn warp_profile_rejects_invalid_recipes() {
        let input = source("").replace(
            "mode = rate;",
            "mode = warp_rate; warp = [(0q, 0frame), (1q, 4frame)];",
        );
        for (old, new) in [
            ("bar(1, 1)", "0s"),
            ("bar(1, 1)", "0ms"),
            ("bar(1, 1)", "bar(1q, 1)"),
            ("warp_rate", "warp_preserve"),
            ("warp = [(0q, 0frame), (1q, 4frame)];", ""),
            ("[(0q, 0frame), (1q, 4frame)]", "[]"),
            ("[(0q, 0frame), (1q, 4frame)]", "[(0q, 0frame)]"),
            ("(0q, 0frame)", "(1q, 0frame)"),
            ("(0q, 0frame)", "(0q, 1frame)"),
            ("(1q, 4frame)", "(0q, 4frame)"),
            ("(1q, 4frame)", "(-1q, 4frame)"),
            ("(1q, 4frame)", "(1q, 3frame)"),
            ("(1q, 4frame)", "(1s, 4frame)"),
            ("(1q, 4frame)", "(1q, 7/2frame)"),
            ("(1q, 4frame)", "(1/2q, 0frame), (1q, 4frame)"),
            ("source = [0frame, 4frame]", "source = [0frame, 7/2frame]"),
            ("warp_rate;", "warp_rate; speed = 1;"),
            ("warp_rate;", "warp_rate; reverse = false;"),
            ("warp_rate;", "warp_rate; processor = &sample;"),
            ("warp_rate;", "warp_rate; gain = -1;"),
            ("warp_rate;", "warp_rate; fade_in = -1ms;"),
        ] {
            let document = crate::parse(&input.replace(old, new)).unwrap();
            assert!(
                validate_source_with_warp_profile(&document, &BTreeMap::new(), true).is_err(),
                "{old} -> {new}"
            );
        }
        assert!(validate_source_with_warp_profile(
            &crate::parse(&source("")).unwrap(),
            &BTreeMap::new(),
            true
        )
        .is_ok());
    }

    #[test]
    fn warp_profile_anchor_count_boundary() {
        for count in [4096usize, 4097] {
            let anchors = (0..count)
                .map(|n| format!("({n}q, {n}frame)"))
                .collect::<Vec<_>>()
                .join(",");
            let input = source("")
                .replace("frames = 4;", &format!("frames = {};", count - 1))
                .replace("0frame, 4frame", &format!("0frame, {}frame", count - 1))
                .replace(
                    "mode = rate;",
                    &format!("mode = warp_rate; warp = [{anchors}];"),
                );
            let result = validate_source_with_warp_profile(
                &crate::parse(&input).unwrap(),
                &BTreeMap::new(),
                true,
            );
            assert_eq!(result.is_ok(), count == 4096);
            if let Err(errors) = result {
                assert!(errors
                    .iter()
                    .any(|e| e.code == DiagnosticCode::ResourceLimit));
            }
        }
    }

    #[test]
    fn rate_master_group_and_forward_asset_reference() {
        let input = source("");
        let graph = validate(&input).unwrap();
        assert!(matches!(
            graph.resolve_text("&clip:out"),
            Some(ReferenceTarget::Port {
                channels: 2,
                kind: PortKind::Audio,
                ..
            })
        ));
        assert!(graph.resolve_text("&clip:events").is_none());
        assert!(graph.resolve_text("&clip.params.gain").is_none());
        assert!(validate_source(&crate::parse(&input).unwrap()).is_err());
        assert!(validate_source_with_kit_profile(
            &crate::parse(&input).unwrap(),
            &BTreeMap::new(),
            true
        )
        .is_err());
    }
    #[test]
    fn mixed_kit_notes_hits_and_audio_routes() {
        let input = source(r#"
node synth { type = "core.sine/1"; }
node kit { type = "core.kit/1"; config = { channels = 2; samples = [{ key = "hit"; asset = &sample; }]; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect a { from = &clip:out; to = &mix:in; }
connect b { from = &kit:out; to = &mix:in; }
track notes { target = &synth:events; }
track hits { target = &kit:events; }
pattern np { length = 1q; note n { at = 0q; dur = 1q; pitch = key(69); } }
pattern hp { length = 1q; hit h { at = 0q; key = "hit"; } }
place n { pattern = &np; track = &notes; at = 0q; }
place h { pattern = &hp; track = &hits; at = 0q; }
"#).replace("output = &clip:out", "output = &mix:out");
        assert!(validate(&input).is_ok());
        assert!(validate(&input.replace("from = &clip:out", "from = &clip:in")).is_err());
        assert!(validate(&input.replace("to = &mix:in", "to = &clip:out")).is_err());
        assert!(validate(&input.replace(
            "track notes { target = &synth:events; }",
            "track notes { target = &clip:out; }"
        ))
        .is_err());
        assert!(validate(&input.replace(
            "node mix { type = \"core.sum/1\"; config = { channels = 2; }; }",
            "node mix { type = \"core.sum/1\"; config = { channels = 1; }; }"
        ))
        .is_err());
        assert!(validate(&source(r#"curve c { clock = score; points = [(0q, 1, step)]; } automation a { target = &clip.params.gain; curve = &c; at = 0q; }"#)).is_err());
    }

    #[test]
    fn anchors_options_and_resource_limit() {
        for anchor in ["0q", "0s", "0ms", "bar(1, 3/2)"] {
            let input = source("").replace("bar(1, 1)", anchor).replace("mode = rate;", "mode = rate; speed = 3/2; reverse = true; gain = 0; fade_in = 5ms; fade_out = 1s; fade_shape = equal_power;");
            let graph = validate(&input).unwrap();
            assert_eq!(graph.audio_clips()["clip"].channels, 2);
            assert_eq!(graph.audio_clips()["clip"].object.id, "clip");
        }
        let mut extra = String::new();
        for n in 0..MAX_SOURCE_NODES {
            extra.push_str(&format!("audio extra{n} {{ asset = &sample; at = 0q; source = [0frame, 1frame]; mode = rate; }}\n"));
        }
        let errors = validate(&source(&extra)).unwrap_err();
        assert!(errors
            .iter()
            .any(|e| e.code == DiagnosticCode::ResourceLimit));
        assert!(validate(&source("audio unused { asset = &sample; at = 0q; source = [0frame, 18446744073709551616frame]; mode = rate; }")).is_err());
    }

    #[test]
    fn rejects_invalid_rate_clips_even_unused() {
        for (old, new) in [
            ("0frame, 4frame", "0frame, 5frame"),
            ("0frame, 4frame", "1frame, 1frame"),
            ("0frame, 4frame", "-1frame, 4frame"),
            ("0frame, 4frame", "0frame, 1/2frame"),
            ("asset = &sample", "asset = &group"),
            ("asset = &sample", "asset = &missing"),
            ("track = &group", "track = &missing"),
            ("mode = rate;", "mode = warp_rate;"),
            ("mode = rate;", "mode = warp_preserve;"),
            (
                "mode = rate;",
                "mode = rate; warp = [(0q, 0frame), (1q, 4frame)];",
            ),
            ("mode = rate;", "mode = rate; processor = &sample;"),
            ("mode = rate;", "mode = rate; speed = 0;"),
            ("mode = rate;", "mode = rate; gain = -1;"),
            ("mode = rate;", "mode = rate; fade_in = -1ms;"),
            ("mode = rate;", "mode = rate; fade_out = 1q;"),
            ("mode = rate;", "mode = rate; reverse = 1;"),
            ("mode = rate;", "mode = rate; fade_shape = nope;"),
            ("mode = rate;", "mode = rate; unknown = 1;"),
            ("mode = rate;", ""),
            ("asset = &sample;", ""),
            ("at = bar(1, 1);", ""),
            ("source = [0frame, 4frame];", ""),
            ("at = bar(1, 1)", "at = 1Hz"),
            ("output = &clip:out", "output = &clip:events"),
        ] {
            assert!(
                validate(&source("").replace(old, new)).is_err(),
                "{old} -> {new}"
            );
        }
        assert!(validate(&source(
            "audio unused { asset = &sample; at = 0q; source = [4frame, 5frame]; mode = rate; }"
        ))
        .is_err());
    }
}
