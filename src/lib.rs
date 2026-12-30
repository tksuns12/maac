pub mod analyze;
#[cfg(feature = "native")]
pub(crate) mod archive;
#[cfg(feature = "native")]
pub(crate) mod archive_edit;
#[cfg(feature = "native")]
pub(crate) mod archive_history;
#[cfg(feature = "native")]
pub(crate) mod archive_processors;
pub mod articulation;
mod audio_asset;
mod audio_buffer;
mod audio_clip;
pub mod bundle;
#[cfg(feature = "native")]
pub mod bundle_fs;
pub mod calibrate;
#[cfg(feature = "native")]
pub mod cli;
pub mod compiler;
pub mod convolve;
pub mod diagnostic;
pub(crate) mod disk_media;
pub mod dsp;
pub mod editing;
pub mod exact;
pub mod export;
mod expression;
pub mod extensions;
pub mod external;
#[cfg(feature = "native")]
pub(crate) mod freeze;
pub mod generic_lock;
pub mod generic_lock_normalization;
pub mod generic_render;
pub mod graph;
pub mod instrument_plan;
pub mod interchange;
#[cfg(feature = "jit")]
pub(crate) mod jit;
mod kit;
pub mod kit_instrument;
pub mod library;
mod located;
#[cfg(feature = "native")]
pub mod media_import;
pub mod midi_export;
pub mod midi_import;
mod module_artifact;
pub mod music;
#[cfg(feature = "native")]
pub(crate) mod node_freeze;
pub mod normalization;
pub mod ogg_vorbis;
pub use module_artifact::{
    ModuleArtifact, ModuleArtifactLimits, ModuleExport, MAX_MODULE_ARTIFACT_JSON_BYTES,
    MODULE_ARTIFACT_FORMAT, MODULE_ARTIFACT_VERSION,
};
pub mod plan;
mod plan_artifact;
mod warp_clip;
pub use plan_artifact::{
    MessageAdapterCapability, PerformanceDispatch, PerformanceDispatchKind, PlanArtifact,
    PlanScoreAutomation, WindowedEvent,
};
pub mod bow;
mod core_control;
mod delay;
mod modal;
pub mod plan_v3;
mod plan_v4;
mod plan_v5;
mod plan_v6;
mod plan_v7;
mod plan_v8;
mod pluck;
mod processor;
pub mod production_analysis;
mod production_compressor;
pub mod production_convert;
pub mod production_data;
#[cfg(feature = "native")]
pub mod production_delivery;
mod production_eq;
pub mod production_identity;
pub mod production_limiter;
mod production_reverb;
pub mod sample_instrument;
pub mod sampler_import;
mod seeded;
pub mod semantic;
pub mod sfx_export;
pub mod stdlib;
#[cfg(feature = "native")]
pub mod stem_cache;
mod succession;
#[cfg(feature = "native")]
pub mod sync_imports;
pub mod syntax;
pub mod synth;
pub mod takes;
pub mod templates;
pub mod tempo;
pub mod voice;
#[cfg(feature = "native")]
pub mod watch;
pub mod wavetable;

pub use bundle::SourceBundle;
pub use compiler::{
    check, check_bundle, check_bundle_artifact, check_bundle_artifact_with_limits,
    check_bundle_versioned, check_bundle_versioned_with_limits, check_bundle_with_limits,
    check_versioned, check_versioned_with_limits, check_with_limits, compile, compile_bundle,
    compile_bundle_artifact, compile_bundle_artifact_with_limits, compile_bundle_versioned,
    compile_bundle_versioned_with_limits, compile_bundle_with_limits, compile_versioned,
    compile_versioned_with_limits, compile_with_limits,
};
pub use diagnostic::{Diagnostic, DiagnosticCode, Diagnostics, Span};
pub use dsp::{
    render, render_artifact, render_artifact_with_limits, render_ports_artifact_with_limits,
    render_versioned, render_versioned_with_limits, render_with_limits,
};
pub use exact::{parse_rational, Rational, RationalError, MAX_RATIONAL_BITS};
pub use plan::Plan;
pub use syntax::{
    parse, parse_file, parse_file_with_options, parse_with_options, Document, Field, Object,
    ParseFileError, ParseOptions, Reference, Unit, Value, ValueKind,
};

/// Load and independently validate a standalone performance-plan artifact.
/// Filesystem ownership stays with the caller; this boundary accepts bytes so
/// hosts can choose their own bounded input source.
pub fn load_plan(bytes: &[u8]) -> Result<Plan, plan::PlanError> {
    load_plan_with_limits(bytes, &plan::PlanLimits::default())
}

/// Load the strict standalone plan schema under an explicit caller allowance.
pub fn load_plan_with_limits(
    bytes: &[u8],
    limits: &plan::PlanLimits,
) -> Result<Plan, plan::PlanError> {
    Plan::from_json_with_limits(bytes, limits)
}

#[cfg(test)]
mod processor_facts;
#[cfg(test)]
mod syntax_tests;

pub use export::{
    render_wav_to_path_artifact, render_wav_to_path_artifact_with_limits,
    render_wav_to_path_versioned, render_wav_to_path_versioned_with_limits, write_wav_artifact,
    write_wav_artifact_with_limits, write_wav_versioned, write_wav_versioned_with_limits,
};
pub use plan_v3::{AutomationAnchor, AutomationV3, PlanV3, ResolvedEventV3, VersionedPlan};
/// Load and independently validate a version 1, 2, or 3 performance plan.
pub fn load_plan_versioned(bytes: &[u8]) -> Result<VersionedPlan, plan::PlanError> {
    VersionedPlan::from_json(bytes)
}
/// Load either timing representation under an explicit caller allowance.
pub fn load_plan_versioned_with_limits(
    bytes: &[u8],
    limits: &plan::PlanLimits,
) -> Result<VersionedPlan, plan::PlanError> {
    VersionedPlan::from_json_with_limits(bytes, limits)
}
