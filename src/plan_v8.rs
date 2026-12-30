//! Strict V8 wire decoding. Decoding alone does not establish renderability.
//!
//! Version 8 adds the top-level zero-latency partitioned convolution processor
//! (`fx.convolve/1`), which references 48 kHz mono/stereo `audio_assets` (or a
//! stereo pair for true-stereo 4-path convolution). Plans without
//! `fx.convolve/1` lower cleanly back to version 7 or earlier via
//! [`PlanV8::into_v7`].

use crate::audio_asset::AudioAsset;
use crate::instrument_plan::InstrumentResources;
use crate::plan::{
    rational_map_serde, Connection, OutputSettings, Processor, Rational, Region, SourceMapping,
    TempoMap,
};
use crate::plan_v3::{AutomationV3, ResolvedEventV3};
use crate::plan_v4::KitSampleRef;
use crate::plan_v5::AudioClip;
use crate::plan_v6::{ClipEntry, WarpClip};
use crate::plan_v7::{LfoConfig, ModulationV7, NodeV7, PlanV7, ProcessorV7};
use serde::{de, Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanV8 {
    #[serde(deserialize_with = "version_eight")]
    pub version: u32,
    pub output: OutputSettings,
    pub tempo: TempoMap,
    #[serde(default)]
    pub events: Vec<ResolvedEventV3>,
    #[serde(default)]
    pub nodes: Vec<NodeV8>,
    pub audio_assets: Vec<AudioAsset>,
    #[serde(default)]
    pub connections: Vec<Connection>,
    pub modulations: Vec<ModulationV7>,
    #[serde(default)]
    pub automation: Vec<AutomationV3>,
    #[serde(default)]
    pub regions: Vec<Region>,
    #[serde(default)]
    pub source_mappings: Vec<SourceMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruments: Option<InstrumentResources>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production: Option<crate::production_data::ProductionSettings>,
}

impl PlanV8 {
    #[allow(dead_code)]
    pub(crate) fn validate_with_limits(
        &self,
        limits: &crate::plan::PlanLimits,
    ) -> Result<(), crate::plan::PlanError> {
        if self.version != 8 {
            return Err(crate::plan::err(
                "E_VERSION",
                "version",
                "PlanV8 requires version 8",
            ));
        }
        self.view().validate_with_limits(limits)
    }

    pub(crate) fn view(&self) -> crate::plan::PlanView<'_> {
        crate::plan::PlanView {
            version: self.version,
            output: &self.output,
            tempo: &self.tempo,
            events: crate::plan::EventSlice::V3(&self.events),
            nodes: crate::plan::NodeSlice::V8(&self.nodes),
            audio_assets: Some(&self.audio_assets),
            connections: &self.connections,
            modulations: &self.modulations,
            automation: crate::plan::AutomationSlice::V3(&self.automation),
            regions: &self.regions,
            source_mappings: &self.source_mappings,
            instruments: self.instruments.as_ref(),
            production: self.production.as_ref(),
        }
    }

    /// Decode strict structure only; semantic admission remains independent.
    pub(crate) fn decode_wire(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Lower to version 7. Version 7 cannot represent `fx.convolve/1`, so any
    /// plan containing one is refused with `E_VERSION`.
    pub(crate) fn into_v7(self) -> Result<PlanV7, crate::plan::PlanError> {
        Ok(PlanV7 {
            version: 7,
            output: self.output,
            tempo: self.tempo,
            events: self.events,
            nodes: self
                .nodes
                .into_iter()
                .map(NodeV7::try_from)
                .collect::<Result<_, _>>()?,
            audio_assets: self.audio_assets,
            connections: self.connections,
            modulations: self.modulations,
            automation: self.automation,
            regions: self.regions,
            source_mappings: self.source_mappings,
            instruments: self.instruments,
            production: self.production,
        })
    }
}

fn version_eight<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let version = u32::deserialize(deserializer)?;
    if version != 8 {
        return Err(de::Error::custom("PlanV8 requires version 8"));
    }
    Ok(version)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeV8 {
    pub id: String,
    pub processor: ProcessorV8,
    #[serde(default, with = "rational_map_serde")]
    pub params: BTreeMap<String, Rational>,
}

/// Impulse-response reference carried by a top-level `fx.convolve/1` node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ConvolveIrRef {
    Single {
        asset: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slice: Option<[u64; 2]>,
    },
    TrueStereo {
        left: String,
        right: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slice_left: Option<[u64; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slice_right: Option<[u64; 2]>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ProcessorV8 {
    Lfo {
        config: LfoConfig,
    },
    Constant {},
    Core {
        processor: Processor,
    },
    Kit {
        channels: u8,
        voices: u32,
        samples: Vec<KitSampleRef>,
    },
    Audio {
        clip: Box<AudioClip>,
    },
    WarpRate {
        clip: Box<WarpClip>,
    },
    Clips {
        channels: u8,
        clips: Vec<ClipEntry>,
    },
    Convolve {
        channels: u8,
        ir: ConvolveIrRef,
        #[serde(default)]
        predelay_frames: u32,
    },
}

impl From<PlanV7> for PlanV8 {
    fn from(plan: PlanV7) -> Self {
        Self {
            version: 8,
            output: plan.output,
            tempo: plan.tempo,
            events: plan.events,
            nodes: plan.nodes.into_iter().map(NodeV8::from).collect(),
            audio_assets: plan.audio_assets,
            connections: plan.connections,
            modulations: plan.modulations,
            automation: plan.automation,
            regions: plan.regions,
            source_mappings: plan.source_mappings,
            instruments: plan.instruments,
            production: plan.production,
        }
    }
}

impl From<NodeV7> for NodeV8 {
    fn from(node: NodeV7) -> Self {
        let processor = match node.processor {
            ProcessorV7::Lfo { config } => ProcessorV8::Lfo { config },
            ProcessorV7::Constant {} => ProcessorV8::Constant {},
            ProcessorV7::Core { processor } => ProcessorV8::Core { processor },
            ProcessorV7::Kit {
                channels,
                voices,
                samples,
            } => ProcessorV8::Kit {
                channels,
                voices,
                samples,
            },
            ProcessorV7::Audio { clip } => ProcessorV8::Audio { clip },
            ProcessorV7::WarpRate { clip } => ProcessorV8::WarpRate { clip },
            ProcessorV7::Clips { channels, clips } => ProcessorV8::Clips { channels, clips },
        };
        Self {
            id: node.id,
            processor,
            params: node.params,
        }
    }
}

impl TryFrom<NodeV8> for NodeV7 {
    type Error = crate::plan::PlanError;

    fn try_from(node: NodeV8) -> Result<Self, Self::Error> {
        let processor = match node.processor {
            ProcessorV8::Convolve { .. } => {
                return Err(crate::plan::err(
                    "E_VERSION",
                    format!("nodes.{}.processor", node.id),
                    "fx.convolve/1 requires plan version 8 or later",
                ));
            }
            ProcessorV8::Lfo { config } => ProcessorV7::Lfo { config },
            ProcessorV8::Constant {} => ProcessorV7::Constant {},
            ProcessorV8::Core { processor } => ProcessorV7::Core { processor },
            ProcessorV8::Kit {
                channels,
                voices,
                samples,
            } => ProcessorV7::Kit {
                channels,
                voices,
                samples,
            },
            ProcessorV8::Audio { clip } => ProcessorV7::Audio { clip },
            ProcessorV8::WarpRate { clip } => ProcessorV7::WarpRate { clip },
            ProcessorV8::Clips { channels, clips } => ProcessorV7::Clips { channels, clips },
        };
        Ok(Self {
            id: node.id,
            processor,
            params: node.params,
        })
    }
}
