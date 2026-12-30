//! Native SoundFont (`.sf2`) & SFZ (`.sfz`) sample instrument importer.
//!
//! Parses standard `.sf2` and `.sfz` instruments in pure Rust and compiles them
//! into portable, deterministic MaaC libraries using `sample` declarations and
//! `synth.sample/1` (`zones`, velocity layers, sustain loops, `synth.adsr/1`).

pub mod emit_maac;
pub mod sf2;
#[cfg(feature = "native")]
pub mod sfz;

use serde::Serialize;

#[derive(Clone, Debug)]
pub struct ImportedSample {
    pub id: String,
    pub rate_hz: u32,
    pub channels: u8,
    pub root_midi: u8,
    pub loop_range: Option<(u32, u32)>,
    pub loop_crossfade_frames: u32,
    /// Interleaved float32 PCM samples (`frames * channels`).
    pub samples: Vec<f32>,
}

impl ImportedSample {
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }
}

#[derive(Clone, Debug)]
pub struct ImportedZone {
    pub sample_index: usize,
    pub low_key: u8,
    pub high_key: u8,
    pub low_vel: u8,
    pub high_vel: u8,
    pub rr_group: Option<String>,
    pub rr_index: Option<u8>,
    pub rr_count: Option<u8>,
    pub trigger_release: bool,
}

#[derive(Clone, Debug)]
pub struct ImportedInstrument {
    pub name: String,
    pub slug: String,
    pub channels: u8,
    pub attack_s: f32,
    pub decay_s: f32,
    pub sustain: f32,
    pub release_s: f32,
    pub samples: Vec<ImportedSample>,
    pub zones: Vec<ImportedZone>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportSummary {
    pub library_rel_path: String,
    pub library_hash: String,
    pub alias: String,
    pub instrument_name: String,
    pub emitted_samples: usize,
    pub emitted_zones: usize,
    pub original_zones: usize,
    pub total_values: usize,
    pub disk_media: bool,
    pub warnings: Vec<String>,
}

/// Cap sanitized base identifiers well below `MAX_IDENTIFIER_BYTES` (128) so
/// generated prefixes (`s999_`) and suffixes (`_lib`, `_inst`) always fit.
pub(crate) const MAX_SANITIZED_IDENT_BYTES: usize = 64;

pub fn sanitize_maac_ident(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let trimmed = s.trim_matches('_').to_owned();
    let mut out = if trimmed.is_empty() {
        "imported_inst".to_owned()
    } else {
        trimmed
    };
    if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, 'i');
    }
    // Avoid MaaC reserved keywords.
    if matches!(
        out.as_str(),
        "project"
            | "node"
            | "track"
            | "pattern"
            | "note"
            | "hit"
            | "chord"
            | "place"
            | "connect"
            | "import"
            | "library"
            | "instrument"
            | "sample"
            | "asset"
            | "audio"
            | "tempo"
            | "meter"
            | "curve"
            | "automation"
            | "voice"
    ) {
        out.push_str("_inst");
    }
    if out.len() > MAX_SANITIZED_IDENT_BYTES {
        let digest = crate::bundle::sha256_digest(raw.as_bytes());
        let suffix = &digest[7..15];
        let max_prefix = MAX_SANITIZED_IDENT_BYTES - suffix.len() - 1;
        let prefix = out[..max_prefix].trim_end_matches('_');
        out = format!("{prefix}_{suffix}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_maac_ident_caps_long_names_and_preserves_uniqueness() {
        let long_a = format!("{}_left_channel", "grand_concert_piano_".repeat(12));
        let long_b = format!("{}_right_channel", "grand_concert_piano_".repeat(12));
        assert!(long_a.len() > crate::syntax::MAX_IDENTIFIER_BYTES);
        let id_a = sanitize_maac_ident(&long_a);
        let id_b = sanitize_maac_ident(&long_b);
        assert!(id_a.len() <= MAX_SANITIZED_IDENT_BYTES);
        assert!(id_b.len() <= MAX_SANITIZED_IDENT_BYTES);
        assert!(id_a.len() + "_lib".len() <= crate::syntax::MAX_IDENTIFIER_BYTES);
        assert!(format!("s9999_{id_a}").len() <= crate::syntax::MAX_IDENTIFIER_BYTES);
        assert_ne!(id_a, id_b);
        assert!(id_a.as_bytes()[0].is_ascii_alphabetic());
        assert!(id_a
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
    }
}
