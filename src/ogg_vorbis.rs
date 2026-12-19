//! Pure-Rust Ogg Vorbis (`.ogg`) encoder with Vorbis Comment loop metadata.
//!
//! Built on `oxideav-vorbis` (MIT, pure Rust, zero C/FFI dependencies), supporting
//! mono and stereo streams, §4.3.1 perceptual block switching for crisp SFX
//! transients, exact §A.2 Ogg end-trim, and standard `LOOPSTART` / `LOOPLENGTH`
//! Vorbis Comments recognized by Godot, Unity, RPG Maker, FMOD, and Wwise.

use std::io::Write;

use oxideav_vorbis::{
    encode_pcm_to_packets, mux_vorbis_stream, write_comment_header, StreamEncoderConfig,
    VorbisCommentHeader,
};

use crate::export::ExportError;

/// Default normalized Vorbis quality (`q ∈ [0, 1]`) used by `--format ogg`.
/// `0.7` delivers clean game-audio quality with block switching enabled.
pub const DEFAULT_VORBIS_QUALITY: f32 = 0.7;

/// Deterministic Ogg logical-bitstream serial number (`"MAAC"`).
const OGG_SERIAL_MAAC: u32 = 0x4D41_4143;

/// Encode planar `f32` PCM (`channels` vectors of equal length `frames > 0`)
/// directly into an RFC 3533 / Vorbis I `.ogg` byte vector, dropping
/// intermediate PCM and packet buffers as soon as each stage finishes.
pub(crate) fn encode_planar_f32_to_ogg_bytes(
    planar: Vec<Vec<f32>>,
    sample_rate_hz: u32,
    channels: u8,
    loop_tags: bool,
    quality: f32,
) -> Result<(Vec<u8>, u64), ExportError> {
    if !quality.is_finite() {
        return Err(ExportError::Wav {
            message: format!("Ogg Vorbis quality must be finite (got {quality})"),
        });
    }
    let ch = usize::from(channels);
    if ch == 0 || ch > 2 || planar.len() != ch {
        return Err(ExportError::FrameShape {
            expected: ch.clamp(1, 2),
            actual: planar.len(),
        });
    }
    let frames = planar[0].len();
    if planar.iter().any(|plane| plane.len() != frames) {
        return Err(ExportError::FrameShape {
            expected: frames,
            actual: planar
                .iter()
                .find(|plane| plane.len() != frames)
                .map_or(0, Vec::len),
        });
    }
    if frames == 0 {
        return Err(ExportError::Wav {
            message: "cannot encode empty audio stream to Ogg Vorbis".into(),
        });
    }

    let config = StreamEncoderConfig::new(sample_rate_hz, channels)
        .with_quality(quality.clamp(0.0, 1.0))
        .with_serial(OGG_SERIAL_MAAC);
    let stream = encode_pcm_to_packets(&planar, &config).map_err(|err| ExportError::Wav {
        message: format!("Ogg Vorbis encode failed: {err}"),
    })?;
    drop(planar);

    let comments = if loop_tags {
        vec!["LOOPSTART=0".to_owned(), format!("LOOPLENGTH={frames}")]
    } else {
        Vec::new()
    };
    let comment_pkt = write_comment_header(&VorbisCommentHeader {
        vendor: concat!("maac ", env!("CARGO_PKG_VERSION")).to_owned(),
        comments,
    })
    .map_err(|err| ExportError::Wav {
        message: format!("Ogg Vorbis comment header failed: {err}"),
    })?;

    let ogg_bytes = mux_vorbis_stream(
        OGG_SERIAL_MAAC,
        &stream.identification,
        &comment_pkt,
        &stream.setup,
        &stream.audio,
    )
    .map_err(|err| ExportError::Wav {
        message: format!("Ogg Vorbis mux failed: {err}"),
    })?;
    drop(stream);

    Ok((ogg_bytes, frames as u64))
}

/// Write planar `f32` PCM (`channels` vectors of equal length `frames > 0`) as
/// an RFC 3533 / Vorbis I `.ogg` stream.
pub(crate) fn write_planar_f32_to_ogg<W: Write>(
    mut sink: W,
    sample_rate_hz: u32,
    channels: u8,
    planar: Vec<Vec<f32>>,
    loop_tags: bool,
    quality: f32,
) -> Result<u64, ExportError> {
    let (ogg_bytes, frames) =
        encode_planar_f32_to_ogg_bytes(planar, sample_rate_hz, channels, loop_tags, quality)?;
    sink.write_all(&ogg_bytes).map_err(ExportError::from)?;
    sink.flush().map_err(ExportError::from)?;
    Ok(frames)
}

/// Encode interleaved `f64` PCM (`frames * channels`, `channels` = 1 or 2)
/// directly into an RFC 3533 / Vorbis I `.ogg` byte vector without an extra
/// output buffer copy.
pub(crate) fn encode_f64_buffer_to_ogg_bytes(
    sample_rate_hz: u32,
    channels: u8,
    samples: &[f64],
    loop_tags: bool,
    quality: f32,
) -> Result<(Vec<u8>, u64), ExportError> {
    if !quality.is_finite() {
        return Err(ExportError::Wav {
            message: format!("Ogg Vorbis quality must be finite (got {quality})"),
        });
    }
    let ch = usize::from(channels);
    if ch == 0 || ch > 2 || !samples.len().is_multiple_of(ch) {
        return Err(ExportError::FrameShape {
            expected: ch.clamp(1, 2),
            actual: samples.len() % ch.max(1),
        });
    }
    let frames = samples.len() / ch;
    if frames == 0 {
        return Err(ExportError::Wav {
            message: "cannot encode empty audio stream to Ogg Vorbis".into(),
        });
    }

    let mut planar: Vec<Vec<f32>> = (0..ch).map(|_| Vec::with_capacity(frames)).collect();
    for (frame_idx, frame) in samples.chunks_exact(ch).enumerate() {
        for (c, &s) in frame.iter().enumerate() {
            let f = s as f32;
            if !s.is_finite() || !f.is_finite() {
                return Err(ExportError::Nonfinite {
                    frame: frame_idx as u64,
                    channel: c,
                });
            }
            planar[c].push(f);
        }
    }

    encode_planar_f32_to_ogg_bytes(planar, sample_rate_hz, channels, loop_tags, quality)
}

/// Encode interleaved `f64` PCM (`frames * channels`, `channels` = 1 or 2) into
/// a complete RFC 3533 / Vorbis I `.ogg` stream.
///
/// When `loop_tags` is true, embeds standard `LOOPSTART=0` and
/// `LOOPLENGTH=<frames>` Vorbis Comments in the comment header packet.
pub fn write_f64_buffer_to_ogg<W: Write>(
    mut sink: W,
    sample_rate_hz: u32,
    channels: u8,
    samples: &[f64],
    loop_tags: bool,
    quality: f32,
) -> Result<u64, ExportError> {
    let (ogg_bytes, frames) =
        encode_f64_buffer_to_ogg_bytes(sample_rate_hz, channels, samples, loop_tags, quality)?;
    sink.write_all(&ogg_bytes).map_err(ExportError::from)?;
    sink.flush().map_err(ExportError::from)?;
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxideav_vorbis::{decode_ogg_to_pcm, ogg_packets, parse_comment_header};

    #[test]
    fn encodes_deterministic_stereo_and_mono_ogg_with_loop_tags_and_high_snr() {
        let rate = 48_000u32;
        let frames = 24_000usize; // 0.5s
        let mut input = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let l = 0.5 * (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(rate)).sin();
            let r = 0.4 * (std::f64::consts::TAU * 554.37 * i as f64 / f64::from(rate)).sin();
            input.push(l);
            input.push(r);
        }

        let mut ogg1 = Vec::new();
        let mut ogg2 = Vec::new();
        let n1 = write_f64_buffer_to_ogg(&mut ogg1, rate, 2, &input, true, DEFAULT_VORBIS_QUALITY)
            .expect("encode stereo ogg 1");
        let n2 = write_f64_buffer_to_ogg(&mut ogg2, rate, 2, &input, true, DEFAULT_VORBIS_QUALITY)
            .expect("encode stereo ogg 2");
        assert_eq!(n1, frames as u64);
        assert_eq!(n2, frames as u64);
        assert_eq!(ogg1, ogg2, "Ogg Vorbis export must be deterministic");

        let decoded = decode_ogg_to_pcm(&ogg1).expect("decode stereo ogg");
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.sample_rate, rate);
        assert_eq!(decoded.pcm.len(), 2);
        assert_eq!(decoded.pcm[0].len(), frames);
        assert_eq!(decoded.pcm[1].len(), frames);

        let pkts = ogg_packets(&ogg1).expect("demux ogg packets");
        let comment = parse_comment_header(&pkts[1]).expect("parse vorbis comment");
        assert!(comment.comments.contains(&"LOOPSTART=0".to_owned()));
        assert!(comment.comments.contains(&format!("LOOPLENGTH={frames}")));

        for ch in 0..2 {
            let mut sp = 0.0_f64;
            let mut ep = 0.0_f64;
            for f in 0..frames {
                let o = input[f * 2 + ch];
                let r = f64::from(decoded.pcm[ch][f]);
                sp += o * o;
                ep += (o - r) * (o - r);
            }
            let snr = 10.0 * (sp / ep.max(1e-20)).log10();
            assert!(snr > 25.0, "stereo channel {ch} SNR too low: {snr:.2} dB");
        }

        // Verify mono stream without loop tags too.
        let mono: Vec<f64> = (0..12_000)
            .map(|i| 0.5 * (std::f64::consts::TAU * 330.0 * i as f64 / f64::from(rate)).sin())
            .collect();
        let mut mono_ogg = Vec::new();
        let mn =
            write_f64_buffer_to_ogg(&mut mono_ogg, rate, 1, &mono, false, DEFAULT_VORBIS_QUALITY)
                .expect("encode mono ogg");
        assert_eq!(mn, 12_000);
        let mdec = decode_ogg_to_pcm(&mono_ogg).expect("decode mono ogg");
        assert_eq!(mdec.channels, 1);
        assert_eq!(mdec.pcm[0].len(), 12_000);
        let mpkts = ogg_packets(&mono_ogg).expect("demux mono ogg");
        let mcomment = parse_comment_header(&mpkts[1]).expect("parse mono comment");
        assert!(mcomment.comments.is_empty());
    }

    #[test]
    fn rejects_non_finite_quality_values() {
        let mono = vec![0.0_f64; 1024];
        for bad_quality in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut out = Vec::new();
            let err = write_f64_buffer_to_ogg(&mut out, 48_000, 1, &mono, false, bad_quality)
                .expect_err("non-finite quality must be rejected");
            match err {
                ExportError::Wav { message } => {
                    assert!(
                        message.contains("finite"),
                        "expected finite quality error, got: {message}"
                    );
                }
                other => panic!("unexpected error variant: {other:?}"),
            }
            assert!(out.is_empty(), "must write zero bytes on rejected quality");
        }
    }

    #[test]
    fn planar_f32_and_direct_bytes_match_f64_ogg_byte_for_byte() {
        let rate = 48_000u32;
        let frames = 8_000usize;
        let mut interleaved = Vec::with_capacity(frames * 2);
        let mut planar = vec![Vec::with_capacity(frames), Vec::with_capacity(frames)];
        for i in 0..frames {
            let l = 0.45 * (std::f64::consts::TAU * 261.63 * i as f64 / f64::from(rate)).sin();
            let r = 0.35 * (std::f64::consts::TAU * 329.63 * i as f64 / f64::from(rate)).sin();
            interleaved.push(l);
            interleaved.push(r);
            planar[0].push(l as f32);
            planar[1].push(r as f32);
        }

        let mut via_writer = Vec::new();
        let n_writer = write_f64_buffer_to_ogg(
            &mut via_writer,
            rate,
            2,
            &interleaved,
            true,
            DEFAULT_VORBIS_QUALITY,
        )
        .unwrap();
        let (direct_bytes, n_direct) =
            encode_f64_buffer_to_ogg_bytes(rate, 2, &interleaved, true, DEFAULT_VORBIS_QUALITY)
                .unwrap();
        let (planar_bytes, n_planar) =
            encode_planar_f32_to_ogg_bytes(planar, rate, 2, true, DEFAULT_VORBIS_QUALITY).unwrap();

        assert_eq!(n_writer, frames as u64);
        assert_eq!(n_direct, frames as u64);
        assert_eq!(n_planar, frames as u64);
        assert_eq!(direct_bytes, via_writer);
        assert_eq!(planar_bytes, via_writer);
    }
}
