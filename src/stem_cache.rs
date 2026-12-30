//! Content-addressed per-node `f64` stem cache for incremental CLI builds and analysis.
//!
//! Independent instrument nodes (no incoming audio or modulation edges) depend only on
//! their own processor config, embedded instrument resources, resolved events, automations,
//! tempo map, output timing, and engine binary digest. Caching their exact `f64` output as
//! block-sparse `.maac-stem` files preserves 100% bit-identity across edits to other tracks
//! or downstream mixing/FX chains while avoiding redundant synthesis.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::bundle::lower_hex;
use crate::graph::{GraphProcessor, InstrumentProgram};
use crate::plan::{AutomationAnchorView, EventTimingView, PlanView, Processor, ProcessorView};

const STEM_CACHE_FORMAT: &str = "maac.stem-cache/1";
const FILE_MAGIC: &[u8; 8] = b"MAACSTEM";
const FILE_TRAILER_MAGIC: &[u8; 8] = b"MAACEND1";
const FILE_VERSION: u32 = 1;
const BLOCK_FRAMES: usize = 4096;
const HEADER_BYTES: usize = 29;
const TRAILER_BYTES: usize = 40;
const STEM_EXT: &str = "maac-stem";

/// Default global stem cache size ceiling (4 GiB) before LRU eviction.
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_SINGLE_STEM_BYTES: u64 = 1024 * 1024 * 1024;

/// Summary of per-node stem cache activity recorded during one CLI invocation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct StemCacheStats {
    pub hits: usize,
    pub misses: usize,
}

impl StemCacheStats {
    pub fn total(self) -> usize {
        self.hits + self.misses
    }

    pub fn is_empty(self) -> bool {
        self.hits == 0 && self.misses == 0
    }
}

/// Active directory and byte budget for the process-scoped stem cache.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StemCacheConfig {
    pub dir: PathBuf,
    pub max_bytes: u64,
}

impl StemCacheConfig {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_bytes: DEFAULT_MAX_CACHE_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }
}

/// Resolve the OS-appropriate default stem cache directory (`.../maac/stems`),
/// avoiding project working trees and git repositories.
pub fn default_cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Caches")
                .join("maac")
                .join("stems")
        })
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("TEMP"))
            .map(|base| PathBuf::from(base).join("maac").join("cache").join("stems"))
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("maac").join("stems"));
        }
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".cache")
                .join("maac")
                .join("stems")
        })
    }
}

/// Resolve the CLI stem cache configuration from flags and environment variables.
/// Returns `None` when disabled (`--no-cache` or `MAAC_NO_CACHE=1`).
pub fn resolve_cli_cache_config(
    no_cache: bool,
    cache_dir_override: Option<&Path>,
) -> Option<StemCacheConfig> {
    if no_cache || env_flag_enabled("MAAC_NO_CACHE") {
        return None;
    }
    let dir = if let Some(dir) = cache_dir_override {
        dir.to_path_buf()
    } else if let Some(env_dir) = std::env::var_os("MAAC_CACHE_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(env_dir)
    } else {
        default_cache_dir()?
    };
    let max_bytes = std::env::var("MAAC_CACHE_MAX_BYTES")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&bytes| bytes > 0)
        .unwrap_or(DEFAULT_MAX_CACHE_BYTES);
    Some(StemCacheConfig { dir, max_bytes })
}

fn env_flag_enabled(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[derive(Clone, Debug)]
struct ActiveScope {
    config: Option<StemCacheConfig>,
    stats: StemCacheStats,
}

thread_local! {
    static ACTIVE_CACHE: RefCell<Option<ActiveScope>> = const { RefCell::new(None) };
}

struct ScopeGuard {
    previous: Option<ActiveScope>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        ACTIVE_CACHE.with(|cell| {
            *cell.borrow_mut() = self.previous.take();
        });
    }
}

/// Run `f` with an active per-thread stem cache scope, returning `f`'s result
/// together with the aggregated hit/miss counters from every render inside `f`.
pub fn with_active_cache<R>(
    config: Option<StemCacheConfig>,
    f: impl FnOnce() -> R,
) -> (R, StemCacheStats) {
    let previous = ACTIVE_CACHE.with(|cell| {
        cell.borrow_mut().replace(ActiveScope {
            config,
            stats: StemCacheStats::default(),
        })
    });
    let _guard = ScopeGuard { previous };
    let result = f();
    let stats = ACTIVE_CACHE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|scope| scope.stats)
            .unwrap_or_default()
    });
    (result, stats)
}

pub(crate) fn active_config() -> Option<StemCacheConfig> {
    ACTIVE_CACHE.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|scope| scope.config.clone())
    })
}

pub(crate) fn record_stats(hits: usize, misses: usize) {
    ACTIVE_CACHE.with(|cell| {
        if let Some(scope) = cell.borrow_mut().as_mut() {
            scope.stats.hits = scope.stats.hits.saturating_add(hits);
            scope.stats.misses = scope.stats.misses.saturating_add(misses);
        }
    });
}

fn cached_engine_digest() -> Option<&'static str> {
    static DIGEST: OnceLock<Option<String>> = OnceLock::new();
    DIGEST
        .get_or_init(|| crate::freeze::engine_digest().ok())
        .as_deref()
}

fn hash_tagged(hasher: &mut Sha256, tag: &str, bytes: &[u8]) {
    hasher.update((tag.len() as u64).to_le_bytes());
    hasher.update(tag.as_bytes());
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_json<T: Serialize>(hasher: &mut Sha256, tag: &str, value: &T) -> Option<()> {
    let bytes = serde_json::to_vec(value).ok()?;
    hash_tagged(hasher, tag, &bytes);
    Some(())
}

fn hash_instrument_program_and_resources(
    hasher: &mut Sha256,
    plan: PlanView<'_>,
    inst_program: &InstrumentProgram,
) -> Option<()> {
    // Instrument program DSP graph (without source line/col span).
    hash_tagged(hasher, "prog_id", inst_program.id.as_bytes());
    hash_json(hasher, "prog_voice", &inst_program.voice)?;
    hash_json(hasher, "prog_shared", &inst_program.shared)?;
    hash_json(hasher, "prog_controls", &inst_program.controls)?;

    // Referenced wavetables, pitched samples, and impulses (including external audio asset hashes).
    let mut wavetable_ids: BTreeSet<&str> = BTreeSet::new();
    let mut sample_ids: BTreeSet<&str> = BTreeSet::new();
    let mut impulse_ids: BTreeSet<&str> = BTreeSet::new();
    for graph in std::iter::once(&inst_program.voice).chain(inst_program.shared.iter()) {
        for gnode in &graph.nodes {
            match &gnode.processor {
                GraphProcessor::Wavetable { table } => {
                    wavetable_ids.insert(table.as_str());
                }
                GraphProcessor::Sample { zones, .. } => {
                    for zone in zones {
                        sample_ids.insert(zone.sample.as_str());
                    }
                }
                GraphProcessor::Convolve { ir, .. } => {
                    impulse_ids.insert(ir.as_str());
                }
                _ => {}
            }
        }
    }
    if !wavetable_ids.is_empty() {
        let resources = plan.instruments?;
        for tid in wavetable_ids {
            let wt = resources.wavetables.iter().find(|w| w.id == tid)?;
            hash_json(hasher, "wavetable", wt)?;
        }
    }
    if !sample_ids.is_empty() {
        let resources = plan.instruments?;
        for sid in sample_ids {
            let sample = resources.samples.iter().find(|s| s.id == sid)?;
            hash_tagged(hasher, "sample_id", sample.id.as_bytes());
            hash_tagged(hasher, "sample_rate", &sample.rate_hz.to_le_bytes());
            hash_tagged(hasher, "sample_ch", &[sample.channels]);
            hash_tagged(hasher, "sample_root", &sample.root_key.to_le_bytes());
            hash_json(hasher, "sample_loop", &sample.loop_frames)?;
            if sample.loop_crossfade_frames > 0 {
                hash_tagged(
                    hasher,
                    "sample_loop_xfade",
                    &sample.loop_crossfade_frames.to_le_bytes(),
                );
            }
            if !sample.samples.is_empty() {
                let mut raw = Vec::with_capacity(sample.samples.len() * 4);
                for &v in &sample.samples {
                    raw.extend_from_slice(&v.to_bits().to_le_bytes());
                }
                hash_tagged(hasher, "sample_pcm", &raw);
            }
            if let Some(asset_ref) = &sample.asset {
                let assets = plan.audio_assets?;
                let asset = assets.iter().find(|a| a.id == asset_ref.id)?;
                hash_tagged(hasher, "sample_asset_id", asset.id.as_bytes());
                hash_tagged(hasher, "sample_asset_hash", asset.hash.as_bytes());
                if let Some(offset) = asset_ref.offset_frames {
                    hash_tagged(hasher, "sample_asset_offset", &offset.to_le_bytes());
                }
                hash_tagged(
                    hasher,
                    "sample_slice_frames",
                    &asset_ref.frames.to_le_bytes(),
                );
                hash_tagged(hasher, "sample_asset_frames", &asset.frames.to_le_bytes());
                hash_tagged(hasher, "sample_asset_rate", &asset.rate_hz.to_le_bytes());
                hash_tagged(hasher, "sample_asset_ch", &[asset.channels]);
            }
        }
    }
    if !impulse_ids.is_empty() {
        let resources = plan.instruments?;
        for iid in impulse_ids {
            let impulse = resources.impulses.iter().find(|ir| ir.id == iid)?;
            hash_tagged(hasher, "impulse_id", impulse.id.as_bytes());
            hash_tagged(hasher, "impulse_rate", &impulse.rate_hz.to_le_bytes());
            hash_tagged(hasher, "impulse_ch", &[impulse.channels]);
            if !impulse.samples.is_empty() {
                let mut raw = Vec::with_capacity(impulse.samples.len() * 4);
                for &v in &impulse.samples {
                    raw.extend_from_slice(&v.to_bits().to_le_bytes());
                }
                hash_tagged(hasher, "impulse_pcm", &raw);
            }
            if let Some(asset_ref) = &impulse.asset {
                let assets = plan.audio_assets?;
                let asset = assets.iter().find(|a| a.id == asset_ref.id)?;
                hash_tagged(hasher, "impulse_asset_id", asset.id.as_bytes());
                hash_tagged(hasher, "impulse_asset_hash", asset.hash.as_bytes());
                if let Some(offset) = asset_ref.offset_frames {
                    hash_tagged(hasher, "impulse_asset_offset", &offset.to_le_bytes());
                }
                hash_tagged(
                    hasher,
                    "impulse_slice_frames",
                    &asset_ref.frames.to_le_bytes(),
                );
                hash_tagged(hasher, "impulse_asset_frames", &asset.frames.to_le_bytes());
                hash_tagged(hasher, "impulse_asset_rate", &asset.rate_hz.to_le_bytes());
                hash_tagged(hasher, "impulse_asset_ch", &[asset.channels]);
            }
        }
    }
    Some(())
}

/// Compute a deterministic SHA-256 cache key for one independent instrument or
/// kit-instrument node.
///
/// The key intentionally excludes source file paths and line/column spans so edits
/// elsewhere in a `.maac` file (or moving comments/patterns) never invalidate
/// untouched stems, while any DSP-relevant change invalidates immediately.
pub(crate) fn compute_node_stem_key(plan: PlanView<'_>, node_index: usize) -> Option<String> {
    let engine = cached_engine_digest()?;
    let node = plan.nodes.get(node_index)?;

    let mut hasher = Sha256::new();
    hash_tagged(&mut hasher, "format", STEM_CACHE_FORMAT.as_bytes());
    hash_tagged(&mut hasher, "engine", engine.as_bytes());
    hash_tagged(&mut hasher, "plan_version", &plan.version.to_le_bytes());

    // Global timing & output envelope that governs frame positions and tempo-synced DSP.
    hash_tagged(
        &mut hasher,
        "rate",
        &plan.output.sample_rate_hz.to_le_bytes(),
    );
    hash_tagged(
        &mut hasher,
        "total_frames",
        &plan.output.total_frames.to_le_bytes(),
    );
    hash_tagged(
        &mut hasher,
        "score_start_q",
        plan.output.score_start_q.to_string().as_bytes(),
    );
    hash_tagged(
        &mut hasher,
        "score_end_q",
        plan.output.score_end_q.to_string().as_bytes(),
    );
    hash_tagged(
        &mut hasher,
        "tail_seconds",
        plan.output.tail_seconds.to_string().as_bytes(),
    );
    hash_json(&mut hasher, "tempo", plan.tempo)?;

    // Node identity (preserves node-ID seeded randomness, e.g. orchestra bow players),
    // processor geometry, and base parameter values.
    hash_tagged(&mut hasher, "node_id", node.id.as_bytes());
    let params_canonical: BTreeMap<&str, String> = node
        .params
        .iter()
        .map(|(k, v)| (k.as_str(), v.to_string()))
        .collect();
    hash_json(&mut hasher, "params", &params_canonical)?;

    match node.processor {
        ProcessorView::Core(Processor::Instrument {
            program,
            voices,
            channels,
        }) => {
            let inst_program = plan.instrument_program(program)?;
            hash_tagged(&mut hasher, "kind", b"instrument");
            hash_tagged(&mut hasher, "program", program.as_bytes());
            hash_tagged(&mut hasher, "voices", &voices.to_le_bytes());
            hash_tagged(&mut hasher, "channels", &[*channels]);
            hash_instrument_program_and_resources(&mut hasher, plan, inst_program)?;
        }
        ProcessorView::Core(Processor::KitInstrument { kit, channels }) => {
            let kit_program = plan.kit_program(kit)?;
            hash_tagged(&mut hasher, "kind", b"kit_instrument");
            hash_tagged(&mut hasher, "kit", kit.as_bytes());
            hash_tagged(&mut hasher, "channels", &[*channels]);
            hash_tagged(&mut hasher, "kit_id", kit_program.id.as_bytes());
            hash_tagged(&mut hasher, "kit_ch", &[kit_program.channels]);
            hash_json(&mut hasher, "kit_controls", &kit_program.controls)?;
            hash_tagged(
                &mut hasher,
                "kit_piece_count",
                &(kit_program.pieces.len() as u64).to_le_bytes(),
            );
            for piece in &kit_program.pieces {
                hash_tagged(&mut hasher, "piece_id", piece.id.as_bytes());
                hash_tagged(&mut hasher, "piece_key", piece.key.as_bytes());
                hash_tagged(&mut hasher, "piece_program", piece.program.as_bytes());
                hash_tagged(&mut hasher, "piece_voices", &piece.voices.to_le_bytes());
                hash_tagged(
                    &mut hasher,
                    "piece_pitch_hz",
                    &piece.pitch_hz.to_bits().to_le_bytes(),
                );
                hash_tagged(
                    &mut hasher,
                    "piece_gate",
                    piece.gate_seconds.to_string().as_bytes(),
                );
                hash_json(&mut hasher, "piece_choke", &piece.choke)?;
                let piece_params: BTreeMap<&str, String> = piece
                    .params
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.to_string()))
                    .collect();
                hash_json(&mut hasher, "piece_params", &piece_params)?;
                let inst_program = plan.instrument_program(&piece.program)?;
                hash_instrument_program_and_resources(&mut hasher, plan, inst_program)?;
            }
        }
        _ => return None,
    }

    // All resolved events targeting this node, in canonical playback order (no source spans).
    let mut node_events: Vec<_> = plan
        .events()
        .filter(|ev| ev.target.node == *node.id)
        .collect();
    node_events.sort_by(|a, b| {
        (a.on_frame, a.order, a.address.as_bytes()).cmp(&(
            b.on_frame,
            b.order,
            b.address.as_bytes(),
        ))
    });
    hash_tagged(
        &mut hasher,
        "event_count",
        &(node_events.len() as u64).to_le_bytes(),
    );
    for ev in node_events {
        hash_tagged(&mut hasher, "ev_addr", ev.address.as_bytes());
        hash_tagged(&mut hasher, "ev_port", ev.target.port.as_bytes());
        hash_tagged(&mut hasher, "ev_on_frame", &ev.on_frame.to_le_bytes());
        hash_json(&mut hasher, "ev_off_frame", &ev.off_frame)?;
        hash_tagged(&mut hasher, "ev_order", &ev.order.to_le_bytes());
        hash_tagged(
            &mut hasher,
            "ev_rel_vel",
            &ev.release_velocity.to_bits().to_le_bytes(),
        );
        hash_tagged(
            &mut hasher,
            "ev_score_on",
            ev.score_on_q.to_string().as_bytes(),
        );
        let score_off = ev.score_off_q.as_ref().map(ToString::to_string);
        hash_json(&mut hasher, "ev_score_off", &score_off)?;
        hash_tagged(
            &mut hasher,
            "ev_onset_off",
            ev.onset_offset_seconds.to_string().as_bytes(),
        );
        hash_tagged(
            &mut hasher,
            "ev_rel_off",
            ev.release_offset_seconds.to_string().as_bytes(),
        );
        match ev.timing {
            EventTimingView::ExactScore => hash_tagged(&mut hasher, "ev_timing", b"exact"),
            EventTimingView::Legacy {
                on_seconds,
                off_seconds,
            } => {
                hash_tagged(
                    &mut hasher,
                    "ev_timing_on",
                    on_seconds.to_string().as_bytes(),
                );
                let off = off_seconds.as_ref().map(ToString::to_string);
                hash_json(&mut hasher, "ev_timing_off", &off)?;
            }
        }
        hash_json(&mut hasher, "ev_kind", ev.kind)?;
        hash_json(&mut hasher, "ev_join", &ev.join)?;
    }

    // All resolved automations targeting this node, sorted canonically by target port + id.
    let mut node_autos: Vec<_> = plan
        .automations()
        .filter(|lane| lane.target.node == *node.id)
        .collect();
    node_autos.sort_by(|a, b| {
        (a.target.port.as_str(), a.id.as_str()).cmp(&(b.target.port.as_str(), b.id.as_str()))
    });
    hash_tagged(
        &mut hasher,
        "auto_count",
        &(node_autos.len() as u64).to_le_bytes(),
    );
    for lane in node_autos {
        hash_tagged(&mut hasher, "auto_port", lane.target.port.as_bytes());
        hash_json(&mut hasher, "auto_clock", &lane.clock)?;
        match lane.anchor {
            AutomationAnchorView::Score(q) => {
                hash_tagged(&mut hasher, "auto_anchor_q", q.to_string().as_bytes());
            }
            AutomationAnchorView::Seconds(s) => {
                hash_tagged(&mut hasher, "auto_anchor_s", s.to_string().as_bytes());
            }
        }
        hash_json(&mut hasher, "auto_points", &lane.points)?;
    }

    Some(lower_hex(&hasher.finalize()))
}

/// Derive a uniform 64-hex stem key for a kit piece sub-port (`piece_id`) from
/// the kit node's base stem key so each tapped piece caches independently as a
/// compact block-sparse `.maac-stem` file.
pub(crate) fn derive_kit_piece_key(base_key: &str, piece_id: &str) -> String {
    let mut hasher = Sha256::new();
    hash_tagged(&mut hasher, "kit_piece_port", b"maac.kit-piece/1");
    hash_tagged(&mut hasher, "base", base_key.as_bytes());
    hash_tagged(&mut hasher, "piece", piece_id.as_bytes());
    lower_hex(&hasher.finalize())
}

fn stem_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.{STEM_EXT}"))
}

/// Fast 256-bit (4-lane u64) streaming integrity checksum for cached stem files.
/// Much faster than cryptographic SHA-256 on multi-hundred-MiB `f64` stems while
/// catching any bit flip, truncation, or mid-file corruption before frame 0.
#[derive(Clone, Debug)]
struct StemChecksum {
    lanes: [u64; 4],
    total_bytes: u64,
    tail: [u8; 8],
    tail_len: usize,
}

impl StemChecksum {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xBF58_476D_1CE4_E5B9;
    const K2: u64 = 0x94D0_49BB_1331_11EB;
    const K3: u64 = 0xD6E8_FEB8_6659_FD93;

    fn new() -> Self {
        Self {
            lanes: [Self::K0, Self::K1, Self::K2, Self::K3],
            total_bytes: 0,
            tail: [0u8; 8],
            tail_len: 0,
        }
    }

    #[inline]
    fn mix_word(&mut self, word: u64) {
        let a = self.lanes[0]
            .wrapping_add(word.wrapping_mul(Self::K1))
            .rotate_left(27)
            .wrapping_mul(Self::K0);
        let b = self.lanes[1] ^ a;
        let c = self.lanes[2].wrapping_add(b).rotate_left(31);
        let d = self.lanes[3] ^ c.wrapping_mul(Self::K2);
        self.lanes = [b, c, d, a];
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.tail_len > 0 {
            let take = (8 - self.tail_len).min(data.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&data[..take]);
            self.tail_len += take;
            data = &data[take..];
            if self.tail_len == 8 {
                let word = u64::from_le_bytes(self.tail);
                self.mix_word(word);
                self.tail_len = 0;
            }
        }
        let (chunks, rem) = data.as_chunks::<32>();
        for chunk in chunks {
            let w0 = u64::from_le_bytes(chunk[0..8].try_into().expect("8 bytes"));
            let w1 = u64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes"));
            let w2 = u64::from_le_bytes(chunk[16..24].try_into().expect("8 bytes"));
            let w3 = u64::from_le_bytes(chunk[24..32].try_into().expect("8 bytes"));
            self.lanes[0] = self.lanes[0]
                .wrapping_add(w0.wrapping_mul(Self::K1))
                .rotate_left(27)
                .wrapping_mul(Self::K0);
            self.lanes[1] = self.lanes[1]
                .wrapping_add(w1.wrapping_mul(Self::K2))
                .rotate_left(31)
                .wrapping_mul(Self::K1);
            self.lanes[2] = self.lanes[2]
                .wrapping_add(w2.wrapping_mul(Self::K3))
                .rotate_left(29)
                .wrapping_mul(Self::K2);
            self.lanes[3] = self.lanes[3]
                .wrapping_add(w3.wrapping_mul(Self::K0))
                .rotate_left(33)
                .wrapping_mul(Self::K3);
        }
        let (words, rest) = rem.as_chunks::<8>();
        for &w in words {
            self.mix_word(u64::from_le_bytes(w));
        }
        if !rest.is_empty() {
            self.tail[..rest.len()].copy_from_slice(rest);
            self.tail_len = rest.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        if self.tail_len > 0 {
            let mut pad = [0u8; 8];
            pad[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
            self.mix_word(u64::from_le_bytes(pad));
        }
        self.mix_word(self.total_bytes);
        // Cross-mix all 4 lanes so every lane depends on the entire stream.
        for _ in 0..4 {
            let mixed = self.lanes[0]
                ^ self.lanes[1].rotate_left(17)
                ^ self.lanes[2].rotate_left(37)
                ^ self.lanes[3].rotate_left(53);
            self.mix_word(mixed);
        }
        let mut out = [0u8; 32];
        for (i, lane) in self.lanes.iter().enumerate() {
            out[i * 8..(i + 1) * 8].copy_from_slice(&lane.to_le_bytes());
        }
        out
    }
}

/// Streaming block-sparse `f64le` reader for a cached instrument stem.
pub(crate) struct StemReader {
    reader: BufReader<File>,
    channels: usize,
    total_frames: u64,
    block_frames: usize,
    frames_read: u64,
    block_is_zero: bool,
    block_buf: Vec<f64>,
    raw_buf: Vec<u8>,
    block_pos: usize,
    block_len: usize,
}

impl StemReader {
    /// Open and validate a cached stem file. Returns `None` on miss or any
    /// corruption/metadata mismatch (removing corrupt files best-effort) so
    /// callers seamlessly fall back to rendering and overwrite the entry.
    pub(crate) fn open(
        dir: &Path,
        key: &str,
        expected_channels: usize,
        expected_total_frames: u64,
    ) -> Option<Self> {
        let path = stem_path(dir, key);
        let file = File::open(&path).ok()?;
        match Self::validate_and_prepare(file, &path, expected_channels, expected_total_frames) {
            Some(reader) => Some(reader),
            None => {
                let _ = fs::remove_file(&path);
                None
            }
        }
    }

    fn validate_and_prepare(
        mut file: File,
        path: &Path,
        expected_channels: usize,
        expected_total_frames: u64,
    ) -> Option<Self> {
        let file_len = file.metadata().ok()?.len();
        if file_len < (HEADER_BYTES + TRAILER_BYTES) as u64 || file_len > MAX_SINGLE_STEM_BYTES {
            return None;
        }
        let mut header = [0u8; HEADER_BYTES];
        file.read_exact(&mut header).ok()?;
        if &header[0..8] != FILE_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes(header[8..12].try_into().ok()?);
        if version != FILE_VERSION {
            return None;
        }
        let channels = usize::from(header[12]);
        let total_frames = u64::from_le_bytes(header[13..21].try_into().ok()?);
        let block_frames = u32::from_le_bytes(header[21..25].try_into().ok()?) as usize;
        if channels != expected_channels
            || total_frames != expected_total_frames
            || block_frames == 0
            || block_frames > 65_536
        {
            return None;
        }

        // Verify block framing, exact payload length, and 256-bit checksum before
        // returning a reader so corruption is always caught prior to frame 0.
        let mut verify_reader = BufReader::with_capacity(64 * 1024, file);
        let mut checksum = StemChecksum::new();
        checksum.update(&header);
        let mut raw_buf = vec![0u8; block_frames * channels * 8];
        let mut verified_frames = 0u64;
        let mut payload_bytes = 0u64;
        while verified_frames < total_frames {
            let frames = (block_frames as u64).min(total_frames - verified_frames) as usize;
            let mut tag = [0u8; 1];
            verify_reader.read_exact(&mut tag).ok()?;
            checksum.update(&tag);
            payload_bytes += 1;
            match tag[0] {
                0 => {}
                1 => {
                    let byte_len = frames * channels * 8;
                    let slice = &mut raw_buf[..byte_len];
                    verify_reader.read_exact(slice).ok()?;
                    checksum.update(slice);
                    payload_bytes += byte_len as u64;
                }
                _ => return None,
            }
            verified_frames += frames as u64;
        }
        if HEADER_BYTES as u64 + payload_bytes + TRAILER_BYTES as u64 != file_len {
            return None;
        }
        let mut trailer = [0u8; TRAILER_BYTES];
        verify_reader.read_exact(&mut trailer).ok()?;
        if &trailer[0..8] != FILE_TRAILER_MAGIC {
            return None;
        }
        if trailer[8..40] != checksum.finalize() {
            return None;
        }

        let mut file = verify_reader.into_inner();
        file.seek(SeekFrom::Start(HEADER_BYTES as u64)).ok()?;

        // Touch mtime best-effort so active stems stay hot under LRU eviction.
        let _ = touch_mtime(path);

        Some(Self {
            reader: BufReader::with_capacity(64 * 1024, file),
            channels,
            total_frames,
            block_frames,
            frames_read: 0,
            block_is_zero: true,
            block_buf: Vec::with_capacity(block_frames * channels),
            raw_buf,
            block_pos: 0,
            block_len: 0,
        })
    }

    pub(crate) fn next_frame(&mut self, out: &mut [f64]) -> io::Result<()> {
        if self.frames_read >= self.total_frames {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "cached stem reached EOF early",
            ));
        }
        if self.block_pos >= self.block_len {
            self.load_next_block()?;
        }
        if self.block_is_zero {
            out[..self.channels].fill(0.0);
        } else {
            let offset = self.block_pos * self.channels;
            out[..self.channels].copy_from_slice(&self.block_buf[offset..offset + self.channels]);
        }
        self.block_pos += 1;
        self.frames_read += 1;
        Ok(())
    }

    fn load_next_block(&mut self) -> io::Result<()> {
        let remaining = self.total_frames - self.frames_read;
        let frames = (self.block_frames as u64).min(remaining) as usize;
        let mut tag = [0u8; 1];
        self.reader.read_exact(&mut tag)?;
        match tag[0] {
            0 => {
                self.block_is_zero = true;
            }
            1 => {
                self.block_is_zero = false;
                let byte_len = frames * self.channels * 8;
                let raw = &mut self.raw_buf[..byte_len];
                self.reader.read_exact(raw)?;
                self.block_buf.clear();
                for &chunk in raw.as_chunks::<8>().0 {
                    let val = f64::from_le_bytes(chunk);
                    if !val.is_finite() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "nonfinite sample in cached stem",
                        ));
                    }
                    self.block_buf.push(val);
                }
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown stem cache block tag {other}"),
                ));
            }
        }
        self.block_pos = 0;
        self.block_len = frames;
        Ok(())
    }
}

/// Streaming block-sparse `f64le` writer that persists atomically on completion.
pub(crate) struct StemWriter {
    writer: BufWriter<NamedTempFile>,
    final_path: PathBuf,
    channels: usize,
    total_frames: u64,
    frames_written: u64,
    block_buf: Vec<f64>,
    raw_buf: Vec<u8>,
    checksum: StemChecksum,
    failed: bool,
}

impl StemWriter {
    pub(crate) fn create(
        dir: &Path,
        key: &str,
        channels: usize,
        total_frames: u64,
    ) -> Option<Self> {
        fs::create_dir_all(dir).ok()?;
        let temp = NamedTempFile::new_in(dir).ok()?;
        let mut writer = BufWriter::with_capacity(64 * 1024, temp);
        let mut header = [0u8; HEADER_BYTES];
        header[0..8].copy_from_slice(FILE_MAGIC);
        header[8..12].copy_from_slice(&FILE_VERSION.to_le_bytes());
        header[12] = channels as u8;
        header[13..21].copy_from_slice(&total_frames.to_le_bytes());
        header[21..25].copy_from_slice(&(BLOCK_FRAMES as u32).to_le_bytes());
        // Bytes 25..29 reserved (zero).
        writer.write_all(&header).ok()?;
        let mut checksum = StemChecksum::new();
        checksum.update(&header);
        Some(Self {
            writer,
            final_path: stem_path(dir, key),
            channels,
            total_frames,
            frames_written: 0,
            block_buf: Vec::with_capacity(BLOCK_FRAMES * channels),
            raw_buf: Vec::with_capacity(BLOCK_FRAMES * channels * 8),
            checksum,
            failed: false,
        })
    }

    pub(crate) fn push_frame(&mut self, samples: &[f64]) {
        if self.failed {
            return;
        }
        let slice = &samples[..self.channels];
        if slice.iter().any(|s| !s.is_finite()) {
            self.failed = true;
            return;
        }
        self.block_buf.extend_from_slice(slice);
        self.frames_written += 1;
        if self.block_buf.len() >= BLOCK_FRAMES * self.channels {
            self.flush_block();
        }
    }

    fn flush_block(&mut self) {
        if self.failed || self.block_buf.is_empty() {
            return;
        }
        let all_pos_zero = self.block_buf.iter().all(|s| s.to_bits() == 0);
        if all_pos_zero {
            let tag = [0u8; 1];
            if self.writer.write_all(&tag).is_err() {
                self.failed = true;
                return;
            }
            self.checksum.update(&tag);
        } else {
            let tag = [1u8; 1];
            if self.writer.write_all(&tag).is_err() {
                self.failed = true;
                return;
            }
            self.checksum.update(&tag);
            self.raw_buf.clear();
            for &s in &self.block_buf {
                self.raw_buf.extend_from_slice(&s.to_le_bytes());
            }
            if self.writer.write_all(&self.raw_buf).is_err() {
                self.failed = true;
                return;
            }
            self.checksum.update(&self.raw_buf);
        }
        self.block_buf.clear();
    }

    /// Atomically commit the completed stem file. Incomplete or errored renders
    /// simply drop the temporary file without touching the cache directory.
    pub(crate) fn commit(mut self) -> Option<PathBuf> {
        if self.failed || self.frames_written != self.total_frames {
            return None;
        }
        self.flush_block();
        if self.failed {
            return None;
        }
        let digest = self.checksum.finalize();
        let mut trailer = [0u8; TRAILER_BYTES];
        trailer[0..8].copy_from_slice(FILE_TRAILER_MAGIC);
        trailer[8..40].copy_from_slice(&digest);
        self.writer.write_all(&trailer).ok()?;
        self.writer.flush().ok()?;
        let temp = self.writer.into_inner().ok()?;
        let path = self.final_path.clone();
        temp.persist(&path).ok()?;
        Some(path)
    }
}

/// Best-effort LRU eviction: keep total `.maac-stem` bytes under `max_bytes`,
/// preserving any stems freshly written or read during the current render.
pub(crate) fn evict_lru(dir: &Path, max_bytes: u64, protect: &BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(STEM_EXT) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, len, path));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, path) in files {
        if total <= max_bytes {
            break;
        }
        if protect.contains(&path) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn touch_mtime(path: &Path) -> io::Result<()> {
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.set_modified(SystemTime::now())
}
