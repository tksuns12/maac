//! Real-time zero-latency DAW mixing analysis engine (`MaaC Listen`),
//! multi-bus cross-instance IPC hub, reference WAV comparator, and AI mixing
//! diagnostic report generator.
//!
//! Uses ITU-R BS.1770-5 bilinear K-weighting, Annex 2 4x oversampled true-peak
//! interpolation, and 10 constant-peak-gain RBJ octave bands (`31.5 Hz – 16 kHz`)
//! matching `maac analyze` while supporting arbitrary host DAW sample rates.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::{LN_2, PI, SQRT_2};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

pub const LISTEN_SCHEMA: &str = "maac.listen-session/1";
pub const LISTEN_BASELINE_SCHEMA: &str = "maac.listen-baseline/1";
pub const LISTEN_DIFF_SCHEMA: &str = "maac.listen-diff/1";

pub const BAND_CENTERS_HZ: [f64; 10] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

pub const BAND_LABELS: [&str; 10] = [
    "31.5", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];

const FLOOR_DB: f64 = -120.0;
const GATE_LUFS: f64 = -70.0;
const AUDIBLE_LUFS: f64 = -50.0;
const TRUE_PEAK_WARN_DBTP: f64 = -1.0;
const TRUE_PEAK_CRIT_DBTP: f64 = -0.1;
const MONO_LOSS_LIMIT_DB: f64 = -6.0;
const CORRELATION_WARN_MIN: f64 = 0.15;
const BALANCE_LIMIT_DB: f64 = 3.0;
const LOUDNESS_JUMP_LU: f64 = 6.0;
const TONE_DELTA_WARN_DB: f64 = 4.0;
const CREST_MIN_DB: f64 = 5.0;
/// Active bus heartbeat expiry when reading `~/.maac/listen/buses/*.json`.
const BUS_STALE_MS: u64 = 20_000;

// Exact ITU-R BS.1770-5 48 kHz K-weighting coefficients.
const SHELF_B_48K: [f64; 3] = [1.53512485958697, -2.69169618940638, 1.19839281085285];
const SHELF_A_48K: [f64; 3] = [1.0, -1.69065929318241, 0.73248077421585];
const PASS_B_48K: [f64; 3] = [1.0, -2.0, 1.0];
const PASS_A_48K: [f64; 3] = [1.0, -1.99004745483398, 0.99007225036621];

// Exact ITU-R BS.1770-5 Annex 2 4x true-peak polyphase FIR filter taps.
const TRUE_PEAK_TAPS: [[f64; 4]; 12] = [
    [
        0.001708984375,
        -0.0291748046875,
        -0.0189208984375,
        -0.00830078125,
    ],
    [0.010986328125, 0.029296875, 0.0330810546875, 0.014892578125],
    [
        -0.0196533203125,
        -0.0517578125,
        -0.0582275390625,
        -0.026611328125,
    ],
    [0.033203125, 0.089111328125, 0.1015625, 0.047607421875],
    [
        -0.0594482421875,
        -0.16650390625,
        -0.2003173828125,
        -0.102294921875,
    ],
    [
        0.1373291015625,
        0.465087890625,
        0.77978515625,
        0.97216796875,
    ],
    [
        0.97216796875,
        0.77978515625,
        0.465087890625,
        0.1373291015625,
    ],
    [
        -0.102294921875,
        -0.2003173828125,
        -0.16650390625,
        -0.0594482421875,
    ],
    [0.047607421875, 0.1015625, 0.089111328125, 0.033203125],
    [
        -0.026611328125,
        -0.0582275390625,
        -0.0517578125,
        -0.0196533203125,
    ],
    [0.014892578125, 0.0330810546875, 0.029296875, 0.010986328125],
    [
        -0.00830078125,
        -0.0189208984375,
        -0.0291748046875,
        0.001708984375,
    ],
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusRole {
    #[default]
    Master,
    Bus,
}

impl BusRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Master => "MASTER",
            Self::Bus => "BUS",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferencePreset {
    #[default]
    None,
    PopRock,
    EdmClub,
    AcousticBallad,
    HipHopTrap,
    CustomWav,
}

impl ReferencePreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No Target",
            Self::PopRock => "Pop / Rock (-14 LUFS)",
            Self::EdmClub => "EDM / Club (-9 LUFS)",
            Self::AcousticBallad => "Acoustic (-16 LUFS)",
            Self::HipHopTrap => "Hip-Hop (-10 LUFS)",
            Self::CustomWav => "Custom .wav",
        }
    }

    pub fn profile(self) -> Option<ReferenceProfile> {
        match self {
            Self::None | Self::CustomWav => None,
            // Relative 10-octave spectral slopes (mean-centered dB across 31.5 Hz..16 kHz)
            // derived from balanced modern commercial reference targets.
            Self::PopRock => Some(ReferenceProfile::from_preset(
                "Pop / Rock (-14 LUFS)",
                -14.0,
                -1.0,
                8.5,
                0.78,
                [-12.0, -3.5, 1.5, 2.5, 2.5, 2.0, 2.5, 2.0, 1.5, 1.0],
            )),
            Self::EdmClub => Some(ReferenceProfile::from_preset(
                "EDM / Club (-9 LUFS)",
                -9.0,
                -0.8,
                6.5,
                0.72,
                [-4.5, 3.0, 2.0, 0.0, -1.0, -0.5, 0.5, 1.5, 1.0, -2.0],
            )),
            Self::AcousticBallad => Some(ReferenceProfile::from_preset(
                "Acoustic (-16 LUFS)",
                -16.0,
                -1.0,
                11.5,
                0.82,
                [-18.0, -6.0, 1.5, 4.0, 4.5, 4.0, 3.5, 3.0, 2.5, 1.0],
            )),
            Self::HipHopTrap => Some(ReferenceProfile::from_preset(
                "Hip-Hop (-10 LUFS)",
                -10.0,
                -0.8,
                7.5,
                0.76,
                [-1.5, 4.5, 1.5, -1.0, -1.5, -0.5, 0.5, 1.0, 0.0, -3.0],
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReferenceProfile {
    pub name: String,
    #[serde(default)]
    pub source_path: Option<PathBuf>,
    pub target_lufs: f64,
    pub target_true_peak_dbtp: f64,
    pub target_crest_db: f64,
    pub target_correlation: f64,
    /// Raw measured band levels (dBFS) when analyzed from a WAV file, or target-shifted
    /// levels for built-in presets.
    pub bands_db: [f64; 10],
    /// Mean-centered spectral shape (dB relative to the mean of audible octave bands)
    /// used for loudness-matched tonal comparisons.
    pub relative_bands_db: [f64; 10],
}

impl ReferenceProfile {
    fn from_preset(
        name: &str,
        target_lufs: f64,
        target_true_peak_dbtp: f64,
        target_crest_db: f64,
        target_correlation: f64,
        rel: [f64; 10],
    ) -> Self {
        let relative_bands_db = mean_center_bands(rel);
        let bands_db = relative_bands_db.map(|r| round2(target_lufs - 6.0 + r));
        Self {
            name: name.to_owned(),
            source_path: None,
            target_lufs,
            target_true_peak_dbtp,
            target_crest_db,
            target_correlation,
            bands_db,
            relative_bands_db,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BarTelemetry {
    pub bar: u32,
    pub frames: u64,
    pub lufs: f64,
    pub rms_db: f64,
    pub true_peak_db: f64,
    pub clipped_samples: u64,
    pub correlation: f64,
    pub lr_balance_db: f64,
    pub mono_loss_db: f64,
    pub bands_db: [f64; 10],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BusTelemetrySnapshot {
    pub bus_id: String,
    pub bus_name: String,
    pub role: BusRole,
    pub pid: u32,
    pub updated_epoch_ms: u64,
    pub sample_rate: u32,
    pub host_playing: bool,
    pub host_bpm: f64,
    pub host_beat_q: f64,
    pub host_bar: u32,
    pub meter_num: u32,
    pub meter_den: u32,
    pub frozen: bool,
    pub frames_measured: u64,
    pub seconds_measured: f64,
    pub momentary_lufs: f64,
    pub short_term_lufs: f64,
    pub integrated_lufs: f64,
    pub loudness_range_lu: f64,
    pub sample_peak_db: f64,
    pub true_peak_db: f64,
    pub clipped_samples: u64,
    pub crest_db: f64,
    pub lr_balance_db: f64,
    pub correlation: f64,
    pub mono_loss_db: f64,
    pub realtime_bands_db: [f64; 10],
    pub peak_hold_bands_db: [f64; 10],
    pub avg_bands_db: [f64; 10],
    pub available_bands: [bool; 10],
    #[serde(default)]
    pub reference: Option<ReferenceProfile>,
    #[serde(default)]
    pub bars: Vec<BarTelemetry>,
}

impl Default for BusTelemetrySnapshot {
    fn default() -> Self {
        Self {
            bus_id: "master".into(),
            bus_name: "Master".into(),
            role: BusRole::Master,
            pid: std::process::id(),
            updated_epoch_ms: now_epoch_ms(),
            sample_rate: 48_000,
            host_playing: false,
            host_bpm: 120.0,
            host_beat_q: 0.0,
            host_bar: 1,
            meter_num: 4,
            meter_den: 4,
            frozen: false,
            frames_measured: 0,
            seconds_measured: 0.0,
            momentary_lufs: FLOOR_DB,
            short_term_lufs: FLOOR_DB,
            integrated_lufs: FLOOR_DB,
            loudness_range_lu: 0.0,
            sample_peak_db: FLOOR_DB,
            true_peak_db: FLOOR_DB,
            clipped_samples: 0,
            crest_db: 0.0,
            lr_balance_db: 0.0,
            correlation: 1.0,
            mono_loss_db: 0.0,
            realtime_bands_db: [FLOOR_DB; 10],
            peak_hold_bands_db: [FLOOR_DB; 10],
            avg_bands_db: [FLOOR_DB; 10],
            available_bands: [true; 10],
            reference: None,
            bars: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Critical,
    Warning,
    Info,
}

impl FindingSeverity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Critical => "CRIT",
            Self::Warning => "WARN",
            Self::Info => "INFO",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCategory {
    Peak,
    Masking,
    Mono,
    Balance,
    Loudness,
    Tone,
    Dynamics,
}

impl FindingCategory {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Peak => "PEAK",
            Self::Masking => "MASK",
            Self::Mono => "MONO",
            Self::Balance => "BAL",
            Self::Loudness => "JUMP",
            Self::Tone => "TONE",
            Self::Dynamics => "DYN",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixFinding {
    pub severity: FindingSeverity,
    pub category: FindingCategory,
    pub bus_names: Vec<String>,
    #[serde(default)]
    pub bar_start: Option<u32>,
    #[serde(default)]
    pub bar_end: Option<u32>,
    #[serde(default)]
    pub band_index: Option<usize>,
    pub summary: String,
    pub suggestion: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReferenceDelta {
    pub reference_name: String,
    pub lufs_delta: f64,
    pub crest_delta_db: f64,
    pub correlation_delta: f64,
    /// Per-band loudness-matched difference (`mix_relative - ref_relative`, dB).
    /// Positive means the mix has MORE energy in that band than the reference.
    pub band_deltas_db: [f64; 10],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixSessionReport {
    pub schema: String,
    pub updated_epoch_ms: u64,
    pub buses: Vec<BusTelemetrySnapshot>,
    #[serde(default)]
    pub reference_delta: Option<ReferenceDelta>,
    #[serde(default)]
    pub findings: Vec<MixFinding>,
}

impl Default for MixSessionReport {
    fn default() -> Self {
        Self {
            schema: LISTEN_SCHEMA.into(),
            updated_epoch_ms: now_epoch_ms(),
            buses: Vec::new(),
            reference_delta: None,
            findings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixBaselineSnapshot {
    pub schema: String,
    pub label: String,
    pub saved_epoch_ms: u64,
    pub session: MixSessionReport,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarMixDiff {
    pub bar: u32,
    pub before_lufs: f64,
    pub after_lufs: f64,
    pub delta_lufs: f64,
    pub before_true_peak_db: f64,
    pub after_true_peak_db: f64,
    pub delta_true_peak_db: f64,
    pub before_correlation: f64,
    pub after_correlation: f64,
    pub delta_correlation: f64,
    pub before_mono_loss_db: f64,
    pub after_mono_loss_db: f64,
    pub delta_mono_loss_db: f64,
    pub delta_bands_db: [f64; 10],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BusMixDiff {
    pub bus_id: String,
    pub bus_name: String,
    pub role: BusRole,
    pub before_lufs: f64,
    pub after_lufs: f64,
    pub delta_lufs: f64,
    pub before_true_peak_db: f64,
    pub after_true_peak_db: f64,
    pub delta_true_peak_db: f64,
    pub before_crest_db: f64,
    pub after_crest_db: f64,
    pub delta_crest_db: f64,
    pub before_correlation: f64,
    pub after_correlation: f64,
    pub delta_correlation: f64,
    pub before_mono_loss_db: f64,
    pub after_mono_loss_db: f64,
    pub delta_mono_loss_db: f64,
    pub before_bands_db: [f64; 10],
    pub after_bands_db: [f64; 10],
    pub delta_bands_db: [f64; 10],
    pub available_bands: [bool; 10],
    #[serde(default)]
    pub bars: Vec<BarMixDiff>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixDiffReport {
    pub schema: String,
    pub baseline_label: String,
    pub baseline_epoch_ms: u64,
    pub current_epoch_ms: u64,
    pub buses: Vec<BusMixDiff>,
    #[serde(default)]
    pub added_buses: Vec<String>,
    #[serde(default)]
    pub removed_buses: Vec<String>,
    #[serde(default)]
    pub resolved_findings: Vec<MixFinding>,
    #[serde(default)]
    pub persistent_findings: Vec<MixFinding>,
    #[serde(default)]
    pub new_findings: Vec<MixFinding>,
}

// ---------------------------------------------------------------------------
// DSP Filters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 3],
    z: [f64; 4],
}

impl Biquad {
    fn from_48k_bilinear(b48: [f64; 3], a48: [f64; 3], rate: u32) -> Self {
        let rate = rate.max(8_000);
        if rate == 48_000 {
            return Self {
                b: b48,
                a: a48,
                z: [0.0; 4],
            };
        }
        let transform = |c: [f64; 3]| -> [f64; 3] {
            let fs0 = 48_000.0_f64;
            let a0 = c[0] + c[1] + c[2];
            let a1 = (c[0] - c[2]) / fs0;
            let a2 = (c[0] - c[1] + c[2]) / (4.0 * fs0 * fs0);
            let f = f64::from(rate);
            [
                a0 + 2.0 * f * a1 + 4.0 * f * f * a2,
                2.0 * a0 - 8.0 * f * f * a2,
                a0 - 2.0 * f * a1 + 4.0 * f * f * a2,
            ]
        };
        let bt = transform(b48);
        let at = transform(a48);
        let norm = at[0];
        Self {
            b: [bt[0] / norm, bt[1] / norm, bt[2] / norm],
            a: [1.0, at[1] / norm, at[2] / norm],
            z: [0.0; 4],
        }
    }

    fn octave_bandpass(center_hz: f64, rate: u32) -> Option<Self> {
        let nyquist = f64::from(rate) * 0.5;
        if center_hz * SQRT_2 >= nyquist {
            return None;
        }
        let w0 = 2.0 * PI * center_hz / f64::from(rate);
        let sin_w0 = w0.sin();
        if sin_w0.abs() < 1e-12 {
            return None;
        }
        let alpha = sin_w0 * (LN_2 * 0.5 * w0 / sin_w0).sinh();
        let a0 = 1.0 + alpha;
        Some(Self {
            b: [alpha / a0, 0.0, -alpha / a0],
            a: [1.0, -2.0 * w0.cos() / a0, (1.0 - alpha) / a0],
            z: [0.0; 4],
        })
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let [x1, x2, y1, y2] = self.z;
        let y = self.b[0] * x + self.b[1] * x1 + self.b[2] * x2 - self.a[1] * y1 - self.a[2] * y2;
        let y = if y.is_finite() { y } else { 0.0 };
        self.z = [x, x1, y, y1];
        y
    }

    fn reset(&mut self) {
        self.z = [0.0; 4];
    }
}

#[derive(Clone, Debug)]
struct TruePeakInterpolator {
    /// Doubled 12-sample history ring (`history[pos] == history[pos + 12]`)
    /// so all 12 FIR tap lookups index `[pos + 12 - k]` with zero `% 12` modulos.
    history: [[f64; 2]; 24],
    pos: usize,
}

impl Default for TruePeakInterpolator {
    fn default() -> Self {
        Self {
            history: [[0.0; 2]; 24],
            pos: 0,
        }
    }
}

impl TruePeakInterpolator {
    #[inline]
    fn push(&mut self, frame: [f64; 2]) -> f64 {
        let base = self.pos + 12;
        self.history[self.pos] = frame;
        self.history[base] = frame;
        let mut sum_l = [0.0_f64; 4];
        let mut sum_r = [0.0_f64; 4];
        for (k, taps) in TRUE_PEAK_TAPS.iter().enumerate() {
            let h = self.history[base - k];
            sum_l[0] += taps[0] * h[0];
            sum_r[0] += taps[0] * h[1];
            sum_l[1] += taps[1] * h[0];
            sum_r[1] += taps[1] * h[1];
            sum_l[2] += taps[2] * h[0];
            sum_r[2] += taps[2] * h[1];
            sum_l[3] += taps[3] * h[0];
            sum_r[3] += taps[3] * h[1];
        }
        self.pos += 1;
        if self.pos == 12 {
            self.pos = 0;
        }
        sum_l[0]
            .abs()
            .max(sum_r[0].abs())
            .max(sum_l[1].abs())
            .max(sum_r[1].abs())
            .max(sum_l[2].abs())
            .max(sum_r[2].abs())
            .max(sum_l[3].abs())
            .max(sum_r[3].abs())
    }

    fn reset(&mut self) {
        self.history = [[0.0; 2]; 24];
        self.pos = 0;
    }
}

#[derive(Clone, Copy, Debug)]
struct BandPair {
    idx: usize,
    left: Biquad,
    right: Biquad,
}

const LRA_MIN_LUFS: f64 = -70.0;
const LRA_BINS_PER_LU: f64 = 10.0;
const LRA_BIN_COUNT: usize = 800; // [-70.0, +10.0) LUFS at 0.1 LU resolution

/// Fixed-memory 0.1 LU histogram for O(1)-update EBU Tech 3342 LRA calculation.
#[derive(Clone, Debug)]
struct LraHistogram {
    bins: [u32; LRA_BIN_COUNT],
    total_count: u64,
    energy_sum: f64,
}

impl Default for LraHistogram {
    fn default() -> Self {
        Self {
            bins: [0; LRA_BIN_COUNT],
            total_count: 0,
            energy_sum: 0.0,
        }
    }
}

impl LraHistogram {
    #[inline]
    fn push(&mut self, k_energy: f64, lufs: f64) {
        if !lufs.is_finite() || lufs <= GATE_LUFS || !k_energy.is_finite() || k_energy <= 0.0 {
            return;
        }
        let bin = ((lufs - LRA_MIN_LUFS) * LRA_BINS_PER_LU)
            .round()
            .clamp(0.0, (LRA_BIN_COUNT - 1) as f64) as usize;
        self.bins[bin] = self.bins[bin].saturating_add(1);
        self.total_count = self.total_count.saturating_add(1);
        self.energy_sum += k_energy;
    }

    fn reset(&mut self) {
        self.bins.fill(0);
        self.total_count = 0;
        self.energy_sum = 0.0;
    }

    /// Compute EBU Tech 3342 Loudness Range (10th to 95th percentile above the
    /// -20 LU relative gate) in O(LRA_BIN_COUNT) with <= 0.1 LU quantization error.
    fn compute_lra_lu(&self) -> f64 {
        if self.total_count < 4 {
            return 0.0;
        }
        let abs_mean = self.energy_sum / self.total_count as f64;
        let rel_gate_lufs = loudness_db(abs_mean) - 20.0;
        let start_bin = if rel_gate_lufs <= LRA_MIN_LUFS {
            0
        } else {
            (((rel_gate_lufs - LRA_MIN_LUFS) * LRA_BINS_PER_LU).ceil() as usize).min(LRA_BIN_COUNT)
        };
        let gated_count: u64 = self.bins[start_bin..].iter().map(|&c| u64::from(c)).sum();
        if gated_count < 4 {
            return 0.0;
        }
        let lo_rank = (gated_count as f64 * 0.10) as u64;
        let hi_rank = ((gated_count - 1) as f64 * 0.95) as u64;
        let mut cum = 0u64;
        let mut lo_bin = start_bin;
        let mut hi_bin = start_bin;
        let mut found_lo = false;
        for (offset, &count) in self.bins[start_bin..].iter().enumerate() {
            if count == 0 {
                continue;
            }
            cum += u64::from(count);
            let bin = start_bin + offset;
            if !found_lo && cum > lo_rank {
                lo_bin = bin;
                found_lo = true;
            }
            if cum > hi_rank {
                hi_bin = bin;
                break;
            }
        }
        ((hi_bin.saturating_sub(lo_bin)) as f64 / LRA_BINS_PER_LU).max(0.0)
    }
}

#[derive(Clone, Debug, Default)]
struct BarEntry {
    accum: EnergyAccum,
    telemetry: BarTelemetry,
    dirty: bool,
}

#[derive(Clone, Debug, Default)]
struct EnergyAccum {
    frames: u64,
    k_sum: f64,
    sq: [f64; 2],
    lr: f64,
    peak: f64,
    true_peak: f64,
    clipped: u64,
    bands: [f64; 10],
}

impl EnergyAccum {
    fn add_accum(&mut self, other: &Self) {
        self.frames += other.frames;
        self.k_sum += other.k_sum;
        self.sq[0] += other.sq[0];
        self.sq[1] += other.sq[1];
        self.lr += other.lr;
        self.peak = self.peak.max(other.peak);
        self.true_peak = self.true_peak.max(other.true_peak);
        self.clipped += other.clipped;
        for (dst, src) in self.bands.iter_mut().zip(other.bands) {
            *dst += src;
        }
    }

    fn k_energy(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.k_sum / self.frames as f64
        }
    }

    fn lufs(&self) -> f64 {
        loudness_db(self.k_energy())
    }

    fn rms_db(&self) -> f64 {
        if self.frames == 0 {
            return FLOOR_DB;
        }
        let mean_sq = (self.sq[0] + self.sq[1]) / (2.0 * self.frames as f64);
        db_power(mean_sq)
    }

    fn bands_db(&self, available: &[bool; 10]) -> [f64; 10] {
        let mut out = [FLOOR_DB; 10];
        if self.frames == 0 {
            return out;
        }
        let denom = 2.0 * self.frames as f64;
        for i in 0..10 {
            if available[i] {
                out[i] = round2(db_power(self.bands[i] / denom));
            }
        }
        out
    }

    fn stereo_metrics(&self) -> (f64, f64, f64) {
        if self.frames == 0 {
            return (0.0, 1.0, 0.0);
        }
        let l = self.sq[0];
        let r = self.sq[1];
        let balance_db = if l <= 1e-18 && r <= 1e-18 {
            0.0
        } else {
            (db_power(r / self.frames as f64) - db_power(l / self.frames as f64)).clamp(-40.0, 40.0)
        };
        let denom = (l * r).sqrt();
        let corr = if denom > 1e-18 {
            (self.lr / denom).clamp(-1.0, 1.0)
        } else {
            1.0
        };
        // Mono sum energy = ((L + R)/2)^2 = (L^2 + R^2 + 2*L*R)/4; average stereo channel = (L^2 + R^2)/2.
        // Ratio = (L^2 + R^2 + 2*LR) / (2*(L^2 + R^2)) -> 0 dB for mono, -3 dB for uncorrelated, -inf for out-of-phase.
        let stereo_sum = l + r;
        let mono_loss_db = if stereo_sum > 1e-18 {
            let ratio = ((stereo_sum + 2.0 * self.lr) / (2.0 * stereo_sum)).max(0.0);
            db_power(ratio).clamp(-40.0, 0.0)
        } else {
            0.0
        };
        (round2(balance_db), round3(corr), round2(mono_loss_db))
    }

    fn to_bar_telemetry(&self, bar: u32, available: &[bool; 10]) -> BarTelemetry {
        let (lr_balance_db, correlation, mono_loss_db) = self.stereo_metrics();
        BarTelemetry {
            bar,
            frames: self.frames,
            lufs: round2(self.lufs()),
            rms_db: round2(self.rms_db()),
            true_peak_db: round2(db_amp(self.true_peak)),
            clipped_samples: self.clipped,
            correlation,
            lr_balance_db,
            mono_loss_db,
            bands_db: self.bands_db(available),
        }
    }
}

/// Real-time streaming stereo audio telemetry meter supporting arbitrary host
/// sample rates, bar-indexed accumulation, and BS.1770-5 gated loudness.
pub struct StreamingMixMeter {
    sample_rate: u32,
    hop_frames: u64,
    track_bars: bool,
    defer_summary_cache: bool,
    k_filters: [[Biquad; 2]; 2],
    band_filters: Vec<BandPair>,
    available_bands: [bool; 10],
    true_peak_interp: TruePeakInterpolator,

    current_hop: EnergyAccum,
    recent_hops: VecDeque<EnergyAccum>, // ring of up to 30 hops (3.0 s)
    gated_400ms_energies: Vec<f64>,
    gated_400ms_sum: f64,
    lra_hist: LraHistogram,
    total: EnergyAccum,
    bars: BTreeMap<u32, BarEntry>,
    dirty_bars: Vec<u32>,
    last_bar: Option<u32>,
    last_beat_q: f64,
    transport_reset_pending: bool,

    // Cached values updated in `finish_hop()` / `flush_tail()` so `snapshot()` is O(1) for LUFS/LRA.
    cached_momentary_lufs: f64,
    cached_short_term_lufs: f64,
    cached_integrated_lufs: f64,
    cached_lra_lu: f64,
    cached_realtime_bands_db: [f64; 10],
    cached_momentary_stereo: (f64, f64, f64),

    peak_hold_bands_db: [f64; 10],
    host_playing: bool,
    host_bpm: f64,
    host_beat_q: f64,
    host_bar: u32,
    meter_num: u32,
    meter_den: u32,
}

impl StreamingMixMeter {
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8_000);
        let hop_frames = ((f64::from(rate) * 0.1).round() as u64).max(128);
        let make_k = || {
            [
                Biquad::from_48k_bilinear(SHELF_B_48K, SHELF_A_48K, rate),
                Biquad::from_48k_bilinear(PASS_B_48K, PASS_A_48K, rate),
            ]
        };
        let mut band_filters = Vec::with_capacity(10);
        let mut available_bands = [false; 10];
        for (idx, &hz) in BAND_CENTERS_HZ.iter().enumerate() {
            if let Some(left) = Biquad::octave_bandpass(hz, rate) {
                available_bands[idx] = true;
                band_filters.push(BandPair {
                    idx,
                    left,
                    right: left,
                });
            }
        }
        Self {
            sample_rate: rate,
            hop_frames,
            track_bars: true,
            defer_summary_cache: false,
            k_filters: [make_k(), make_k()],
            band_filters,
            available_bands,
            true_peak_interp: TruePeakInterpolator::default(),
            current_hop: EnergyAccum::default(),
            recent_hops: VecDeque::with_capacity(32),
            gated_400ms_energies: Vec::new(),
            gated_400ms_sum: 0.0,
            lra_hist: LraHistogram::default(),
            total: EnergyAccum::default(),
            bars: BTreeMap::new(),
            dirty_bars: Vec::new(),
            last_bar: None,
            last_beat_q: -1.0,
            transport_reset_pending: false,
            cached_momentary_lufs: FLOOR_DB,
            cached_short_term_lufs: FLOOR_DB,
            cached_integrated_lufs: FLOOR_DB,
            cached_lra_lu: 0.0,
            cached_realtime_bands_db: [FLOOR_DB; 10],
            cached_momentary_stereo: (0.0, 1.0, 0.0),
            peak_hold_bands_db: [FLOOR_DB; 10],
            host_playing: false,
            host_bpm: 120.0,
            host_beat_q: 0.0,
            host_bar: 1,
            meter_num: 4,
            meter_den: 4,
        }
    }

    /// Enable or disable per-bar `BTreeMap` accumulation (disabled for offline
    /// reference WAV analysis where bar summaries are unused).
    pub fn with_bar_tracking(mut self, track_bars: bool) -> Self {
        self.track_bars = track_bars;
        self
    }

    fn new_for_offline_analysis(sample_rate: u32) -> Self {
        let mut meter = Self::new(sample_rate).with_bar_tracking(false);
        meter.defer_summary_cache = true;
        meter
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(8_000);
        if rate != self.sample_rate {
            let track_bars = self.track_bars;
            let defer = self.defer_summary_cache;
            *self = Self::new(rate);
            self.track_bars = track_bars;
            self.defer_summary_cache = defer;
        }
    }

    pub fn reset(&mut self) {
        for ch in &mut self.k_filters {
            ch[0].reset();
            ch[1].reset();
        }
        for pair in &mut self.band_filters {
            pair.left.reset();
            pair.right.reset();
        }
        self.true_peak_interp.reset();
        self.current_hop = EnergyAccum::default();
        self.recent_hops.clear();
        self.gated_400ms_energies.clear();
        self.gated_400ms_sum = 0.0;
        self.lra_hist.reset();
        self.total = EnergyAccum::default();
        self.bars.clear();
        self.dirty_bars.clear();
        self.last_bar = None;
        self.last_beat_q = -1.0;
        self.transport_reset_pending = false;
        self.cached_momentary_lufs = FLOOR_DB;
        self.cached_short_term_lufs = FLOOR_DB;
        self.cached_integrated_lufs = FLOOR_DB;
        self.cached_lra_lu = 0.0;
        self.cached_realtime_bands_db = [FLOOR_DB; 10];
        self.cached_momentary_stereo = (0.0, 1.0, 0.0);
        self.peak_hold_bands_db = [FLOOR_DB; 10];
    }

    /// Process a stereo audio chunk with host transport timing.
    #[allow(clippy::too_many_arguments)]
    pub fn push_block(
        &mut self,
        left: &[f32],
        right: &[f32],
        playing: bool,
        start_beat_q: f64,
        bpm: f64,
        meter_num: u32,
        meter_den: u32,
    ) {
        let n = left.len().min(right.len());
        let bpm = if bpm.is_finite() && (20.0..=400.0).contains(&bpm) {
            bpm
        } else {
            120.0
        };
        let meter_num = meter_num.clamp(1, 32);
        let meter_den = if matches!(meter_den, 1 | 2 | 4 | 8 | 16) {
            meter_den
        } else {
            4
        };
        let beats_per_bar = f64::from(meter_num) * (4.0 / f64::from(meter_den));
        let beats_per_sample = bpm / (60.0 * f64::from(self.sample_rate));

        self.host_playing = playing;
        self.host_bpm = bpm;
        self.meter_num = meter_num;
        self.meter_den = meter_den;
        if !playing {
            self.last_bar = None;
            self.last_beat_q = -1.0;
            self.transport_reset_pending = true;
        }
        let valid_pos = playing && start_beat_q.is_finite() && start_beat_q >= 0.0;
        if valid_pos {
            self.host_beat_q = start_beat_q;
            self.host_bar = ((start_beat_q / beats_per_bar).floor() as u32)
                .saturating_add(1)
                .clamp(1, 9999);
        }

        // Detect seek, any backward loop jump (even < 0.75 beats), or transport restart
        // so re-playing a bar refreshes its measurements cleanly instead of accumulating
        // post-edit audio onto stale pre-edit bar telemetry.
        let backward_jump =
            valid_pos && self.last_beat_q >= 0.0 && start_beat_q + 1e-4 < self.last_beat_q;
        let forward_jump =
            valid_pos && self.last_beat_q >= 0.0 && (start_beat_q - self.last_beat_q) > 0.75;
        let jumped =
            valid_pos && n > 0 && (backward_jump || forward_jump || self.transport_reset_pending);
        if valid_pos && n > 0 {
            self.transport_reset_pending = false;
        }
        let track_bars_active = self.track_bars && valid_pos;

        let bar_at = |idx: usize| -> u32 {
            let bq = start_beat_q + (idx as f64) * beats_per_sample;
            ((bq / beats_per_bar).floor() as u32)
                .saturating_add(1)
                .clamp(1, 9999)
        };

        let mut pos = 0usize;
        while pos < n {
            let hop_rem = self
                .hop_frames
                .saturating_sub(self.current_hop.frames)
                .max(1) as usize;
            let mut slice_end = (pos + hop_rem).min(n);

            if playing {
                let mut cur_bar = 0u32;
                if track_bars_active {
                    cur_bar = bar_at(pos);
                    // Split only at an actual bar boundary inside `[pos, slice_end)`.
                    if cur_bar < 9999 && bar_at(slice_end - 1) != cur_bar {
                        let mut lo = pos + 1;
                        let mut hi = slice_end;
                        while lo < hi {
                            let mid = lo + (hi - lo) / 2;
                            if bar_at(mid) == cur_bar {
                                lo = mid + 1;
                            } else {
                                hi = mid;
                            }
                        }
                        slice_end = lo;
                    }
                    if self.last_bar != Some(cur_bar) || (pos == 0 && jumped) {
                        let beat_q = start_beat_q + (pos as f64) * beats_per_sample;
                        let bar_frac = (beat_q / beats_per_bar).fract();
                        if bar_frac < 0.15 || (pos == 0 && jumped) {
                            self.bars.insert(cur_bar, BarEntry::default());
                        }
                        self.last_bar = Some(cur_bar);
                    }
                }

                let mut acc = EnergyAccum::default();
                let [kl_stages, kr_stages] = &mut self.k_filters;
                for i in pos..slice_end {
                    let l = f64::from(left[i]);
                    let r = f64::from(right[i]);
                    let l = if l.is_finite() { l } else { 0.0 };
                    let r = if r.is_finite() { r } else { 0.0 };

                    let abs_l = l.abs();
                    let abs_r = r.abs();
                    let peak = abs_l.max(abs_r);
                    acc.peak = acc.peak.max(peak);
                    acc.clipped += u64::from(abs_l >= 1.0) + u64::from(abs_r >= 1.0);
                    let tp = self.true_peak_interp.push([l, r]);
                    acc.true_peak = acc.true_peak.max(tp);

                    let kl_mid = kl_stages[0].process(l);
                    let kl = kl_stages[1].process(kl_mid);
                    let kr_mid = kr_stages[0].process(r);
                    let kr = kr_stages[1].process(kr_mid);
                    acc.k_sum += kl * kl + kr * kr;
                    acc.sq[0] += l * l;
                    acc.sq[1] += r * r;
                    acc.lr += l * r;

                    for pair in &mut self.band_filters {
                        let yl = pair.left.process(l);
                        let yr = pair.right.process(r);
                        acc.bands[pair.idx] += yl * yl + yr * yr;
                    }
                }
                acc.frames = (slice_end - pos) as u64;

                self.current_hop.add_accum(&acc);
                self.total.add_accum(&acc);
                if track_bars_active && (self.bars.len() <= 512 || self.bars.contains_key(&cur_bar))
                {
                    let entry = self.bars.entry(cur_bar).or_default();
                    entry.accum.add_accum(&acc);
                    if !entry.dirty {
                        entry.dirty = true;
                        self.dirty_bars.push(cur_bar);
                    }
                }
            } else {
                // Idle/free-play: always accumulate into `current_hop`, but only
                // accumulate clearly audible samples (`peak > 1e-5`) into `total`.
                let mut hop_acc = EnergyAccum::default();
                let mut audible_acc = EnergyAccum::default();
                let [kl_stages, kr_stages] = &mut self.k_filters;
                for i in pos..slice_end {
                    let l = f64::from(left[i]);
                    let r = f64::from(right[i]);
                    let l = if l.is_finite() { l } else { 0.0 };
                    let r = if r.is_finite() { r } else { 0.0 };

                    let abs_l = l.abs();
                    let abs_r = r.abs();
                    let peak = abs_l.max(abs_r);
                    let clipped = u64::from(abs_l >= 1.0) + u64::from(abs_r >= 1.0);
                    let tp = self.true_peak_interp.push([l, r]);

                    let kl_mid = kl_stages[0].process(l);
                    let kl = kl_stages[1].process(kl_mid);
                    let kr_mid = kr_stages[0].process(r);
                    let kr = kr_stages[1].process(kr_mid);
                    let k_sq = kl * kl + kr * kr;
                    let ll = l * l;
                    let rr = r * r;
                    let lr = l * r;

                    hop_acc.peak = hop_acc.peak.max(peak);
                    hop_acc.true_peak = hop_acc.true_peak.max(tp);
                    hop_acc.clipped += clipped;
                    hop_acc.k_sum += k_sq;
                    hop_acc.sq[0] += ll;
                    hop_acc.sq[1] += rr;
                    hop_acc.lr += lr;

                    if peak > 1e-5 {
                        audible_acc.frames += 1;
                        audible_acc.peak = audible_acc.peak.max(peak);
                        audible_acc.true_peak = audible_acc.true_peak.max(tp);
                        audible_acc.clipped += clipped;
                        audible_acc.k_sum += k_sq;
                        audible_acc.sq[0] += ll;
                        audible_acc.sq[1] += rr;
                        audible_acc.lr += lr;
                        for pair in &mut self.band_filters {
                            let yl = pair.left.process(l);
                            let yr = pair.right.process(r);
                            let be = yl * yl + yr * yr;
                            hop_acc.bands[pair.idx] += be;
                            audible_acc.bands[pair.idx] += be;
                        }
                    } else {
                        for pair in &mut self.band_filters {
                            let yl = pair.left.process(l);
                            let yr = pair.right.process(r);
                            hop_acc.bands[pair.idx] += yl * yl + yr * yr;
                        }
                    }
                }
                hop_acc.frames = (slice_end - pos) as u64;

                self.current_hop.add_accum(&hop_acc);
                if audible_acc.frames > 0 {
                    self.total.add_accum(&audible_acc);
                }
            }

            if self.current_hop.frames >= self.hop_frames {
                self.finish_hop();
            }
            pos = slice_end;
        }

        if valid_pos {
            if n > 0 {
                self.last_beat_q = start_beat_q + (n as f64) * beats_per_sample;
                self.host_beat_q = self.last_beat_q;
                self.host_bar = ((self.host_beat_q / beats_per_bar).floor() as u32)
                    .saturating_add(1)
                    .clamp(1, 9999);
            }
        } else {
            self.last_beat_q = -1.0;
        }
    }

    fn refresh_dirty_bars(&mut self) {
        for bar in self.dirty_bars.drain(..) {
            if let Some(entry) = self.bars.get_mut(&bar) {
                if entry.dirty {
                    entry.telemetry = entry.accum.to_bar_telemetry(bar, &self.available_bands);
                    entry.dirty = false;
                }
            }
        }
    }

    fn refresh_summary_cache(&mut self) {
        if !self.gated_400ms_energies.is_empty() {
            let abs_mean = self.gated_400ms_sum / self.gated_400ms_energies.len() as f64;
            self.cached_integrated_lufs = round2(bs1770_integrated_with_mean(
                &self.gated_400ms_energies,
                abs_mean,
            ));
        } else {
            self.cached_integrated_lufs = round2(self.total.lufs());
        }
        self.cached_lra_lu = round2(self.lra_hist.compute_lra_lu());
    }

    fn finish_hop(&mut self) {
        let finished = std::mem::take(&mut self.current_hop);
        if self.recent_hops.len() >= 30 {
            self.recent_hops.pop_front();
        }
        self.recent_hops.push_back(finished);

        self.refresh_dirty_bars();

        // Update 400 ms momentary window (last 4 hops) -> BS.1770 gating + peak-hold decay.
        let m_count = self.recent_hops.len().min(4);
        let mut m_accum = EnergyAccum::default();
        let skip_m = self.recent_hops.len() - m_count;
        for h in self.recent_hops.iter().skip(skip_m) {
            m_accum.add_accum(h);
        }

        let rt_bands = m_accum.bands_db(&self.available_bands);
        for i in 0..10 {
            // Smooth 1.2 dB per 100 ms decay on peak-hold caps.
            self.peak_hold_bands_db[i] = (self.peak_hold_bands_db[i] - 1.2)
                .max(rt_bands[i])
                .max(FLOOR_DB);
        }
        self.cached_momentary_lufs = round2(m_accum.lufs());
        self.cached_realtime_bands_db = rt_bands;
        self.cached_momentary_stereo = m_accum.stereo_metrics();

        if m_count == 4 {
            let e = m_accum.k_energy();
            if loudness_db(e) > GATE_LUFS && self.gated_400ms_energies.len() < 120_000 {
                self.gated_400ms_energies.push(e);
                self.gated_400ms_sum += e;
                if !self.defer_summary_cache {
                    let abs_mean = self.gated_400ms_sum / self.gated_400ms_energies.len() as f64;
                    self.cached_integrated_lufs = round2(bs1770_integrated_with_mean(
                        &self.gated_400ms_energies,
                        abs_mean,
                    ));
                }
            }
        }

        let mut st_accum = EnergyAccum::default();
        for h in &self.recent_hops {
            st_accum.add_accum(h);
        }
        let st_energy = st_accum.k_energy();
        let st_lufs = loudness_db(st_energy);
        self.cached_short_term_lufs = round2(st_lufs);

        if self.recent_hops.len() >= 10 && st_lufs > GATE_LUFS {
            self.lra_hist.push(st_energy, st_lufs);
            if !self.defer_summary_cache {
                self.cached_lra_lu = round2(self.lra_hist.compute_lra_lu());
            }
        }
    }

    pub fn flush_tail(&mut self) {
        if self.current_hop.frames > 0 {
            self.finish_hop();
        } else {
            self.refresh_dirty_bars();
        }
        if self.defer_summary_cache {
            self.refresh_summary_cache();
        }
    }

    pub fn snapshot(
        &self,
        bus_id: &str,
        bus_name: &str,
        role: BusRole,
        frozen: bool,
        reference: Option<ReferenceProfile>,
    ) -> BusTelemetrySnapshot {
        let (momentary_lufs, short_term_lufs, realtime_bands_db, fallback_stereo) =
            if !self.recent_hops.is_empty() {
                (
                    self.cached_momentary_lufs,
                    self.cached_short_term_lufs,
                    self.cached_realtime_bands_db,
                    self.cached_momentary_stereo,
                )
            } else {
                let lufs = round2(self.current_hop.lufs());
                (
                    lufs,
                    lufs,
                    self.current_hop.bands_db(&self.available_bands),
                    self.current_hop.stereo_metrics(),
                )
            };

        let integrated_lufs = if self.gated_400ms_energies.is_empty() {
            round2(self.total.lufs())
        } else {
            self.cached_integrated_lufs
        };
        let loudness_range_lu = self.cached_lra_lu;

        let sample_peak_db = round2(db_amp(self.total.peak));
        let true_peak_db = round2(db_amp(self.total.true_peak));
        let rms_db = self.total.rms_db();
        let crest_db = if rms_db > FLOOR_DB + 1.0 && true_peak_db > FLOOR_DB + 1.0 {
            round2((true_peak_db - rms_db).max(0.0))
        } else {
            0.0
        };

        let (lr_balance_db, correlation, mono_loss_db) = if self.total.frames > 0 {
            self.total.stereo_metrics()
        } else {
            fallback_stereo
        };

        let bars = self
            .bars
            .iter()
            .filter(|(_, entry)| entry.accum.frames > 0)
            .map(|(&bar, entry)| {
                if entry.dirty {
                    entry.accum.to_bar_telemetry(bar, &self.available_bands)
                } else {
                    entry.telemetry.clone()
                }
            })
            .collect();

        BusTelemetrySnapshot {
            bus_id: bus_id.to_owned(),
            bus_name: bus_name.to_owned(),
            role,
            pid: std::process::id(),
            updated_epoch_ms: now_epoch_ms(),
            sample_rate: self.sample_rate,
            host_playing: self.host_playing,
            host_bpm: round2(self.host_bpm),
            host_beat_q: round3(self.host_beat_q),
            host_bar: self.host_bar,
            meter_num: self.meter_num,
            meter_den: self.meter_den,
            frozen,
            frames_measured: self.total.frames,
            seconds_measured: round2(self.total.frames as f64 / f64::from(self.sample_rate)),
            momentary_lufs,
            short_term_lufs,
            integrated_lufs,
            loudness_range_lu,
            sample_peak_db,
            true_peak_db,
            clipped_samples: self.total.clipped,
            crest_db,
            lr_balance_db,
            correlation,
            mono_loss_db,
            realtime_bands_db,
            peak_hold_bands_db: self.peak_hold_bands_db.map(round2),
            avg_bands_db: self.total.bands_db(&self.available_bands),
            available_bands: self.available_bands,
            reference,
            bars,
        }
    }
}

fn bs1770_integrated_with_mean(gated_400ms: &[f64], abs_mean: f64) -> f64 {
    // Relative threshold is -10 LU below ungated mean: 10^(-10/10) = 0.1 in linear energy.
    let rel_threshold_energy = abs_mean * 0.1;
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for &e in gated_400ms {
        if e > rel_threshold_energy {
            sum += e;
            count += 1;
        }
    }
    if count == 0 {
        loudness_db(abs_mean)
    } else {
        loudness_db(sum / count as f64)
    }
}

#[cfg(test)]
fn bs1770_integrated(gated_400ms: &[f64], total: &EnergyAccum) -> f64 {
    if gated_400ms.is_empty() {
        return total.lufs();
    }
    let abs_mean = gated_400ms.iter().sum::<f64>() / gated_400ms.len() as f64;
    bs1770_integrated_with_mean(gated_400ms, abs_mean)
}

#[cfg(test)]
fn compute_lra(short_term: &[f64]) -> f64 {
    // EBU Tech 3342 Loudness Range (LRA):
    // 1. Absolute gate at -70 LUFS.
    let mut abs_gated: Vec<f64> = short_term
        .iter()
        .copied()
        .filter(|&v| v.is_finite() && v > GATE_LUFS)
        .collect();
    if abs_gated.len() < 4 {
        return 0.0;
    }

    // 2. Ungated mean linear power of blocks > -70 LUFS, then -20 LU relative gate.
    let mean_power = abs_gated
        .iter()
        .map(|&lufs| 10.0_f64.powf(lufs / 10.0))
        .sum::<f64>()
        / abs_gated.len() as f64;
    if !mean_power.is_finite() || mean_power <= 0.0 {
        return 0.0;
    }
    let rel_threshold = 10.0 * mean_power.log10() - 20.0;
    abs_gated.retain(|&lufs| lufs >= rel_threshold);
    if abs_gated.len() < 4 {
        return 0.0;
    }

    // 3. Difference between 95th and 10th percentiles of relative-gated blocks.
    abs_gated.sort_by(|a, b| a.total_cmp(b));
    let lo = abs_gated[((abs_gated.len() - 1) as f64 * 0.10).round() as usize];
    let hi = abs_gated[((abs_gated.len() - 1) as f64 * 0.95).round() as usize];
    (hi - lo).max(0.0)
}

// ---------------------------------------------------------------------------
// Reference WAV Analyzer (Pure-Rust RIFF/WAVE PCM16/24/32 + IEEE Float32)
// ---------------------------------------------------------------------------

/// Analyze any standard uncompressed WAV file (`PCM 8/16/24/32` or `IEEE Float 32`)
/// through the exact same BS.1770-5 + 10-octave engine as live DAW audio.
pub fn analyze_reference_wav(path: &Path) -> Result<ReferenceProfile, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let (sample_rate, left, right) = decode_wav_stereo(&bytes)?;
    if left.is_empty() {
        return Err("reference WAV contains no audio frames".into());
    }

    let mut meter = StreamingMixMeter::new_for_offline_analysis(sample_rate);
    const CHUNK: usize = 4096;
    let beats_per_sample = 120.0 / (60.0 * f64::from(sample_rate));
    let mut off = 0usize;
    while off < left.len() {
        let end = (off + CHUNK).min(left.len());
        meter.push_block(
            &left[off..end],
            &right[off..end],
            true,
            off as f64 * beats_per_sample,
            120.0,
            4,
            4,
        );
        off = end;
    }
    meter.flush_tail();
    let snap = meter.snapshot("ref", "Reference", BusRole::Master, true, None);
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Reference")
        .to_owned();
    Ok(ReferenceProfile {
        name,
        source_path: Some(path.to_path_buf()),
        target_lufs: snap.integrated_lufs,
        target_true_peak_dbtp: snap.true_peak_db,
        target_crest_db: snap.crest_db,
        target_correlation: snap.correlation,
        bands_db: snap.avg_bands_db,
        relative_bands_db: mean_center_bands(snap.avg_bands_db),
    })
}

fn decode_wav_stereo(bytes: &[u8]) -> Result<(u32, Vec<f32>, Vec<f32>), String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("unsupported file: expected uncompressed RIFF/WAVE (.wav)".into());
    }
    let mut pos = 12usize;
    let mut audio_format = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(bytes.len());
        let payload = &bytes[payload_start..payload_end];

        if id == b"fmt " && payload.len() >= 16 {
            audio_format = u16::from_le_bytes([payload[0], payload[1]]);
            channels = u16::from_le_bytes([payload[2], payload[3]]);
            sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);
            if audio_format == 0xFFFE && payload.len() >= 40 {
                // WAVE_FORMAT_EXTENSIBLE: inspect sub-format GUID first 2 bytes.
                audio_format = u16::from_le_bytes([payload[24], payload[25]]);
            }
        } else if id == b"data" {
            data_slice = Some(payload);
        }

        pos = payload_start.saturating_add(size + (size & 1));
    }

    let data = data_slice.ok_or_else(|| "WAV missing data chunk".to_string())?;
    if channels == 0 || sample_rate < 8_000 {
        return Err("invalid WAV header".into());
    }
    let bytes_per_sample = (bits_per_sample / 8) as usize;
    if bytes_per_sample == 0 {
        return Err("invalid WAV bit depth".into());
    }
    let frame_stride = bytes_per_sample * channels as usize;
    let frame_count = data.len() / frame_stride;
    let mut left = Vec::with_capacity(frame_count);
    let mut right = Vec::with_capacity(frame_count);

    let read_sample = |slice: &[u8]| -> Result<f32, String> {
        match (audio_format, bits_per_sample) {
            (1, 8) => Ok((f32::from(slice[0]) - 128.0) / 128.0),
            (1, 16) => {
                let v = i16::from_le_bytes([slice[0], slice[1]]);
                Ok(f32::from(v) / 32768.0)
            }
            (1, 24) => {
                let sign = if slice[2] & 0x80 != 0 { 0xFF } else { 0x00 };
                let v = i32::from_le_bytes([slice[0], slice[1], slice[2], sign]);
                Ok((v as f64 / 8_388_608.0) as f32)
            }
            (1, 32) => {
                let v = i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
                Ok((v as f64 / 2_147_483_648.0) as f32)
            }
            (3, 32) => Ok(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])),
            _ => Err(format!(
                "unsupported WAV encoding format={audio_format} bits={bits_per_sample}"
            )),
        }
    };

    for f_idx in 0..frame_count {
        let base = f_idx * frame_stride;
        let l = read_sample(&data[base..base + bytes_per_sample])?;
        let r = if channels >= 2 {
            read_sample(&data[base + bytes_per_sample..base + 2 * bytes_per_sample])?
        } else {
            l
        };
        left.push(l);
        right.push(r);
    }

    Ok((sample_rate, left, right))
}

// ---------------------------------------------------------------------------
// Reference Comparison & Automatic Mixing Findings Engine
// ---------------------------------------------------------------------------

pub fn compute_reference_delta(
    master: &BusTelemetrySnapshot,
    reference: &ReferenceProfile,
) -> ReferenceDelta {
    let mix_rel = mean_center_bands(master.avg_bands_db);
    let ref_rel = mean_center_bands(reference.relative_bands_db);
    let mut band_deltas_db = [0.0_f64; 10];
    for i in 0..10 {
        if master.available_bands[i] && master.avg_bands_db[i] > FLOOR_DB + 1.0 {
            band_deltas_db[i] = round2(mix_rel[i] - ref_rel[i]);
        }
    }
    ReferenceDelta {
        reference_name: reference.name.clone(),
        lufs_delta: round2(master.integrated_lufs - reference.target_lufs),
        crest_delta_db: round2(master.crest_db - reference.target_crest_db),
        correlation_delta: round3(master.correlation - reference.target_correlation),
        band_deltas_db,
    }
}

pub fn compute_mix_session(buses: Vec<BusTelemetrySnapshot>) -> MixSessionReport {
    let mut buses = buses;
    // Master bus first, then alphabetical by name.
    buses.sort_by(|a, b| {
        let rank = |r: BusRole| match r {
            BusRole::Master => 0u8,
            BusRole::Bus => 1u8,
        };
        rank(a.role)
            .cmp(&rank(b.role))
            .then_with(|| a.bus_name.to_lowercase().cmp(&b.bus_name.to_lowercase()))
            .then_with(|| a.bus_id.cmp(&b.bus_id))
    });

    let master = buses
        .iter()
        .find(|b| b.role == BusRole::Master)
        .or_else(|| buses.first());

    let active_ref = master
        .and_then(|m| m.reference.as_ref())
        .or_else(|| buses.iter().find_map(|b| b.reference.as_ref()));

    let reference_delta = match (master, active_ref) {
        (Some(m), Some(r)) if m.frames_measured > 0 && m.integrated_lufs > AUDIBLE_LUFS => {
            Some(compute_reference_delta(m, r))
        }
        _ => None,
    };

    let mut findings = Vec::new();

    // 1. Per-bus technical checks (True Peak, Clipping, Mono Compatibility, L/R Balance, Jumps, Crest)
    for bus in &buses {
        if bus.frames_measured == 0 {
            continue;
        }
        if bus.clipped_samples > 0 || bus.true_peak_db >= TRUE_PEAK_CRIT_DBTP {
            let peak_bar = bus
                .bars
                .iter()
                .max_by(|a, b| a.true_peak_db.total_cmp(&b.true_peak_db))
                .map(|b| b.bar);
            findings.push(MixFinding {
                severity: FindingSeverity::Critical,
                category: FindingCategory::Peak,
                bus_names: vec![bus.bus_name.clone()],
                bar_start: peak_bar,
                bar_end: peak_bar,
                band_index: None,
                summary: format!(
                    "{} true peak {:.2} dBTP ({} clipped samples)",
                    bus.bus_name, bus.true_peak_db, bus.clipped_samples
                ),
                suggestion: "Lower channel trim or set limiter ceiling to -1.0 dBTP.".into(),
            });
        } else if bus.true_peak_db > TRUE_PEAK_WARN_DBTP {
            let peak_bar = bus
                .bars
                .iter()
                .max_by(|a, b| a.true_peak_db.total_cmp(&b.true_peak_db))
                .map(|b| b.bar);
            findings.push(MixFinding {
                severity: FindingSeverity::Warning,
                category: FindingCategory::Peak,
                bus_names: vec![bus.bus_name.clone()],
                bar_start: peak_bar,
                bar_end: peak_bar,
                band_index: None,
                summary: format!(
                    "{} true peak {:.2} dBTP exceeds -1.0 dBTP streaming ceiling",
                    bus.bus_name, bus.true_peak_db
                ),
                suggestion:
                    "Pull output ceiling down ~1 dB to prevent codec inter-sample clipping.".into(),
            });
        }

        if bus.integrated_lufs > AUDIBLE_LUFS {
            if bus.mono_loss_db < MONO_LOSS_LIMIT_DB || bus.correlation < CORRELATION_WARN_MIN {
                let worst_bar = bus
                    .bars
                    .iter()
                    .filter(|b| b.lufs > AUDIBLE_LUFS)
                    .min_by(|a, b| a.correlation.total_cmp(&b.correlation))
                    .map(|b| b.bar);
                findings.push(MixFinding {
                    severity: if bus.correlation < 0.0 {
                        FindingSeverity::Critical
                    } else {
                        FindingSeverity::Warning
                    },
                    category: FindingCategory::Mono,
                    bus_names: vec![bus.bus_name.clone()],
                    bar_start: worst_bar,
                    bar_end: worst_bar,
                    band_index: None,
                    summary: format!(
                        "{} phase/mono risk: correlation {:+.2}, mono loss {:.1} dB",
                        bus.bus_name, bus.correlation, bus.mono_loss_db
                    ),
                    suggestion:
                        "Narrow stereo width below 200 Hz or check chorus/Haas delay phase.".into(),
                });
            }

            if bus.lr_balance_db.abs() > BALANCE_LIMIT_DB {
                let side = if bus.lr_balance_db > 0.0 {
                    "Right"
                } else {
                    "Left"
                };
                findings.push(MixFinding {
                    severity: FindingSeverity::Warning,
                    category: FindingCategory::Balance,
                    bus_names: vec![bus.bus_name.clone()],
                    bar_start: None,
                    bar_end: None,
                    band_index: None,
                    summary: format!(
                        "{} leans {:.1} dB to the {}",
                        bus.bus_name,
                        bus.lr_balance_db.abs(),
                        side
                    ),
                    suggestion: "Re-center main low-end/lead elements or counter-pan opposing parts."
                        .into(),
                });
            }

            if bus.role == BusRole::Master && bus.crest_db > 0.1 && bus.crest_db < CREST_MIN_DB {
                findings.push(MixFinding {
                    severity: FindingSeverity::Info,
                    category: FindingCategory::Dynamics,
                    bus_names: vec![bus.bus_name.clone()],
                    bar_start: None,
                    bar_end: None,
                    band_index: None,
                    summary: format!(
                        "{} crest factor is tight ({:.1} dB) — mix may sound over-compressed",
                        bus.bus_name, bus.crest_db
                    ),
                    suggestion: "Ease master limiter drive or lengthen bus compressor attack time."
                        .into(),
                });
            }
        }

        // Bar-to-bar sudden loudness jumps on Master.
        if bus.role == BusRole::Master && bus.bars.len() >= 2 {
            for win in bus.bars.windows(2) {
                let prev = &win[0];
                let curr = &win[1];
                if curr.bar == prev.bar + 1 && prev.lufs > AUDIBLE_LUFS && curr.lufs > AUDIBLE_LUFS
                {
                    let jump = curr.lufs - prev.lufs;
                    if jump.abs() >= LOUDNESS_JUMP_LU {
                        findings.push(MixFinding {
                            severity: FindingSeverity::Info,
                            category: FindingCategory::Loudness,
                            bus_names: vec![bus.bus_name.clone()],
                            bar_start: Some(prev.bar),
                            bar_end: Some(curr.bar),
                            band_index: None,
                            summary: format!(
                                "{} loudness jump {:+.1} LU entering Bar {} ({:.1} -> {:.1} LUFS)",
                                bus.bus_name, jump, curr.bar, prev.lufs, curr.lufs
                            ),
                            suggestion: "Check section automation or transition swell/trim levels."
                                .into(),
                        });
                    }
                }
            }
        }
    }

    // 2. Reference tonal balance deviations on Master.
    if let (Some(m), Some(delta)) = (master, &reference_delta) {
        for (idx, &d) in delta.band_deltas_db.iter().enumerate() {
            // Focus tone findings on core audible bands 63 Hz .. 8 kHz.
            if (1..=8).contains(&idx) && d.abs() >= TONE_DELTA_WARN_DB {
                let dir = if d > 0.0 { "excess" } else { "deficit" };
                let action = if d > 0.0 {
                    format!(
                        "Try a {:.1} dB bell cut around {} Hz.",
                        d * 0.6,
                        BAND_LABELS[idx]
                    )
                } else {
                    format!(
                        "Try a +{:.1} dB gentle boost around {} Hz.",
                        d.abs() * 0.6,
                        BAND_LABELS[idx]
                    )
                };
                findings.push(MixFinding {
                    severity: if d.abs() >= 6.5 {
                        FindingSeverity::Warning
                    } else {
                        FindingSeverity::Info
                    },
                    category: FindingCategory::Tone,
                    bus_names: vec![m.bus_name.clone()],
                    bar_start: None,
                    bar_end: None,
                    band_index: Some(idx),
                    summary: format!(
                        "{} {} Hz {:+.1} dB {} vs '{}'",
                        m.bus_name, BAND_LABELS[idx], d, dir, delta.reference_name
                    ),
                    suggestion: action,
                });
            }
        }
    }

    // 3. Cross-Bus Frequency Clash / Masking Detection across non-master buses!
    let stem_buses: Vec<&BusTelemetrySnapshot> = buses
        .iter()
        .filter(|b| {
            b.role == BusRole::Bus && b.frames_measured > 0 && b.integrated_lufs > AUDIBLE_LUFS
        })
        .collect();
    for i in 0..stem_buses.len() {
        for j in (i + 1)..stem_buses.len() {
            detect_pairwise_masking(stem_buses[i], stem_buses[j], &mut findings);
        }
    }

    findings.sort_by_key(|a| a.severity);
    findings.truncate(24);

    MixSessionReport {
        schema: LISTEN_SCHEMA.into(),
        updated_epoch_ms: now_epoch_ms(),
        buses,
        reference_delta,
        findings,
    }
}

fn detect_pairwise_masking(
    a: &BusTelemetrySnapshot,
    b: &BusTelemetrySnapshot,
    out: &mut Vec<MixFinding>,
) {
    let a_bars: BTreeMap<u32, &BarTelemetry> = a.bars.iter().map(|br| (br.bar, br)).collect();
    let b_bars: BTreeMap<u32, &BarTelemetry> = b.bars.iter().map(|br| (br.bar, br)).collect();

    // Check bands 63 Hz .. 4 kHz (indices 1..=7) where masking hurts clarity most.
    for band_idx in 1..=7 {
        if !a.available_bands[band_idx] || !b.available_bands[band_idx] {
            continue;
        }

        // First look for bar-aligned overlaps.
        let mut clash_bars: Vec<(u32, f64, f64, f64)> = Vec::new();
        for (&bar, bar_a) in &a_bars {
            if let Some(bar_b) = b_bars.get(&bar) {
                if bar_a.lufs <= AUDIBLE_LUFS || bar_b.lufs <= AUDIBLE_LUFS {
                    continue;
                }
                let max_a = bar_a.bands_db.iter().copied().fold(FLOOR_DB, f64::max);
                let max_b = bar_b.bands_db.iter().copied().fold(FLOOR_DB, f64::max);
                let va = bar_a.bands_db[band_idx];
                let vb = bar_b.bands_db[band_idx];
                let diff = (va - vb).abs();
                if va >= -38.0
                    && vb >= -38.0
                    && va >= max_a - 12.0
                    && vb >= max_b - 12.0
                    && diff <= 6.5
                {
                    clash_bars.push((bar, va, vb, diff));
                }
            }
        }

        if !clash_bars.is_empty() {
            let first_bar = clash_bars.first().unwrap().0;
            let last_bar = clash_bars.last().unwrap().0;
            let mean_a = clash_bars.iter().map(|c| c.1).sum::<f64>() / clash_bars.len() as f64;
            let mean_b = clash_bars.iter().map(|c| c.2).sum::<f64>() / clash_bars.len() as f64;
            let min_margin = clash_bars.iter().map(|c| c.3).fold(f64::INFINITY, f64::min);
            let severity = if min_margin <= 3.0 && band_idx <= 3 {
                FindingSeverity::Warning
            } else {
                FindingSeverity::Info
            };
            let range_txt = if first_bar == last_bar {
                format!("Bar {first_bar}")
            } else {
                format!("Bar {first_bar}-{last_bar}")
            };
            let suggestion = if band_idx <= 2 {
                format!(
                    "Carve 2-4 dB at {} Hz on one bus or add subtle sidechain ducking.",
                    BAND_LABELS[band_idx]
                )
            } else {
                format!(
                    "Dip 2-3 dB at {} Hz on the backing bus or pan elements apart to clear masking.",
                    BAND_LABELS[band_idx]
                )
            };
            out.push(MixFinding {
                severity,
                category: FindingCategory::Masking,
                bus_names: vec![a.bus_name.clone(), b.bus_name.clone()],
                bar_start: Some(first_bar),
                bar_end: Some(last_bar),
                band_index: Some(band_idx),
                summary: format!(
                    "{} & {} clash at {} Hz ({range_txt}): {:.1} vs {:.1} dBFS ({:.1} dB margin)",
                    a.bus_name, b.bus_name, BAND_LABELS[band_idx], mean_a, mean_b, min_margin
                ),
                suggestion,
            });
            continue;
        }

        // Fallback when DAW bars weren't aligned (e.g., live free-play auditioning):
        // compare session-average octave bands.
        let max_a = a.avg_bands_db.iter().copied().fold(FLOOR_DB, f64::max);
        let max_b = b.avg_bands_db.iter().copied().fold(FLOOR_DB, f64::max);
        let va = a.avg_bands_db[band_idx];
        let vb = b.avg_bands_db[band_idx];
        let diff = (va - vb).abs();
        if va >= -36.0 && vb >= -36.0 && va >= max_a - 10.0 && vb >= max_b - 10.0 && diff <= 5.0 {
            out.push(MixFinding {
                severity: if diff <= 2.5 && band_idx <= 3 {
                    FindingSeverity::Warning
                } else {
                    FindingSeverity::Info
                },
                category: FindingCategory::Masking,
                bus_names: vec![a.bus_name.clone(), b.bus_name.clone()],
                bar_start: None,
                bar_end: None,
                band_index: Some(band_idx),
                summary: format!(
                    "{} & {} overlap at {} Hz: {:.1} vs {:.1} dBFS ({:.1} dB margin)",
                    a.bus_name, b.bus_name, BAND_LABELS[band_idx], va, vb, diff
                ),
                suggestion: format!(
                    "Create EQ separation around {} Hz so one bus leads cleanly.",
                    BAND_LABELS[band_idx]
                ),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Local Multi-Bus IPC Hub (`~/.maac/listen/`)
// ---------------------------------------------------------------------------

pub fn default_listen_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("MAAC_LISTEN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        return PathBuf::from(home).join(".maac").join("listen");
    }
    std::env::temp_dir().join("maac-listen")
}

/// Publish one `MaaC Listen` bus snapshot atomically (compact JSON), read all
/// active peer buses, compute cross-bus findings, and write merged
/// `<dir>/mix-session.json` when this bus is elected as the session writer.
pub fn publish_and_merge_session(
    session_dir: &Path,
    own_snapshot: &BusTelemetrySnapshot,
) -> Result<MixSessionReport, String> {
    let buses_dir = session_dir.join("buses");
    fs::create_dir_all(&buses_dir)
        .map_err(|e| format!("cannot create {}: {e}", buses_dir.display()))?;

    let safe_id = sanitize_id(&own_snapshot.bus_id);
    let bus_file = buses_dir.join(format!("{safe_id}.json"));
    write_json_compact_atomic(&bus_file, own_snapshot)?;

    let report = load_live_session_from_dir(session_dir, BUS_STALE_MS)?;
    if should_write_merged_session(&own_snapshot.bus_id, &report.buses) {
        let merged_file = session_dir.join("mix-session.json");
        let _ = write_json_compact_atomic(&merged_file, &report);
    }
    Ok(report)
}

/// Remove a bus's live file when its plugin instance is dropped/unloaded.
pub fn remove_bus_snapshot(session_dir: &Path, bus_id: &str) {
    let safe_id = sanitize_id(bus_id);
    let bus_file = session_dir.join("buses").join(format!("{safe_id}.json"));
    let _ = fs::remove_file(&bus_file);
    if let Ok(report) = load_live_session_from_dir(session_dir, BUS_STALE_MS) {
        let _ = write_json_compact_atomic(&session_dir.join("mix-session.json"), &report);
    }
}

/// Read all active buses in `session_dir/buses/` (unlinking stale files older
/// than `max_age_ms` and deduplicating by `bus_id`) and compute the unified
/// `MixSessionReport`.
pub fn load_live_session_from_dir(
    session_dir: &Path,
    max_age_ms: u64,
) -> Result<MixSessionReport, String> {
    let buses_dir = session_dir.join("buses");
    let now = now_epoch_ms();
    let orphan_tmp_age = Duration::from_millis(max_age_ms.max(BUS_STALE_MS).saturating_mul(3));
    let mut by_bus_id: BTreeMap<String, BusTelemetrySnapshot> = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(&buses_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("json") => {
                    if let Ok(raw) = fs::read_to_string(&path) {
                        if let Ok(snap) = serde_json::from_str::<BusTelemetrySnapshot>(&raw) {
                            if now.saturating_sub(snap.updated_epoch_ms) <= max_age_ms {
                                match by_bus_id.get(&snap.bus_id) {
                                    Some(existing)
                                        if existing.updated_epoch_ms > snap.updated_epoch_ms => {}
                                    _ => {
                                        by_bus_id.insert(snap.bus_id.clone(), snap);
                                    }
                                }
                            } else {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                }
                Some("tmp") => {
                    if let Ok(meta) = entry.metadata() {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().is_ok_and(|age| age > orphan_tmp_age) {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(compute_mix_session(by_bus_id.into_values().collect()))
}

/// Read the latest merged session file (`mix-session.json`), falling back to
/// scanning `buses/` if `mix-session.json` is absent.
pub fn read_session_report(session_dir: &Path) -> Result<MixSessionReport, String> {
    let merged = session_dir.join("mix-session.json");
    if merged.is_file() {
        let raw = fs::read_to_string(&merged)
            .map_err(|e| format!("cannot read {}: {e}", merged.display()))?;
        let report: MixSessionReport =
            serde_json::from_str(&raw).map_err(|e| format!("invalid mix-session.json: {e}"))?;
        return Ok(report);
    }
    load_live_session_from_dir(session_dir, BUS_STALE_MS * 30)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| format!("serialize failed: {e}"))?;
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut tmp_name = OsString::from(".");
    tmp_name.push(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("listen")),
    );
    tmp_name.push(format!(".{pid}.{seq}.tmp"));
    let tmp = match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };
    if let Err(e) = fs::write(&tmp, json) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {} failed: {e}", tmp.display()));
    }
    if let Err(first_err) = fs::rename(&tmp, path) {
        #[cfg(windows)]
        {
            let mut last_err = first_err;
            let mut renamed = false;
            for _ in 0..3 {
                let _ = fs::remove_file(path);
                match fs::rename(&tmp, path) {
                    Ok(()) => {
                        renamed = true;
                        break;
                    }
                    Err(err) => {
                        last_err = err;
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
            }
            if !renamed {
                let _ = fs::remove_file(&tmp);
                return Err(format!(
                    "rename {} -> {} failed: {last_err}",
                    tmp.display(),
                    path.display()
                ));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = fs::remove_file(&tmp);
            return Err(format!(
                "rename {} -> {} failed: {first_err}",
                tmp.display(),
                path.display()
            ));
        }
    }
    Ok(())
}

fn sanitize_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "bus".into()
    } else {
        cleaned
    }
}

static COMPACT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Serialize compact JSON (no pretty whitespace) and atomically replace `path`.
/// Temp files use a `.tmp` extension so peer `.json` directory scans skip in-flight writes.
fn write_json_compact_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let json = serde_json::to_string(value).map_err(|e| format!("serialize failed: {e}"))?;
    let seq = COMPACT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, json).map_err(|e| format!("write {} failed: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {} failed: {e}", tmp.display(), path.display())
    })
}

/// Deterministic single-writer election for `mix-session.json`:
/// prefers the `BusRole::Master` instance with the lowest `bus_id`, or falls
/// back to the lowest active `bus_id` when no Master instance is present.
pub fn should_write_merged_session(
    own_bus_id: &str,
    active_buses: &[BusTelemetrySnapshot],
) -> bool {
    let leader = active_buses
        .iter()
        .filter(|b| b.role == BusRole::Master)
        .min_by(|a, b| a.bus_id.cmp(&b.bus_id))
        .or_else(|| active_buses.iter().min_by(|a, b| a.bus_id.cmp(&b.bus_id)));
    leader.is_none_or(|b| b.bus_id == own_bus_id)
}

type FileStamp = (Option<SystemTime>, u64);

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Per-instance metadata-keyed IPC cache eliminating redundant disk reads and
/// JSON parses for unchanged peer `buses/*.json` and `baseline.json` files.
#[derive(Debug, Default)]
pub struct ListenIpcCache {
    peer_buses: BTreeMap<PathBuf, (FileStamp, BusTelemetrySnapshot)>,
    last_active_peer_ids: BTreeSet<String>,
    baseline_path: Option<PathBuf>,
    baseline_stamp: Option<FileStamp>,
    baseline_cached: Option<MixBaselineSnapshot>,
    #[cfg(test)]
    peer_parse_count: usize,
    #[cfg(test)]
    baseline_parse_count: usize,
}

impl ListenIpcCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate_baseline(&mut self) {
        self.baseline_path = None;
        self.baseline_stamp = None;
        self.baseline_cached = None;
    }

    /// Publish this instance's bus snapshot (compact JSON), load only peer bus
    /// files whose `(modified, len)` changed since last tick, compute the
    /// unified session report, and write `mix-session.json` only if elected.
    ///
    /// Returns `(report, peers_changed)`.
    pub fn publish_and_merge(
        &mut self,
        session_dir: &Path,
        own_snapshot: &BusTelemetrySnapshot,
    ) -> Result<(MixSessionReport, bool), String> {
        let buses_dir = session_dir.join("buses");
        fs::create_dir_all(&buses_dir)
            .map_err(|e| format!("cannot create {}: {e}", buses_dir.display()))?;

        let safe_id = sanitize_id(&own_snapshot.bus_id);
        let own_bus_file = buses_dir.join(format!("{safe_id}.json"));
        write_json_compact_atomic(&own_bus_file, own_snapshot)?;

        let mut seen_paths = BTreeSet::new();
        let mut peers_changed = false;
        if let Ok(entries) = fs::read_dir(&buses_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path == own_bus_file || path.extension().and_then(|e| e.to_str()) != Some("json")
                {
                    continue;
                }
                let Some(stamp) = read_file_stamp(&path) else {
                    continue;
                };
                seen_paths.insert(path.clone());
                let hit = self
                    .peer_buses
                    .get(&path)
                    .is_some_and(|(cached_stamp, _)| *cached_stamp == stamp);
                if hit {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&path) {
                    if let Ok(snap) = serde_json::from_str::<BusTelemetrySnapshot>(&raw) {
                        self.peer_buses.insert(path, (stamp, snap));
                        peers_changed = true;
                        #[cfg(test)]
                        {
                            self.peer_parse_count += 1;
                        }
                    }
                }
            }
        }

        let prev_cached_len = self.peer_buses.len();
        self.peer_buses.retain(|p, _| seen_paths.contains(p));
        if self.peer_buses.len() != prev_cached_len {
            peers_changed = true;
        }

        let now = now_epoch_ms();
        let mut stale_paths = Vec::new();
        let mut by_id: BTreeMap<String, BusTelemetrySnapshot> = BTreeMap::new();
        by_id.insert(own_snapshot.bus_id.clone(), own_snapshot.clone());
        for (path, (_, snap)) in &self.peer_buses {
            if now.saturating_sub(snap.updated_epoch_ms) > BUS_STALE_MS {
                stale_paths.push(path.clone());
                continue;
            }
            if snap.bus_id == own_snapshot.bus_id {
                continue;
            }
            match by_id.entry(snap.bus_id.clone()) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(snap.clone());
                }
                std::collections::btree_map::Entry::Occupied(mut o) => {
                    if snap.updated_epoch_ms >= o.get().updated_epoch_ms {
                        o.insert(snap.clone());
                    }
                }
            }
        }
        for stale in stale_paths {
            let _ = fs::remove_file(&stale);
            self.peer_buses.remove(&stale);
            peers_changed = true;
        }
        let active_peer_ids: BTreeSet<String> = by_id
            .keys()
            .filter(|id| id.as_str() != own_snapshot.bus_id.as_str())
            .cloned()
            .collect();
        let buses: Vec<BusTelemetrySnapshot> = by_id.into_values().collect();
        if active_peer_ids != self.last_active_peer_ids {
            self.last_active_peer_ids = active_peer_ids;
            peers_changed = true;
        }

        let report = compute_mix_session(buses);
        if should_write_merged_session(&own_snapshot.bus_id, &report.buses) {
            let merged_file = session_dir.join("mix-session.json");
            let _ = write_json_compact_atomic(&merged_file, &report);
        }
        Ok((report, peers_changed))
    }

    /// Load a baseline snapshot, reusing the cached parsed value whenever
    /// `(modified, len)` metadata is unchanged. Returns `(baseline, changed)`.
    pub fn load_baseline(
        &mut self,
        session_dir: &Path,
        name: Option<&str>,
    ) -> Result<(Option<MixBaselineSnapshot>, bool), String> {
        let (_, path) = baseline_snapshot_path(session_dir, name)?;
        let Some(stamp) = read_file_stamp(&path) else {
            let changed = self.baseline_cached.is_some() || self.baseline_stamp.is_some();
            self.invalidate_baseline();
            return Ok((None, changed));
        };
        if self.baseline_path.as_deref() == Some(path.as_path())
            && self.baseline_stamp == Some(stamp)
            && self.baseline_cached.is_some()
        {
            return Ok((self.baseline_cached.clone(), false));
        }

        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let snapshot: MixBaselineSnapshot = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid baseline snapshot {}: {e}", path.display()))?;
        #[cfg(test)]
        {
            self.baseline_parse_count += 1;
        }
        self.baseline_path = Some(path);
        self.baseline_stamp = Some(stamp);
        self.baseline_cached = Some(snapshot.clone());
        Ok((Some(snapshot), true))
    }
}

// ---------------------------------------------------------------------------
// Baseline Snapshots & Before/After Mix Diff
// ---------------------------------------------------------------------------

/// Resolve the baseline snapshot path inside `session_dir`.
/// `None` / `""` / `"default"` maps to `<session_dir>/baseline.json`;
/// any other valid identifier (`[A-Za-z0-9_-]{1,48}`) maps to
/// `<session_dir>/snapshots/<name>.json`.
pub fn baseline_snapshot_path(
    session_dir: &Path,
    name: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let raw = name.map(str::trim).unwrap_or("");
    if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
        return Ok(("default".into(), session_dir.join("baseline.json")));
    }
    if raw.len() > 48
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid baseline name `{raw}` (use 1-48 ASCII letters, digits, `-`, or `_`)"
        ));
    }
    Ok((
        raw.to_owned(),
        session_dir.join("snapshots").join(format!("{raw}.json")),
    ))
}

/// Atomically persist a baseline snapshot of the current multi-bus session.
pub fn save_baseline_snapshot(
    session_dir: &Path,
    name: Option<&str>,
    session: &MixSessionReport,
) -> Result<(PathBuf, MixBaselineSnapshot), String> {
    let (label, path) = baseline_snapshot_path(session_dir, name)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let snapshot = MixBaselineSnapshot {
        schema: LISTEN_BASELINE_SCHEMA.into(),
        label,
        saved_epoch_ms: now_epoch_ms(),
        session: session.clone(),
    };
    write_json_atomic(&path, &snapshot)?;
    Ok((path, snapshot))
}

/// Load a saved baseline snapshot from `session_dir`, returning `Ok(None)` if
/// no baseline file exists yet.
pub fn load_baseline_snapshot(
    session_dir: &Path,
    name: Option<&str>,
) -> Result<Option<MixBaselineSnapshot>, String> {
    let (_, path) = baseline_snapshot_path(session_dir, name)?;
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let snapshot: MixBaselineSnapshot = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid baseline snapshot {}: {e}", path.display()))?;
    Ok(Some(snapshot))
}

/// Remove a saved baseline snapshot file, returning `true` if a file was removed.
pub fn remove_baseline_snapshot(session_dir: &Path, name: Option<&str>) -> Result<bool, String> {
    let (_, path) = baseline_snapshot_path(session_dir, name)?;
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    Ok(true)
}

fn safe_db_delta(after: f64, before: f64) -> f64 {
    if after <= FLOOR_DB + 1.0 || before <= FLOOR_DB + 1.0 {
        0.0
    } else {
        round2(after - before)
    }
}

fn finding_matches(a: &MixFinding, b: &MixFinding) -> bool {
    if a.category != b.category || a.band_index != b.band_index {
        return false;
    }
    let mut a_buses: Vec<String> = a.bus_names.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut b_buses: Vec<String> = b.bus_names.iter().map(|s| s.to_ascii_lowercase()).collect();
    a_buses.sort();
    b_buses.sort();
    if a_buses != b_buses {
        return false;
    }
    match (a.bar_start, a.bar_end, b.bar_start, b.bar_end) {
        (Some(a0), Some(a1), Some(b0), Some(b1)) => {
            let lo = a0.saturating_sub(2);
            let hi = a1.saturating_add(2);
            b0 <= hi && b1 >= lo
        }
        _ => true,
    }
}

/// Compute a structured Before -> After mix diff between a pinned baseline
/// snapshot and the current live multi-bus session.
pub fn compute_mix_diff(
    baseline: &MixBaselineSnapshot,
    current: &MixSessionReport,
    bar_window: Option<(u32, u32)>,
) -> MixDiffReport {
    let mut used_before = vec![false; baseline.session.buses.len()];
    let mut buses = Vec::new();
    let mut added_buses = Vec::new();

    for cur in &current.buses {
        let matched_idx = baseline
            .session
            .buses
            .iter()
            .enumerate()
            .find(|(idx, prev)| !used_before[*idx] && prev.bus_id == cur.bus_id)
            .or_else(|| {
                baseline
                    .session
                    .buses
                    .iter()
                    .enumerate()
                    .find(|(idx, prev)| {
                        !used_before[*idx]
                            && prev.role == cur.role
                            && prev.bus_name.eq_ignore_ascii_case(&cur.bus_name)
                    })
            })
            .map(|(idx, _)| idx);

        let Some(prev_idx) = matched_idx else {
            added_buses.push(cur.bus_name.clone());
            continue;
        };
        used_before[prev_idx] = true;
        let prev = &baseline.session.buses[prev_idx];

        let mut delta_bands_db = [0.0_f64; 10];
        let mut available_bands = [false; 10];
        for i in 0..10 {
            available_bands[i] = prev.available_bands[i] && cur.available_bands[i];
            if available_bands[i] {
                delta_bands_db[i] = safe_db_delta(cur.avg_bands_db[i], prev.avg_bands_db[i]);
            }
        }

        let prev_bars: BTreeMap<u32, &BarTelemetry> =
            prev.bars.iter().map(|br| (br.bar, br)).collect();
        let mut bar_diffs = Vec::new();
        for cur_br in &cur.bars {
            if let Some((lo, hi)) = bar_window {
                if cur_br.bar < lo || cur_br.bar > hi {
                    continue;
                }
            }
            if let Some(&prev_br) = prev_bars.get(&cur_br.bar) {
                let mut bar_band_deltas = [0.0_f64; 10];
                for i in 0..10 {
                    bar_band_deltas[i] = safe_db_delta(cur_br.bands_db[i], prev_br.bands_db[i]);
                }
                bar_diffs.push(BarMixDiff {
                    bar: cur_br.bar,
                    before_lufs: prev_br.lufs,
                    after_lufs: cur_br.lufs,
                    delta_lufs: safe_db_delta(cur_br.lufs, prev_br.lufs),
                    before_true_peak_db: prev_br.true_peak_db,
                    after_true_peak_db: cur_br.true_peak_db,
                    delta_true_peak_db: safe_db_delta(cur_br.true_peak_db, prev_br.true_peak_db),
                    before_correlation: prev_br.correlation,
                    after_correlation: cur_br.correlation,
                    delta_correlation: round3(cur_br.correlation - prev_br.correlation),
                    before_mono_loss_db: prev_br.mono_loss_db,
                    after_mono_loss_db: cur_br.mono_loss_db,
                    delta_mono_loss_db: round2(cur_br.mono_loss_db - prev_br.mono_loss_db),
                    delta_bands_db: bar_band_deltas,
                });
            }
        }

        buses.push(BusMixDiff {
            bus_id: cur.bus_id.clone(),
            bus_name: cur.bus_name.clone(),
            role: cur.role,
            before_lufs: prev.integrated_lufs,
            after_lufs: cur.integrated_lufs,
            delta_lufs: safe_db_delta(cur.integrated_lufs, prev.integrated_lufs),
            before_true_peak_db: prev.true_peak_db,
            after_true_peak_db: cur.true_peak_db,
            delta_true_peak_db: safe_db_delta(cur.true_peak_db, prev.true_peak_db),
            before_crest_db: prev.crest_db,
            after_crest_db: cur.crest_db,
            delta_crest_db: round2(cur.crest_db - prev.crest_db),
            before_correlation: prev.correlation,
            after_correlation: cur.correlation,
            delta_correlation: round3(cur.correlation - prev.correlation),
            before_mono_loss_db: prev.mono_loss_db,
            after_mono_loss_db: cur.mono_loss_db,
            delta_mono_loss_db: round2(cur.mono_loss_db - prev.mono_loss_db),
            before_bands_db: prev.avg_bands_db,
            after_bands_db: cur.avg_bands_db,
            delta_bands_db,
            available_bands,
            bars: bar_diffs,
        });
    }

    let mut removed_buses = Vec::new();
    for (idx, prev) in baseline.session.buses.iter().enumerate() {
        if !used_before[idx] {
            removed_buses.push(prev.bus_name.clone());
        }
    }

    let mut matched_prev_finding = vec![false; baseline.session.findings.len()];
    let mut persistent_findings = Vec::new();
    let mut new_findings = Vec::new();

    for cur_f in &current.findings {
        if let Some((idx, _)) = baseline
            .session
            .findings
            .iter()
            .enumerate()
            .find(|(idx, prev_f)| !matched_prev_finding[*idx] && finding_matches(prev_f, cur_f))
        {
            matched_prev_finding[idx] = true;
            persistent_findings.push(cur_f.clone());
        } else {
            new_findings.push(cur_f.clone());
        }
    }

    let mut resolved_findings = Vec::new();
    for (idx, prev_f) in baseline.session.findings.iter().enumerate() {
        if !matched_prev_finding[idx] {
            resolved_findings.push(prev_f.clone());
        }
    }

    MixDiffReport {
        schema: LISTEN_DIFF_SCHEMA.into(),
        baseline_label: baseline.label.clone(),
        baseline_epoch_ms: baseline.saved_epoch_ms,
        current_epoch_ms: current.updated_epoch_ms,
        buses,
        added_buses,
        removed_buses,
        resolved_findings,
        persistent_findings,
        new_findings,
    }
}

/// Format a Before -> After mix diff report as compact Markdown.
pub fn format_mix_diff_markdown(diff: &MixDiffReport, bar_window: Option<(u32, u32)>) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# MaaC Listen — Mix Diff (Baseline: `{}`)\n\n",
        diff.baseline_label
    ));

    if diff.buses.is_empty() {
        out.push_str("No overlapping buses found between baseline and current session.\n");
    } else {
        out.push_str("## Bus Deltas (Before -> After)\n");
        out.push_str("| Bus | Role | Int LUFS (Δ) | True Peak (Δ) | Crest (Δ) | Corr (Δ) | Mono Loss (Δ) |\n");
        out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: |\n");
        for b in &diff.buses {
            out.push_str(&format!(
                "| {} | {} | {:.1} ({:+.1} LU) | {:.2} ({:+.2} dB) | {:.1} ({:+.1} dB) | {:+.2} ({:+.2}) | {:.1} ({:+.1} dB) |\n",
                b.bus_name,
                b.role.label(),
                b.after_lufs,
                b.delta_lufs,
                b.after_true_peak_db,
                b.delta_true_peak_db,
                b.after_crest_db,
                b.delta_crest_db,
                b.after_correlation,
                b.delta_correlation,
                b.after_mono_loss_db,
                b.delta_mono_loss_db,
            ));
        }

        if let Some(master) = diff
            .buses
            .iter()
            .find(|b| b.role == BusRole::Master)
            .or_else(|| diff.buses.first())
        {
            out.push_str(&format!(
                "\n## 10-Octave Spectrum Delta ({})\n",
                master.bus_name
            ));
            out.push_str("| Band (Hz) | ");
            for lbl in BAND_LABELS {
                out.push_str(&format!("{lbl} | "));
            }
            out.push_str("\n| --- | ");
            for _ in BAND_LABELS {
                out.push_str("---: | ");
            }
            out.push_str("\n| Before dBFS | ");
            for i in 0..10 {
                if master.available_bands[i] && master.before_bands_db[i] > FLOOR_DB + 1.0 {
                    out.push_str(&format!("{:.1} | ", master.before_bands_db[i]));
                } else {
                    out.push_str("- | ");
                }
            }
            out.push_str("\n| After dBFS | ");
            for i in 0..10 {
                if master.available_bands[i] && master.after_bands_db[i] > FLOOR_DB + 1.0 {
                    out.push_str(&format!("{:.1} | ", master.after_bands_db[i]));
                } else {
                    out.push_str("- | ");
                }
            }
            out.push_str("\n| Delta dB | ");
            for i in 0..10 {
                if master.available_bands[i]
                    && master.before_bands_db[i] > FLOOR_DB + 1.0
                    && master.after_bands_db[i] > FLOOR_DB + 1.0
                {
                    out.push_str(&format!("{:+.1} | ", master.delta_bands_db[i]));
                } else {
                    out.push_str("- | ");
                }
            }
            out.push('\n');

            let bars: Vec<&BarMixDiff> = master
                .bars
                .iter()
                .filter(|br| {
                    bar_window
                        .map(|(lo, hi)| br.bar >= lo && br.bar <= hi)
                        .unwrap_or(true)
                })
                .collect();
            if !bars.is_empty() {
                out.push_str("\n## Bar-by-Bar Delta\n");
                out.push_str(
                    "| Bar | Δ LUFS | Δ True Peak | Δ Corr | Δ Mono | Δ 63Hz | Δ 250Hz | Δ 1kHz | Δ 4kHz |\n",
                );
                out.push_str("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
                for br in bars.iter().take(48) {
                    out.push_str(&format!(
                        "| {} | {:+.1} | {:+.2} | {:+.2} | {:+.1} | {:+.1} | {:+.1} | {:+.1} | {:+.1} |\n",
                        br.bar,
                        br.delta_lufs,
                        br.delta_true_peak_db,
                        br.delta_correlation,
                        br.delta_mono_loss_db,
                        br.delta_bands_db[1],
                        br.delta_bands_db[3],
                        br.delta_bands_db[5],
                        br.delta_bands_db[7],
                    ));
                }
            }
        }
    }

    if !diff.added_buses.is_empty() || !diff.removed_buses.is_empty() {
        out.push_str("\n## Bus Membership Changes\n");
        if !diff.added_buses.is_empty() {
            out.push_str(&format!("- Added: {}\n", diff.added_buses.join(", ")));
        }
        if !diff.removed_buses.is_empty() {
            out.push_str(&format!("- Removed: {}\n", diff.removed_buses.join(", ")));
        }
    }

    out.push_str(&format!(
        "\n## Findings Diff (Resolved: {}, New: {}, Persistent: {})\n",
        diff.resolved_findings.len(),
        diff.new_findings.len(),
        diff.persistent_findings.len()
    ));
    if !diff.resolved_findings.is_empty() {
        out.push_str("### Resolved\n");
        for f in &diff.resolved_findings {
            out.push_str(&format!(
                "- **[RESOLVED · {}]** {}\n",
                f.category.tag(),
                f.summary
            ));
        }
    }
    if !diff.new_findings.is_empty() {
        out.push_str("### New\n");
        for f in &diff.new_findings {
            out.push_str(&format!(
                "- **[NEW · {} · {}]** {} — *{}*\n",
                f.severity.label(),
                f.category.tag(),
                f.summary,
                f.suggestion
            ));
        }
    }
    if !diff.persistent_findings.is_empty() {
        out.push_str("### Persistent\n");
        for f in &diff.persistent_findings {
            out.push_str(&format!(
                "- **[{} · {}]** {} — *{}*\n",
                f.severity.label(),
                f.category.tag(),
                f.summary,
                f.suggestion
            ));
        }
    }
    if diff.resolved_findings.is_empty()
        && diff.new_findings.is_empty()
        && diff.persistent_findings.is_empty()
    {
        out.push_str("- No technical mixing issues in either baseline or current mix.\n");
    }

    out
}

// ---------------------------------------------------------------------------
// Compact AI Mixing Report & Prompt Formatting
// ---------------------------------------------------------------------------

/// Format the live multi-bus DAW telemetry into a crisp, token-efficient
/// Markdown report suitable for both humans and AI mixing agents.
pub fn format_mix_report_markdown(
    report: &MixSessionReport,
    bar_window: Option<(u32, u32)>,
) -> String {
    let mut out = String::new();
    out.push_str("# MaaC Listen — Live DAW Mix Telemetry\n\n");

    if report.buses.is_empty() {
        out.push_str("No active `MaaC Listen` plugin instances detected.\n");
        out.push_str("Insert `MaaC Listen` (CLAP/VST3) on your Master and/or instrument buses and play your DAW.\n");
        return out;
    }

    out.push_str("## Active Buses\n");
    out.push_str("| Bus | Role | Int LUFS | Short LUFS | True Peak | Crest | Corr | Mono Loss | Dominant Band |\n");
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for b in &report.buses {
        let dom = dominant_band_label(&b.avg_bands_db, &b.available_bands);
        out.push_str(&format!(
            "| {} | {} | {:.1} | {:.1} | {:.2} dBTP | {:.1} dB | {:+.2} | {:.1} dB | {} |\n",
            b.bus_name,
            b.role.label(),
            b.integrated_lufs,
            b.short_term_lufs,
            b.true_peak_db,
            b.crest_db,
            b.correlation,
            b.mono_loss_db,
            dom
        ));
    }

    if let Some(master) = report
        .buses
        .iter()
        .find(|b| b.role == BusRole::Master)
        .or_else(|| report.buses.first())
    {
        out.push_str(&format!(
            "\n## 10-Octave Spectrum ({}, {:.1} BPM, {} Hz, {:.1}s measured)\n",
            master.bus_name, master.host_bpm, master.sample_rate, master.seconds_measured
        ));
        out.push_str("| Band (Hz) | ");
        for lbl in BAND_LABELS {
            out.push_str(&format!("{lbl} | "));
        }
        out.push_str("\n| --- | ");
        for _ in BAND_LABELS {
            out.push_str("---: | ");
        }
        out.push_str("\n| Avg dBFS | ");
        for (i, &v) in master.avg_bands_db.iter().enumerate() {
            if master.available_bands[i] && v > FLOOR_DB + 1.0 {
                out.push_str(&format!("{v:.1} | "));
            } else {
                out.push_str("- | ");
            }
        }
        if let Some(delta) = &report.reference_delta {
            out.push_str(&format!("\n| vs {} | ", delta.reference_name));
            for &d in &delta.band_deltas_db {
                out.push_str(&format!("{d:+.1} | "));
            }
        }
        out.push('\n');

        if let Some(delta) = &report.reference_delta {
            out.push_str(&format!(
                "\n**Reference Comparison (`{}`):** Loudness `{:+.1} LU`, Crest `{:+.1} dB`, Correlation `{:+.2}`.\n",
                delta.reference_name, delta.lufs_delta, delta.crest_delta_db, delta.correlation_delta
            ));
        }

        // Bar summary (filtered if requested).
        let bars: Vec<&BarTelemetry> = master
            .bars
            .iter()
            .filter(|br| {
                bar_window
                    .map(|(lo, hi)| br.bar >= lo && br.bar <= hi)
                    .unwrap_or(true)
            })
            .collect();
        if !bars.is_empty() {
            out.push_str("\n## Bar-by-Bar Master Summary\n");
            out.push_str(
                "| Bar | LUFS | True Peak | Corr | Mono Loss | 63Hz | 250Hz | 1kHz | 4kHz |\n",
            );
            out.push_str("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
            for br in bars.iter().take(48) {
                out.push_str(&format!(
                    "| {} | {:.1} | {:.2} | {:+.2} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |\n",
                    br.bar,
                    br.lufs,
                    br.true_peak_db,
                    br.correlation,
                    br.mono_loss_db,
                    br.bands_db[1],
                    br.bands_db[3],
                    br.bands_db[5],
                    br.bands_db[7]
                ));
            }
        }
    }

    out.push_str("\n## Automated Findings\n");
    if report.findings.is_empty() {
        out.push_str("- No technical mixing issues detected within profile thresholds.\n");
    } else {
        for f in &report.findings {
            let loc = match (f.bar_start, f.bar_end) {
                (Some(s), Some(e)) if s == e => format!(" [Bar {s}]"),
                (Some(s), Some(e)) => format!(" [Bar {s}-{e}]"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "- **[{} · {}]{loc}** {} — *{}*\n",
                f.severity.label(),
                f.category.tag(),
                f.summary,
                f.suggestion
            ));
        }
    }
    out
}

/// Build a focused mixing-engineer prompt combining live DAW telemetry and the
/// user's question for local AI CLI agents (`claude`, `codex`, `gemini`, `agy`).
pub fn build_mix_advisor_prompt(report: &MixSessionReport, user_prompt: &str) -> String {
    build_mix_advisor_prompt_with_diff(report, None, user_prompt)
}

/// Same as [`build_mix_advisor_prompt`], optionally appending a Before -> After
/// baseline mix diff when a pinned baseline snapshot is active.
pub fn build_mix_advisor_prompt_with_diff(
    report: &MixSessionReport,
    diff: Option<&MixDiffReport>,
    user_prompt: &str,
) -> String {
    let md = format_mix_report_markdown(report, None);
    let diff_block = match diff {
        Some(d) => format!("\n\n{}", format_mix_diff_markdown(d, None)),
        None => String::new(),
    };
    format!(
        "You are an experienced mixing & mastering engineer reading live real-time DAW audio telemetry captured by `MaaC Listen`.\n\
         Give concise, actionable, bar-specific mixing advice with exact frequencies (Hz), gain changes (dB), Q/slope, compression/sidechain settings, or stereo adjustments.\n\
         Base every recommendation strictly on the measured data below — do not invent problems not supported by the numbers.\n\n\
         {md}{diff_block}\n\n\
         ## Producer's Question\n\
         {user_prompt}\n"
    )
}

pub fn dominant_band_label(bands_db: &[f64; 10], available: &[bool; 10]) -> String {
    let mut best: Option<(usize, f64)> = None;
    for i in 0..10 {
        if !available[i] || bands_db[i] <= FLOOR_DB + 1.0 {
            continue;
        }
        if best.map(|(_, v)| bands_db[i] > v).unwrap_or(true) {
            best = Some((i, bands_db[i]));
        }
    }
    match best {
        Some((idx, val)) => format!("{} Hz ({val:.1} dB)", BAND_LABELS[idx]),
        None => "-".into(),
    }
}

pub fn mean_center_bands(bands: [f64; 10]) -> [f64; 10] {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for &v in &bands {
        if v > FLOOR_DB + 1.0 {
            sum += v;
            count += 1;
        }
    }
    if count == 0 {
        return [0.0; 10];
    }
    let mean = sum / count as f64;
    bands.map(|v| {
        if v > FLOOR_DB + 1.0 {
            round2(v - mean)
        } else {
            0.0
        }
    })
}

pub fn db_power(power: f64) -> f64 {
    if power <= 1e-12 {
        FLOOR_DB
    } else {
        (10.0 * power.log10()).max(FLOOR_DB)
    }
}

pub fn db_amp(amp: f64) -> f64 {
    if amp <= 1e-6 {
        FLOOR_DB
    } else {
        (20.0 * amp.log10()).max(FLOOR_DB)
    }
}

pub fn loudness_db(k_energy: f64) -> f64 {
    if k_energy <= 1e-12 {
        FLOOR_DB
    } else {
        (-0.691 + 10.0 * k_energy.log10()).max(FLOOR_DB)
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_block(freq: f64, amp: f32, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                (2.0 * PI * freq * t).sin() as f32 * amp
            })
            .collect()
    }

    #[test]
    fn calibrates_1khz_stereo_sine_lufs_and_octave_selectivity() {
        // ITU-R BS.1770 reference check: a 997 Hz stereo sine at 0 dBFS peak (amp=1.0)
        // has mean square 0.5 per channel -> sum = 1.0 -> ~ -0.69 LUFS (+ ~0.0 dB K-wt at 1 kHz).
        // At amp = 0.25 (-12.04 dBFS peak, -15.05 dBFS RMS), stereo K-sum ~= -12.7 LUFS.
        let rate = 48_000u32;
        let n = rate as usize * 2;
        let s = sine_block(1000.0, 0.25, rate, n);

        let mut meter = StreamingMixMeter::new(rate);
        meter.push_block(&s, &s, true, 0.0, 120.0, 4, 4);
        meter.flush_tail();
        let snap = meter.snapshot("master", "Master", BusRole::Master, false, None);

        // Expect integrated LUFS around -12.7 LUFS (±0.6 LU).
        assert!(
            (snap.integrated_lufs - (-12.7)).abs() < 0.8,
            "unexpected 1kHz LUFS: {}",
            snap.integrated_lufs
        );
        // 1 kHz is band index 5; must strongly dominate 63 Hz (index 1) and 8 kHz (index 8).
        assert!(
            snap.avg_bands_db[5] > snap.avg_bands_db[1] + 15.0,
            "1kHz band should dominate 63Hz: {:?}",
            snap.avg_bands_db
        );
        assert!(
            snap.avg_bands_db[5] > snap.avg_bands_db[8] + 15.0,
            "1kHz band should dominate 8kHz: {:?}",
            snap.avg_bands_db
        );
        // Identical L/R -> correlation +1.0, balance 0.0, mono loss 0.0.
        assert!((snap.correlation - 1.0).abs() < 0.01);
        assert!(snap.lr_balance_db.abs() < 0.1);
        assert!(snap.mono_loss_db.abs() < 0.1);
        // 2 seconds at 120 BPM = 4 beats = 1 full bar.
        assert_eq!(snap.bars.len(), 1);
        assert_eq!(snap.bars[0].bar, 1);
    }

    #[test]
    fn detects_out_of_phase_mono_loss_and_cross_bus_kick_bass_clash() {
        let rate = 44_100u32;
        let n = rate as usize * 2;

        // Kick & Bass both heavy at 63 Hz across Bar 1!
        let kick_l = sine_block(63.0, 0.40, rate, n);
        let bass_l = sine_block(65.0, 0.35, rate, n);
        // Pad is inverted right channel -> severe phase/mono cancellation.
        let pad_l = sine_block(500.0, 0.25, rate, n);
        let pad_r: Vec<f32> = pad_l.iter().map(|v| -*v).collect();

        let mut m_kick = StreamingMixMeter::new(rate);
        m_kick.push_block(&kick_l, &kick_l, true, 0.0, 120.0, 4, 4);
        m_kick.flush_tail();
        let snap_kick = m_kick.snapshot("kick", "Kick", BusRole::Bus, false, None);

        let mut m_bass = StreamingMixMeter::new(rate);
        m_bass.push_block(&bass_l, &bass_l, true, 0.0, 120.0, 4, 4);
        m_bass.flush_tail();
        let snap_bass = m_bass.snapshot("bass", "Bass", BusRole::Bus, false, None);

        let mut m_pad = StreamingMixMeter::new(rate);
        m_pad.push_block(&pad_l, &pad_r, true, 0.0, 120.0, 4, 4);
        m_pad.flush_tail();
        let snap_pad = m_pad.snapshot("pad", "Pad", BusRole::Bus, false, None);

        assert!(
            snap_pad.correlation < -0.9,
            "inverted stereo should have negative correlation: {}",
            snap_pad.correlation
        );

        let session = compute_mix_session(vec![snap_kick, snap_bass, snap_pad]);
        assert!(
            session.findings.iter().any(|f| {
                f.category == FindingCategory::Masking
                    && f.band_index == Some(1)
                    && f.bus_names.contains(&"Kick".to_string())
                    && f.bus_names.contains(&"Bass".to_string())
            }),
            "expected 63 Hz Kick/Bass masking finding, got: {:?}",
            session.findings
        );
        assert!(
            session.findings.iter().any(|f| {
                f.category == FindingCategory::Mono && f.bus_names.contains(&"Pad".to_string())
            }),
            "expected Pad mono/phase finding, got: {:?}",
            session.findings
        );
    }

    #[test]
    fn analyzes_reference_wav_and_merges_atomic_session_hub() {
        let dir = std::env::temp_dir().join("maac_listen_unit_test_hub");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Write a tiny valid 16-bit stereo 48 kHz WAV containing a 1 kHz tone.
        let wav_path = dir.join("ref_tone.wav");
        let rate = 48_000u32;
        let frames = 48_000usize; // 1 second
        let data_bytes = (frames * 4) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let s = ((2.0 * PI * 1000.0 * i as f64 / f64::from(rate)).sin() * 16000.0) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
            wav.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(&wav_path, &wav).unwrap();

        let ref_prof = analyze_reference_wav(&wav_path).expect("analyze ref wav");
        assert_eq!(ref_prof.name, "ref_tone");
        assert!(ref_prof.target_lufs > -20.0 && ref_prof.target_lufs < -3.0);

        let mut master = StreamingMixMeter::new(rate);
        let sig = sine_block(250.0, 0.3, rate, frames);
        master.push_block(&sig, &sig, true, 0.0, 120.0, 4, 4);
        master.flush_tail();
        let snap = master.snapshot("master", "Master", BusRole::Master, false, Some(ref_prof));

        let merged = publish_and_merge_session(&dir, &snap).expect("publish session");
        assert_eq!(merged.buses.len(), 1);
        assert!(merged.reference_delta.is_some());
        let read_back = read_session_report(&dir).expect("read merged session");
        assert_eq!(read_back.buses.len(), 1);
        let md = format_mix_report_markdown(&read_back, None);
        assert!(md.contains("ref_tone"));
        assert!(md.contains("Master"));

        remove_bus_snapshot(&dir, "master");
        let after = load_live_session_from_dir(&dir, BUS_STALE_MS).unwrap();
        assert!(after.buses.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tracks_baseline_snapshots_and_computes_before_after_mix_diff() {
        let dir = std::env::temp_dir().join("maac_listen_baseline_diff_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let rate = 44_100u32;
        let n = rate as usize * 2;

        // BEFORE: Kick + Bass both heavy at 63 Hz -> masking finding.
        let kick_l = sine_block(63.0, 0.40, rate, n);
        let bass_before = sine_block(65.0, 0.35, rate, n);
        let mut m_kick = StreamingMixMeter::new(rate);
        m_kick.push_block(&kick_l, &kick_l, true, 0.0, 120.0, 4, 4);
        m_kick.flush_tail();
        let snap_kick = m_kick.snapshot("kick", "Kick", BusRole::Bus, false, None);

        let mut m_bass_before = StreamingMixMeter::new(rate);
        m_bass_before.push_block(&bass_before, &bass_before, true, 0.0, 120.0, 4, 4);
        m_bass_before.flush_tail();
        let snap_bass_before = m_bass_before.snapshot("bass", "Bass", BusRole::Bus, false, None);

        let before_session = compute_mix_session(vec![snap_kick.clone(), snap_bass_before]);
        assert!(
            before_session
                .findings
                .iter()
                .any(|f| f.category == FindingCategory::Masking && f.band_index == Some(1)),
            "expected baseline 63Hz masking clash"
        );

        let (saved_path, baseline) =
            save_baseline_snapshot(&dir, None, &before_session).expect("save default baseline");
        assert!(saved_path.ends_with("baseline.json"));
        let loaded = load_baseline_snapshot(&dir, None)
            .expect("load baseline")
            .expect("baseline exists");
        assert_eq!(loaded.label, "default");
        assert_eq!(loaded.session.buses.len(), 2);

        // Named snapshot validation rejects traversal.
        assert!(baseline_snapshot_path(&dir, Some("../evil")).is_err());
        let (named_path, _) = save_baseline_snapshot(&dir, Some("pre-eq"), &before_session)
            .expect("save named baseline");
        assert!(named_path.ends_with("snapshots/pre-eq.json"));

        // AFTER: Bass carved at 63 Hz and moved up to 250 Hz, while a new inverted Pad causes mono clash.
        let bass_after = sine_block(250.0, 0.25, rate, n);
        let mut m_bass_after = StreamingMixMeter::new(rate);
        m_bass_after.push_block(&bass_after, &bass_after, true, 0.0, 120.0, 4, 4);
        m_bass_after.flush_tail();
        let snap_bass_after = m_bass_after.snapshot("bass", "Bass", BusRole::Bus, false, None);

        let pad_l = sine_block(500.0, 0.25, rate, n);
        let pad_r: Vec<f32> = pad_l.iter().map(|v| -*v).collect();
        let mut m_pad = StreamingMixMeter::new(rate);
        m_pad.push_block(&pad_l, &pad_r, true, 0.0, 120.0, 4, 4);
        m_pad.flush_tail();
        let snap_pad = m_pad.snapshot("pad", "Pad", BusRole::Bus, false, None);

        let after_session = compute_mix_session(vec![snap_kick, snap_bass_after, snap_pad]);
        let diff = compute_mix_diff(&baseline, &after_session, None);

        assert_eq!(diff.buses.len(), 2);
        assert_eq!(diff.added_buses, vec!["Pad".to_string()]);
        assert!(diff.removed_buses.is_empty());

        // 63 Hz masking clash should be resolved, and Pad mono clash should appear as new.
        assert!(
            diff.resolved_findings
                .iter()
                .any(|f| f.category == FindingCategory::Masking && f.band_index == Some(1)),
            "expected resolved 63Hz masking clash, got: {:?}",
            diff.resolved_findings
        );
        assert!(
            diff.new_findings
                .iter()
                .any(|f| f.category == FindingCategory::Mono),
            "expected new Pad mono finding, got: {:?}",
            diff.new_findings
        );

        let bass_diff = diff
            .buses
            .iter()
            .find(|b| b.bus_name == "Bass")
            .expect("bass diff");
        assert!(
            bass_diff.delta_bands_db[1] < -10.0,
            "Bass 63Hz should drop dramatically: {}",
            bass_diff.delta_bands_db[1]
        );
        assert!(
            bass_diff.delta_bands_db[3] > 10.0,
            "Bass 250Hz should rise: {}",
            bass_diff.delta_bands_db[3]
        );
        assert_eq!(bass_diff.bars.len(), 1);

        let md = format_mix_diff_markdown(&diff, None);
        assert!(md.contains("Mix Diff (Baseline: `default`)"));
        assert!(md.contains("RESOLVED · MASK"));
        assert!(md.contains("NEW ·"));

        assert!(remove_baseline_snapshot(&dir, None).unwrap());
        assert!(!remove_baseline_snapshot(&dir, None).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_json_atomic_concurrent_writes_stay_valid_and_avoid_json_temp_files() {
        use std::sync::{
            atomic::{AtomicBool, Ordering as AtomicOrdering},
            Arc,
        };

        let dir = std::env::temp_dir().join(format!(
            "maac_listen_atomic_concurrent_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("buses")).unwrap();

        let rate = 48_000u32;
        let n = rate as usize / 2;
        let tone = sine_block(63.0, 0.35, rate, n);
        let mut meter = StreamingMixMeter::new(rate);
        meter.push_block(&tone, &tone, true, 0.0, 120.0, 4, 4);
        meter.flush_tail();
        let template_snap = meter.snapshot("kick-shared", "Kick", BusRole::Bus, false, None);

        let done = Arc::new(AtomicBool::new(false));
        let reader_dir = dir.clone();
        let reader_done = Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            while !reader_done.load(AtomicOrdering::Relaxed) {
                if let Ok(entries) = fs::read_dir(reader_dir.join("buses")) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        assert!(
                            !(name.contains(".tmp") && name.ends_with(".json")),
                            "in-flight temp file must never end with .json: {name}"
                        );
                    }
                }
                let report = load_live_session_from_dir(&reader_dir, BUS_STALE_MS)
                    .expect("load live session");
                let mut seen = std::collections::HashSet::new();
                for bus in &report.buses {
                    assert!(
                        seen.insert(bus.bus_id.clone()),
                        "duplicate bus_id in loaded session: {}",
                        bus.bus_id
                    );
                }
                assert!(
                    !report
                        .findings
                        .iter()
                        .any(|f| f.category == FindingCategory::Masking),
                    "single bus must never self-clash during concurrent atomic writes: {:?}",
                    report.findings
                );
            }
        });

        let mut writers = Vec::new();
        for t in 0..6u64 {
            let w_dir = dir.clone();
            let mut snap = template_snap.clone();
            writers.push(std::thread::spawn(move || {
                for iter in 0..35u64 {
                    snap.updated_epoch_ms = now_epoch_ms();
                    snap.frames_measured = (t * 1000 + iter + 1) * 512;
                    publish_and_merge_session(&w_dir, &snap)
                        .expect("concurrent publish_and_merge_session should succeed");
                }
            }));
        }
        for w in writers {
            w.join().unwrap();
        }
        done.store(true, AtomicOrdering::Relaxed);
        reader.join().unwrap();

        // Merged mix-session.json must be valid JSON after heavy concurrent writes.
        let final_report = read_session_report(&dir).expect("valid merged mix-session.json");
        assert_eq!(final_report.buses.len(), 1);
        assert_eq!(final_report.buses[0].bus_id, "kick-shared");

        // Defense-in-depth: two distinct .json files containing the same bus_id
        // must deduplicate to the newest updated_epoch_ms with zero self-clashes.
        let mut older = template_snap.clone();
        older.updated_epoch_ms = now_epoch_ms().saturating_sub(2_000);
        older.bus_name = "OldKick".into();
        let mut newer = template_snap;
        newer.updated_epoch_ms = now_epoch_ms();
        newer.bus_name = "NewKick".into();
        write_json_atomic(&dir.join("buses").join("dup_a.json"), &older).unwrap();
        write_json_atomic(&dir.join("buses").join("dup_b.json"), &newer).unwrap();
        let deduped = load_live_session_from_dir(&dir, BUS_STALE_MS).unwrap();
        assert_eq!(deduped.buses.len(), 1);
        assert_eq!(deduped.buses[0].bus_name, "NewKick");
        assert!(deduped
            .findings
            .iter()
            .all(|f| f.category != FindingCategory::Masking));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_live_session_unlinks_stale_bus_files() {
        let dir =
            std::env::temp_dir().join(format!("maac_listen_stale_cleanup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("buses")).unwrap();

        let now = now_epoch_ms();
        let fresh = BusTelemetrySnapshot {
            bus_id: "fresh-master".into(),
            bus_name: "Master".into(),
            role: BusRole::Master,
            updated_epoch_ms: now,
            ..BusTelemetrySnapshot::default()
        };
        let stale = BusTelemetrySnapshot {
            bus_id: "crashed-bass".into(),
            bus_name: "Bass".into(),
            role: BusRole::Bus,
            updated_epoch_ms: now.saturating_sub(BUS_STALE_MS + 5_000),
            ..BusTelemetrySnapshot::default()
        };

        let fresh_path = dir.join("buses").join("fresh-master.json");
        let stale_path = dir.join("buses").join("crashed-bass.json");
        write_json_atomic(&fresh_path, &fresh).unwrap();
        write_json_atomic(&stale_path, &stale).unwrap();
        assert!(fresh_path.is_file());
        assert!(stale_path.is_file());

        let report = load_live_session_from_dir(&dir, BUS_STALE_MS).unwrap();
        assert_eq!(report.buses.len(), 1);
        assert_eq!(report.buses[0].bus_id, "fresh-master");
        assert!(fresh_path.is_file(), "fresh bus file must remain");
        assert!(!stale_path.exists(), "stale bus file must be unlinked");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_meter_resets_same_bar_on_stop_play_and_short_backward_loop() {
        let rate = 48_000u32;
        let half_sec = rate as usize / 2; // 1.0 beat at 120 BPM
        let quarter_sec = rate as usize / 4; // 0.5 beat at 120 BPM (< 0.75 beat threshold!)

        // 1. Stop -> Play starting mid-bar on the SAME Bar 1 must reset stale pre-EQ bar data.
        let mut meter = StreamingMixMeter::new(rate);
        let pre_eq_63hz = sine_block(63.0, 0.50, rate, half_sec);
        let silence = vec![0.0f32; 512];
        let post_eq_1khz = sine_block(1000.0, 0.30, rate, half_sec);

        // Play beats 0.0..1.0 (Bar 1) with heavy 63 Hz.
        meter.push_block(&pre_eq_63hz, &pre_eq_63hz, true, 0.0, 120.0, 4, 4);
        let before = meter.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(before.bars.len(), 1);
        assert!(
            before.bars[0].bands_db[1] > before.bars[0].bands_db[5] + 15.0,
            "pre-EQ bar should be dominated by 63 Hz: {:?}",
            before.bars[0].bands_db
        );

        // Stop transport, then start playing again mid-bar inside Bar 1 (beat 1.5, bar_frac = 0.375).
        meter.push_block(&silence, &silence, false, 1.0, 120.0, 4, 4);
        meter.push_block(&post_eq_1khz, &post_eq_1khz, true, 1.5, 120.0, 4, 4);
        let after_stop_play = meter.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(after_stop_play.bars.len(), 1);
        assert_eq!(
            after_stop_play.bars[0].frames, half_sec as u64,
            "Stop->Play on same bar must reset bar frame counter cleanly"
        );
        assert!(
            after_stop_play.bars[0].bands_db[5] > after_stop_play.bars[0].bands_db[1] + 15.0,
            "Stop->Play on same bar must discard stale 63 Hz energy: {:?}",
            after_stop_play.bars[0].bands_db
        );

        // 2. Short backward loop (< 0.75 beats, e.g. 0.5-beat loop beat 1.0..1.5 -> 1.0) must reset Bar 1.
        let mut loop_meter = StreamingMixMeter::new(rate);
        let loop_63hz = sine_block(63.0, 0.50, rate, quarter_sec);
        let loop_1khz = sine_block(1000.0, 0.30, rate, quarter_sec);

        loop_meter.push_block(&loop_63hz, &loop_63hz, true, 1.0, 120.0, 4, 4);
        let first_pass = loop_meter.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(first_pass.bars[0].frames, quarter_sec as u64);
        assert!(
            first_pass.bars[0].bands_db[1] > first_pass.bars[0].bands_db[5] + 15.0,
            "first loop pass should be dominated by 63 Hz"
        );

        // Jump backward by 0.5 beats (1.5 -> 1.0, strictly < 0.75 beats).
        loop_meter.push_block(&loop_1khz, &loop_1khz, true, 1.0, 120.0, 4, 4);
        let second_pass = loop_meter.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(
            second_pass.bars[0].frames, quarter_sec as u64,
            "short backward loop (<0.75q) must reset bar frame counter cleanly"
        );
        assert!(
            second_pass.bars[0].bands_db[5] > second_pass.bars[0].bands_db[1] + 12.0,
            "short backward loop (<0.75q) must reset bar telemetry: {:?}",
            second_pass.bars[0].bands_db
        );
    }

    #[test]
    fn doubled_ring_true_peak_matches_reference_modulo_interpolator() {
        struct RefTruePeak {
            history: [[f64; 2]; 12],
            pos: usize,
        }
        impl RefTruePeak {
            fn push(&mut self, frame: [f64; 2]) -> f64 {
                self.history[self.pos] = frame;
                let mut max_tp = 0.0_f64;
                for p in 0..4 {
                    let mut sum_l = 0.0_f64;
                    let mut sum_r = 0.0_f64;
                    for (k, taps) in TRUE_PEAK_TAPS.iter().enumerate() {
                        let h = self.history[(self.pos + 12 - k) % 12];
                        let t = taps[p];
                        sum_l += t * h[0];
                        sum_r += t * h[1];
                    }
                    max_tp = max_tp.max(sum_l.abs()).max(sum_r.abs());
                }
                self.pos = (self.pos + 1) % 12;
                max_tp
            }
        }

        let mut fast = TruePeakInterpolator::default();
        let mut reference = RefTruePeak {
            history: [[0.0; 2]; 12],
            pos: 0,
        };

        for i in 0..1024usize {
            // Mix impulses, Nyquist/4 inter-sample peaks, and asymmetric stereo chirps.
            let l = if i == 17 {
                0.98
            } else {
                (PI * 0.25 + PI * 0.5 * i as f64).sin() * 0.85
            };
            let r = (2.0 * PI * (0.01 + 0.0002 * i as f64) * i as f64).cos() * 0.72;
            let got = fast.push([l, r]);
            let exp = reference.push([l, r]);
            assert_eq!(
                got.to_bits(),
                exp.to_bits(),
                "true-peak mismatch at sample {i}: got={got} exp={exp}"
            );
        }

        fast.reset();
        assert_eq!(fast.push([0.0, 0.0]), 0.0);
    }

    #[test]
    fn chunked_accumulation_matches_sample_by_sample_and_caches_lufs_lra() {
        let rate = 48_000u32;
        let total_frames = rate as usize * 6; // 6 s = 3 bars at 120 BPM (4/4)
        let bpm = 120.0;
        let bps = bpm / (60.0 * f64::from(rate));

        // Build a 6-second dynamic stereo signal: loud 3 s (-10 dB) + quiet 3 s (-22 dB).
        let mut left = Vec::with_capacity(total_frames);
        let mut right = Vec::with_capacity(total_frames);
        for i in 0..total_frames {
            let amp = if i < total_frames / 2 { 0.35 } else { 0.09 };
            let t = i as f64 / f64::from(rate);
            left.push((2.0 * PI * 440.0 * t).sin() as f32 * amp);
            right.push((2.0 * PI * 440.0 * t + 0.25).sin() as f32 * amp * 0.9);
        }

        let mut chunked = StreamingMixMeter::new(rate);
        let chunk_sizes = [64usize, 513, 1024, 2048, 333, 4096];
        let mut pos = 0usize;
        let mut ci = 0usize;
        while pos < total_frames {
            let len = chunk_sizes[ci % chunk_sizes.len()].min(total_frames - pos);
            chunked.push_block(
                &left[pos..pos + len],
                &right[pos..pos + len],
                true,
                pos as f64 * bps,
                bpm,
                4,
                4,
            );
            pos += len;
            ci += 1;
        }
        chunked.flush_tail();

        let mut sample_by_sample = StreamingMixMeter::new(rate);
        for i in 0..total_frames {
            sample_by_sample.push_block(
                &left[i..i + 1],
                &right[i..i + 1],
                true,
                i as f64 * bps,
                bpm,
                4,
                4,
            );
        }
        sample_by_sample.flush_tail();

        let snap_a = chunked.snapshot("m", "Master", BusRole::Master, false, None);
        let snap_b = sample_by_sample.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(snap_a.frames_measured, snap_b.frames_measured);
        assert!((snap_a.integrated_lufs - snap_b.integrated_lufs).abs() <= 0.01);
        assert!((snap_a.momentary_lufs - snap_b.momentary_lufs).abs() <= 0.01);
        assert!((snap_a.short_term_lufs - snap_b.short_term_lufs).abs() <= 0.01);
        assert!((snap_a.loudness_range_lu - snap_b.loudness_range_lu).abs() <= 0.01);
        assert!((snap_a.true_peak_db - snap_b.true_peak_db).abs() <= 0.01);
        assert!((snap_a.correlation - snap_b.correlation).abs() <= 0.002);
        assert!((snap_a.lr_balance_db - snap_b.lr_balance_db).abs() <= 0.01);
        assert!((snap_a.mono_loss_db - snap_b.mono_loss_db).abs() <= 0.01);
        assert_eq!(snap_a.bars.len(), 3);
        assert_eq!(snap_a.bars.len(), snap_b.bars.len());
        for (ba, bb) in snap_a.bars.iter().zip(&snap_b.bars) {
            assert_eq!(ba.bar, bb.bar);
            // `pos * bps + idx * bps` vs `(pos + idx) * bps` can differ by at most 1 ULP at exact bar boundary.
            assert!(
                ba.frames.abs_diff(bb.frames) <= 1,
                "bar {} frame mismatch: chunked={} sample_by_sample={}",
                ba.bar,
                ba.frames,
                bb.frames
            );
            assert!((ba.lufs - bb.lufs).abs() <= 0.01);
            assert!((ba.true_peak_db - bb.true_peak_db).abs() <= 0.01);
        }
        // Comparing single large push vs 1-sample pushes on identical integer-aligned beat boundaries:
        let mut single_block = StreamingMixMeter::new(rate);
        single_block.push_block(&left, &right, true, 0.0, bpm, 4, 4);
        single_block.flush_tail();
        let snap_single = single_block.snapshot("m", "Master", BusRole::Master, false, None);
        for (bs, bb) in snap_single.bars.iter().zip(&snap_b.bars) {
            assert_eq!(bs.bar, bb.bar);
            assert_eq!(bs.frames, bb.frames);
            assert_eq!(bs.lufs, bb.lufs);
            assert_eq!(bs.true_peak_db, bb.true_peak_db);
        }
        // Repeated cached snapshot calls return identical values.
        let snap_a2 = chunked.snapshot("m", "Master", BusRole::Master, false, None);
        assert_eq!(snap_a.integrated_lufs, snap_a2.integrated_lufs);
        assert_eq!(snap_a.loudness_range_lu, snap_a2.loudness_range_lu);
        assert!(
            snap_a.loudness_range_lu > 5.0,
            "expected substantial LRA between loud/quiet sections: {}",
            snap_a.loudness_range_lu
        );

        // `with_bar_tracking(false)` skips bar tracking while keeping loudness/bands identical.
        let mut no_bars = StreamingMixMeter::new(rate).with_bar_tracking(false);
        no_bars.push_block(&left, &right, true, 0.0, bpm, 4, 4);
        no_bars.flush_tail();
        let snap_nb = no_bars.snapshot("m", "Master", BusRole::Master, false, None);
        assert!(snap_nb.bars.is_empty());
        assert!((snap_nb.integrated_lufs - snap_a.integrated_lufs).abs() <= 0.01);
        assert!((snap_nb.loudness_range_lu - snap_a.loudness_range_lu).abs() <= 0.01);

        // Verify linear-energy `bs1770_integrated` matches log10 gating exactly.
        let energies = vec![1e-5, 1e-4, 5e-4, 1e-3, 2e-3, 5e-3, 1e-2];
        let fast_int = bs1770_integrated(&energies, &EnergyAccum::default());
        let abs_mean = energies.iter().sum::<f64>() / energies.len() as f64;
        let rel_lufs = loudness_db(abs_mean) - 10.0;
        let gated: Vec<f64> = energies
            .iter()
            .copied()
            .filter(|&e| loudness_db(e) > rel_lufs)
            .collect();
        let ref_int = loudness_db(gated.iter().sum::<f64>() / gated.len() as f64);
        assert!((fast_int - ref_int).abs() < 1e-12);

        // Verify `LraHistogram` matches sorted percentiles within <= 0.1 LU and applies -20 LU gate.
        let mut hist = LraHistogram::default();
        let mut samples_above_gate = Vec::new();
        for i in 0..100 {
            let lufs = -24.0 + (i as f64) * 0.1; // -24.0 .. -14.1 LUFS (all within 20 LU of mean)
            let energy = 10.0_f64.powf((lufs + 0.691) / 10.0);
            hist.push(energy, lufs);
            samples_above_gate.push(lufs);
        }
        let ref_lra = compute_lra(&samples_above_gate);
        let hist_lra = hist.compute_lra_lu();
        assert!(
            (hist_lra - ref_lra).abs() <= 0.15,
            "histogram LRA {hist_lra} diverged from sorted reference {ref_lra}"
        );
        // Adding very quiet (-55 LUFS) tails must be gated out by the -20 LU relative gate!
        for _ in 0..25 {
            let tail_lufs = -55.0;
            let tail_energy = 10.0_f64.powf((tail_lufs + 0.691) / 10.0);
            hist.push(tail_energy, tail_lufs);
        }
        let gated_lra = hist.compute_lra_lu();
        assert!(
            (gated_lra - hist_lra).abs() <= 0.2,
            "EBU Tech 3342 -20 LU gate should ignore -55 LUFS tails: before={hist_lra} after={gated_lra}"
        );
    }

    #[test]
    fn compute_lra_applies_ebu_tech_3342_minus_20_lu_relative_gate() {
        // Quiet intro/outro blocks at -55 LUFS are above the -70 LUFS absolute gate,
        // but must be excluded by EBU Tech 3342's -20 LU relative gate when the main
        // program sits at -14..-10 LUFS.
        let mut blocks = Vec::new();
        blocks.extend(std::iter::repeat_n(-55.0_f64, 12));
        blocks.extend(std::iter::repeat_n(-14.0_f64, 10));
        blocks.extend(std::iter::repeat_n(-10.0_f64, 10));
        blocks.extend(std::iter::repeat_n(-55.0_f64, 12));
        // Also include blocks below absolute gate (-70 LUFS) and NaN.
        blocks.push(-75.0);
        blocks.push(f64::NAN);

        let lra = compute_lra(&blocks);
        assert!(
            (lra - 4.0).abs() < 0.2,
            "expected EBU Tech 3342 relative-gated LRA near 4.0 LU (ignoring -55 LUFS intro/outro), got {lra:.2}"
        );

        // Constant program loudness has 0.0 LU range.
        let steady = vec![-14.0_f64; 16];
        assert_eq!(compute_lra(&steady), 0.0);
    }

    #[test]
    fn ipc_cache_skips_unchanged_peers_and_baseline_and_elects_single_writer() {
        let dir = std::env::temp_dir().join("maac_listen_ipc_cache_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let make_bus = |id: &str, name: &str, role: BusRole| BusTelemetrySnapshot {
            bus_id: id.into(),
            bus_name: name.into(),
            role,
            updated_epoch_ms: now_epoch_ms(),
            frames_measured: 48_000,
            integrated_lufs: -14.0,
            ..BusTelemetrySnapshot::default()
        };

        let master = make_bus("bus_z_master", "Master", BusRole::Master);
        let kick = make_bus("bus_a_kick", "Kick", BusRole::Bus);
        let bass = make_bus("bus_b_bass", "Bass", BusRole::Bus);

        // Single-writer election: Master wins over lower-id Bus; lowest bus_id wins when no Master.
        assert!(should_write_merged_session(
            &master.bus_id,
            &[kick.clone(), bass.clone(), master.clone()]
        ));
        assert!(!should_write_merged_session(
            &kick.bus_id,
            &[kick.clone(), bass.clone(), master.clone()]
        ));
        assert!(should_write_merged_session(
            &kick.bus_id,
            &[bass.clone(), kick.clone()]
        ));
        assert!(!should_write_merged_session(
            &bass.bus_id,
            &[bass.clone(), kick.clone()]
        ));

        // Publish peer `kick` directly, then verify `master`'s cache parses it once and skips on repeat.
        let mut master_cache = ListenIpcCache::new();
        let mut kick_cache = ListenIpcCache::new();

        let (rep_m1, ch_m1) = master_cache
            .publish_and_merge(&dir, &master)
            .expect("master publish 1");
        assert_eq!(rep_m1.buses.len(), 1);
        assert!(!ch_m1);
        let merged_path = dir.join("mix-session.json");
        assert!(merged_path.is_file());
        // Verify compact JSON (single line, no pretty indentation).
        let merged_raw = fs::read_to_string(&merged_path).unwrap();
        assert!(
            !merged_raw.contains('\n'),
            "expected compact JSON for live IPC"
        );

        // Remove `mix-session.json` and publish from non-elected `kick` while `master` is active:
        // non-elected peer must NOT write `mix-session.json`.
        fs::remove_file(&merged_path).unwrap();
        let (rep_k1, ch_k1) = kick_cache
            .publish_and_merge(&dir, &kick)
            .expect("kick publish 1");
        assert_eq!(rep_k1.buses.len(), 2);
        assert!(ch_k1);
        assert_eq!(kick_cache.peer_parse_count, 1);
        assert!(
            !merged_path.exists(),
            "non-elected bus must not write mix-session.json when Master is active"
        );

        // `master` publishes again: sees `kick` once, writes `mix-session.json`.
        let (rep_m2, ch_m2) = master_cache
            .publish_and_merge(&dir, &master)
            .expect("master publish 2");
        assert_eq!(rep_m2.buses.len(), 2);
        assert!(ch_m2);
        assert_eq!(master_cache.peer_parse_count, 1);
        assert!(merged_path.is_file());

        // Repeat `master` publish with unchanged `kick.json`: metadata cache hit -> zero re-parses!
        let (rep_m3, ch_m3) = master_cache
            .publish_and_merge(&dir, &master)
            .expect("master publish 3");
        assert_eq!(rep_m3.buses.len(), 2);
        assert!(!ch_m3);
        assert_eq!(master_cache.peer_parse_count, 1);

        // Update `kick.json` with a different payload length -> cache invalidates and re-parses once.
        let mut kick_v2 = kick.clone();
        kick_v2.bus_name = "Kick Drum Bus".into();
        let _ = kick_cache
            .publish_and_merge(&dir, &kick_v2)
            .expect("kick publish 2");
        let (_, ch_m4) = master_cache
            .publish_and_merge(&dir, &master)
            .expect("master publish 4");
        assert!(ch_m4);
        assert_eq!(master_cache.peer_parse_count, 2);

        // Baseline metadata cache: first load parses, second load hits cache, modified file re-parses.
        save_baseline_snapshot(&dir, None, &rep_m2).expect("save baseline 1");
        let (b1, bch1) = master_cache.load_baseline(&dir, None).expect("load b1");
        assert!(b1.is_some() && bch1);
        assert_eq!(master_cache.baseline_parse_count, 1);

        let (b2, bch2) = master_cache.load_baseline(&dir, None).expect("load b2");
        assert!(b2.is_some() && !bch2);
        assert_eq!(master_cache.baseline_parse_count, 1);

        let mut rep_modified = rep_m2.clone();
        rep_modified.buses.push(bass);
        save_baseline_snapshot(&dir, None, &rep_modified).expect("save baseline 2");
        let (b3, bch3) = master_cache.load_baseline(&dir, None).expect("load b3");
        assert!(b3.as_ref().is_some_and(|b| b.session.buses.len() == 3) && bch3);
        assert_eq!(master_cache.baseline_parse_count, 2);

        remove_baseline_snapshot(&dir, None).unwrap();
        let (b4, bch4) = master_cache.load_baseline(&dir, None).expect("load b4");
        assert!(b4.is_none() && bch4);

        let _ = fs::remove_dir_all(&dir);
    }
}
