use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hound::WavReader;
use maac::production_analysis::analyze_wav;
use serde_json::Value;
use tempfile::tempdir;

const TAIL_LOOP_SCORE: &str = r#"maac 1;

project loop_test {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &verb:out;
  tail = 2s;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }

node keys {
  instrument = &studio.piano;
  params = { level = 0.8; brightness = 2400Hz; };
}
node verb {
  type = "fx.reverb/1";
  config = { channels = 2; };
  params = { decay = 1.8s; mix = 0.45; };
}

connect c1 { from = &keys:out; to = &verb:in; }

pattern late_chord {
  length = 4q;
  chord end_hit { at = 3q; dur = 1q; pitches = [C4, E4, G4]; velocity = 0.8; }
}

track t_keys { target = &keys:events; }
place p_keys { pattern = &late_chord; track = &t_keys; at = 0q; }
"#;

const STEMS_TAIL_DELIVERY_SCORE: &str = r#"maac 1;

project stems_loop_test {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
  tail = 2s;
  requires = ["maac.production/1"];
}

tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
asset prod_schema { kind = descriptor; builtin = "maac.production/1"; }

node keys { instrument = &studio.piano; params = { level = 0.7; brightness = 2400Hz; }; }
node pad { instrument = &studio.pad; params = { level = 0.22; brightness = 1000Hz; }; }
node verb_keys {
  type = "fx.reverb/1";
  config = { channels = 2; };
  params = { decay = 1.6s; mix = 0.5; };
}
node mix { type = "core.sum/1"; config = { channels = 2; }; }

connect c1 { from = &keys:out; to = &verb_keys:in; }
connect c2 { from = &verb_keys:out; to = &mix:in; }
connect c3 { from = &pad:out; to = &mix:in; }

pattern late_keys {
  length = 4q;
  chord k { at = 3q; dur = 1q; pitches = [D4, F4, A4]; velocity = 0.75; }
}
pattern late_pad {
  length = 4q;
  chord p { at = 2q; dur = 2q; pitches = [D3, A3]; velocity = 0.65; }
}

track t_keys { target = &keys:events; }
track t_pad { target = &pad:events; }
place p_keys { pattern = &late_keys; track = &t_keys; at = 0q; }
place p_pad { pattern = &late_pad; track = &t_pad; at = 0q; }

extension deliveries {
  namespace = "maac.production/1";
  schema = &prod_schema;
  render_affecting = true;
  data = {
    deliveries = {
      layers = {
        rate = 48000Hz;
        resampler = "maac.src.kaiser/1";
        targets = {
          master = { role = master; output = &mix:out; encoding = wav_pcm24le; dither = { type = none; }; };
          explore = { role = stem; output = &verb_keys:out; encoding = wav_pcm24le; dither = { type = none; }; };
          pad_stem = { role = stem; output = &pad:out; encoding = wav_pcm24le; dither = { type = none; }; };
        };
      };
    };
  };
}
"#;

fn run_maac(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maac"))
        .args(args)
        .output()
        .expect("run maac binary")
}

#[derive(Debug, PartialEq, Eq)]
struct SmplLoopChunk {
    sample_period_ns: u32,
    num_loops: u32,
    loop_type: u32,
    start_frame: u32,
    end_frame: u32,
    play_count: u32,
}

fn parse_smpl_chunk(path: &Path) -> Option<SmplLoopChunk> {
    let bytes = fs::read(path).expect("read wav bytes");
    assert!(bytes.len() >= 12, "wav too short");
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    assert_eq!(
        u64::from(riff_size) + 8,
        bytes.len() as u64,
        "RIFF chunk size mismatch for {}",
        path.display()
    );
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        let data_end = data_start + size;
        assert!(
            data_end <= bytes.len(),
            "chunk {:?} extends past EOF in {}",
            id,
            path.display()
        );
        if id == b"smpl" {
            assert_eq!(size, 60, "expected 36-byte smpl header + 24-byte loop");
            let d = &bytes[data_start..data_end];
            return Some(SmplLoopChunk {
                sample_period_ns: u32::from_le_bytes(d[8..12].try_into().unwrap()),
                num_loops: u32::from_le_bytes(d[28..32].try_into().unwrap()),
                loop_type: u32::from_le_bytes(d[40..44].try_into().unwrap()),
                start_frame: u32::from_le_bytes(d[44..48].try_into().unwrap()),
                end_frame: u32::from_le_bytes(d[48..52].try_into().unwrap()),
                play_count: u32::from_le_bytes(d[56..60].try_into().unwrap()),
            });
        }
        pos = data_end + (size % 2);
    }
    None
}

fn read_f32_samples(path: &Path) -> Vec<f32> {
    let mut reader = WavReader::open(path).expect("open f32 wav");
    reader.samples::<f32>().map(|s| s.unwrap()).collect()
}

fn read_i16_samples(path: &Path) -> Vec<i16> {
    let mut reader = WavReader::open(path).expect("open i16 wav");
    reader.samples::<i16>().map(|s| s.unwrap()).collect()
}

fn read_i24_samples(path: &Path) -> Vec<i32> {
    let mut reader = WavReader::open(path).expect("open i24 wav");
    reader.samples::<i32>().map(|s| s.unwrap()).collect()
}

#[test]
fn build_and_render_loop_wrap_fold_tail_and_write_valid_smpl_chunk() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("loop.maac");
    fs::write(&score, TAIL_LOOP_SCORE).unwrap();

    let normal_wav = dir.path().join("normal.wav");
    let wrapped_wav = dir.path().join("wrapped.wav");
    let wrapped16_wav = dir.path().join("wrapped16.wav");
    let plan_json = dir.path().join("plan.json");
    let rendered_wrapped_wav = dir.path().join("rendered_wrapped.wav");

    let out = run_maac(&[
        "build",
        score.to_str().unwrap(),
        "-o",
        normal_wav.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "normal build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run_maac(&[
        "build",
        score.to_str().unwrap(),
        "--loop-wrap",
        "-o",
        wrapped_wav.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "loop-wrap build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run_maac(&[
        "build",
        score.to_str().unwrap(),
        "--loop-wrap",
        "--format",
        "pcm16",
        "-o",
        wrapped16_wav.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "loop-wrap pcm16 build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run_maac(&[
        "compile",
        score.to_str().unwrap(),
        "-o",
        plan_json.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let out = run_maac(&[
        "render",
        plan_json.to_str().unwrap(),
        "--loop-wrap",
        "-o",
        rendered_wrapped_wav.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "render --loop-wrap failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read(&wrapped_wav).unwrap(),
        fs::read(&rendered_wrapped_wav).unwrap(),
        "maac render --loop-wrap must match maac build --loop-wrap byte-for-byte"
    );

    let normal = read_f32_samples(&normal_wav);
    let wrapped = read_f32_samples(&wrapped_wav);
    let wrapped16 = read_i16_samples(&wrapped16_wav);

    // 4q @ 120bpm = 2.0s = 96_000 stereo frames; + 2s tail = 192_000 frames.
    assert_eq!(normal.len(), 192_000 * 2);
    assert_eq!(wrapped.len(), 96_000 * 2);
    assert_eq!(wrapped16.len(), 96_000 * 2);

    // Bar 1 before beat 4 is silent in the unwrapped render, while tail has real reverb energy.
    let head_peak = normal[..48_000 * 2]
        .iter()
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    let tail_peak = normal[96_000 * 2..]
        .iter()
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert_eq!(head_peak, 0.0, "expected silence before late beat-4 chord");
    assert!(
        tail_peak > 1e-3,
        "expected non-trivial reverb/release tail, got {tail_peak}"
    );

    // Every sample in wrapped.wav equals exact additive fold of score + tail.
    let mut max_diff = 0.0_f32;
    for i in 0..wrapped.len() {
        let expected = normal[i] + normal[i + wrapped.len()];
        max_diff = max_diff.max((wrapped[i] - expected).abs());
    }
    assert!(
        max_diff < 1e-5,
        "wrapped float32 diverged from additive tail fold by {max_diff}"
    );

    // Wrapped bar 1 now carries the folded reverb tail cleanly across the loop seam.
    let wrapped_head_peak = wrapped[..48_000 * 2]
        .iter()
        .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
    assert!(
        (wrapped_head_peak - tail_peak).abs() < 1e-5,
        "wrapped head peak {wrapped_head_peak} did not match tail peak {tail_peak}"
    );

    // PCM16 quantization matches float32 within 1 LSB.
    let mut max_pcm16_diff = 0.0_f32;
    for (s16, &sf32) in wrapped16.iter().zip(&wrapped) {
        let decoded = f32::from(*s16) / 32767.0;
        max_pcm16_diff = max_pcm16_diff.max((decoded - sf32).abs());
    }
    assert!(
        max_pcm16_diff < 1.5 / 32767.0,
        "pcm16 loop-wrap diff too large: {max_pcm16_diff}"
    );

    // Normal WAV has no smpl chunk; wrapped WAVs carry exact forward-loop metadata.
    assert_eq!(parse_smpl_chunk(&normal_wav), None);
    let expected_smpl = SmplLoopChunk {
        sample_period_ns: 1_000_000_000 / 48_000,
        num_loops: 1,
        loop_type: 0,
        start_frame: 0,
        end_frame: 95_999,
        play_count: 0,
    };
    assert_eq!(parse_smpl_chunk(&wrapped_wav), Some(expected_smpl));
    assert_eq!(
        parse_smpl_chunk(&wrapped16_wav),
        Some(SmplLoopChunk {
            sample_period_ns: 1_000_000_000 / 48_000,
            num_loops: 1,
            loop_type: 0,
            start_frame: 0,
            end_frame: 95_999,
            play_count: 0,
        })
    );

    // MaaC's own production WAV analyzer reads the smpl-bearing WAV cleanly.
    let metrics = analyze_wav(&wrapped_wav).expect("analyze_wav must accept smpl WAV");
    assert_eq!(metrics.frames, 96_000);
    assert_eq!(metrics.rate, 48_000);
}

#[test]
fn deliver_loop_wrap_wraps_all_stems_to_identical_score_length() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("stems.maac");
    fs::write(&score, STEMS_TAIL_DELIVERY_SCORE).unwrap();

    let normal_dir = dir.path().join("normal_out");
    let wrapped_dir = dir.path().join("wrapped_out");

    let out_normal = run_maac(&[
        "--json",
        "deliver",
        score.to_str().unwrap(),
        "--delivery",
        "layers",
        "--output-dir",
        normal_dir.to_str().unwrap(),
    ]);
    assert!(
        out_normal.status.success(),
        "normal deliver failed: {}",
        String::from_utf8_lossy(&out_normal.stderr)
    );
    let normal_json: Value = serde_json::from_slice(&out_normal.stdout).unwrap();
    assert_eq!(normal_json["delivery"]["frames"].as_u64(), Some(192_000));

    let out_wrapped = run_maac(&[
        "--json",
        "deliver",
        score.to_str().unwrap(),
        "--delivery",
        "layers",
        "--loop-wrap",
        "--output-dir",
        wrapped_dir.to_str().unwrap(),
    ]);
    assert!(
        out_wrapped.status.success(),
        "loop-wrap deliver failed: {}",
        String::from_utf8_lossy(&out_wrapped.stderr)
    );
    let wrapped_json: Value = serde_json::from_slice(&out_wrapped.stdout).unwrap();
    assert_eq!(wrapped_json["ok"].as_bool(), Some(true));
    assert_eq!(wrapped_json["delivery"]["frames"].as_u64(), Some(96_000));
    assert_eq!(
        wrapped_json["delivery"]["interval"]["loop_wrapped"].as_bool(),
        Some(true)
    );

    for stem in [
        "layers.master.wav",
        "layers.explore.wav",
        "layers.pad_stem.wav",
    ] {
        let normal_path = normal_dir.join(stem);
        let wrapped_path = wrapped_dir.join(stem);
        let normal_samples = read_i24_samples(&normal_path);
        let wrapped_samples = read_i24_samples(&wrapped_path);
        assert_eq!(normal_samples.len(), 192_000 * 2);
        assert_eq!(wrapped_samples.len(), 96_000 * 2);

        // Verify tail energy was folded back into bar 1 for every target.
        let scale = 8_388_607.0_f64;
        let mut max_err = 0.0_f64;
        for i in 0..wrapped_samples.len() {
            let expected = (f64::from(normal_samples[i])
                + f64::from(normal_samples[i + wrapped_samples.len()]))
                / scale;
            let actual = f64::from(wrapped_samples[i]) / scale;
            max_err = max_err.max((actual - expected).abs());
        }
        assert!(
            max_err < 3.0 / scale,
            "stem {stem} loop-wrap diverged from tail fold by {max_err}"
        );

        assert_eq!(
            parse_smpl_chunk(&wrapped_path),
            Some(SmplLoopChunk {
                sample_period_ns: 1_000_000_000 / 48_000,
                num_loops: 1,
                loop_type: 0,
                start_frame: 0,
                end_frame: 95_999,
                play_count: 0,
            }),
            "stem {stem} missing valid smpl loop chunk"
        );
    }

    // Also verify the bundled game-bgm-stems.maac starter example delivers cleanly with --loop-wrap.
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("skills/maac-audio/examples/game-bgm-stems.maac");
    let example_out = dir.path().join("example_stems");
    let out_ex = run_maac(&[
        "--json",
        "deliver",
        example.to_str().unwrap(),
        "--delivery",
        "layers",
        "--loop-wrap",
        "--profile",
        "song",
        "--output-dir",
        example_out.to_str().unwrap(),
    ]);
    assert!(
        out_ex.status.success(),
        "game-bgm-stems.maac --loop-wrap failed: {}",
        String::from_utf8_lossy(&out_ex.stderr)
    );
    let ex_json: Value = serde_json::from_slice(&out_ex.stdout).unwrap();
    // 16q @ 120bpm = 8.0s = 384_000 frames (excluding 1s tail).
    assert_eq!(ex_json["delivery"]["frames"].as_u64(), Some(384_000));
    for stem in [
        "layers.master.wav",
        "layers.explore.wav",
        "layers.combat.wav",
        "layers.lead.wav",
        "layers.kick.wav",
    ] {
        let p = example_out.join(stem);
        let reader = WavReader::open(&p).unwrap();
        assert_eq!(reader.duration(), 384_000, "stem {stem} duration mismatch");
        assert_eq!(
            parse_smpl_chunk(&p).map(|c| (c.start_frame, c.end_frame)),
            Some((0, 383_999)),
            "stem {stem} smpl loop bounds mismatch"
        );
    }
}

#[test]
fn analyze_write_wav_matches_build_bit_for_bit_in_one_pass() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("single_pass.maac");
    fs::write(&score, TAIL_LOOP_SCORE).unwrap();

    // 1. Full stereo float32 WAV
    let build_wav = dir.path().join("build.wav");
    let analyze_wav_path = dir.path().join("analyze.wav");
    assert!(run_maac(&[
        "build",
        score.to_str().unwrap(),
        "-o",
        build_wav.to_str().unwrap(),
    ])
    .status
    .success());
    let out = run_maac(&[
        "--json",
        "analyze",
        score.to_str().unwrap(),
        "--write-wav",
        analyze_wav_path.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "analyze --write-wav failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"].as_bool(), Some(true));
    assert_eq!(json["format"].as_str(), Some("float32"));
    assert_eq!(json["analysis"]["wav"]["format"].as_str(), Some("float32"));
    assert_eq!(json["analysis"]["wav"]["frames"].as_u64(), Some(192_000));
    assert_eq!(json["analysis"]["wav"]["channels"].as_u64(), Some(2));
    assert!(json["analysis"]["wav"].get("loop_wrapped").is_none());
    assert_eq!(
        fs::read(&build_wav).unwrap(),
        fs::read(&analyze_wav_path).unwrap(),
        "analyze --write-wav must be byte-for-byte identical to maac build"
    );

    // 2. Loop-wrapped PCM16 WAV in single pass + human summary output
    let build_loop = dir.path().join("build_loop.wav");
    let analyze_loop = dir.path().join("analyze_loop.wav");
    assert!(run_maac(&[
        "build",
        score.to_str().unwrap(),
        "--loop-wrap",
        "--format",
        "pcm16",
        "-o",
        build_loop.to_str().unwrap(),
    ])
    .status
    .success());
    let out_loop = run_maac(&[
        "analyze",
        score.to_str().unwrap(),
        "--write-wav",
        analyze_loop.to_str().unwrap(),
        "--format",
        "pcm16",
        "--loop-wrap",
    ]);
    assert!(
        out_loop.status.success(),
        "analyze --write-wav --loop-wrap failed: {}",
        String::from_utf8_lossy(&out_loop.stderr)
    );
    let stdout = String::from_utf8_lossy(&out_loop.stdout);
    assert!(
        stdout.contains("loop-wrapped") && stdout.contains("96000 frames"),
        "human analyze summary should report written WAV: {stdout}"
    );
    assert_eq!(
        fs::read(&build_loop).unwrap(),
        fs::read(&analyze_loop).unwrap(),
        "analyze --write-wav --loop-wrap must match maac build --loop-wrap byte-for-byte"
    );

    // 3. Windowed excerpt WAV in single pass
    let build_win = dir.path().join("build_win.wav");
    let analyze_win = dir.path().join("analyze_win.wav");
    assert!(run_maac(&[
        "build",
        score.to_str().unwrap(),
        "--window",
        "bars:1-1",
        "-o",
        build_win.to_str().unwrap(),
    ])
    .status
    .success());
    let out_win = run_maac(&[
        "--json",
        "analyze",
        score.to_str().unwrap(),
        "--window",
        "bars:1-1",
        "--write-wav",
        analyze_win.to_str().unwrap(),
    ]);
    assert!(
        out_win.status.success(),
        "analyze --window --write-wav failed: {}",
        String::from_utf8_lossy(&out_win.stderr)
    );
    assert_eq!(
        fs::read(&build_win).unwrap(),
        fs::read(&analyze_win).unwrap(),
        "windowed analyze --write-wav must match windowed maac build byte-for-byte"
    );
}

#[test]
fn loop_wrap_and_write_wav_reject_invalid_combinations_and_existing_files() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("guards.maac");
    fs::write(&score, TAIL_LOOP_SCORE).unwrap();

    // Existing destination refused without --force, original bytes preserved.
    let existing = dir.path().join("existing.wav");
    fs::write(&existing, b"keep-me").unwrap();
    let out = run_maac(&[
        "--json",
        "analyze",
        score.to_str().unwrap(),
        "--write-wav",
        existing.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let err: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(err["code"].as_str(), Some("E_OUTPUT_EXISTS"));
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");

    // Existing destination refused for --write-wav --loop-wrap too.
    let out_lw = run_maac(&[
        "--json",
        "analyze",
        score.to_str().unwrap(),
        "--write-wav",
        existing.to_str().unwrap(),
        "--loop-wrap",
    ]);
    assert!(!out_lw.status.success());
    let err_lw: Value = serde_json::from_slice(&out_lw.stdout).unwrap();
    assert_eq!(err_lw["code"].as_str(), Some("E_OUTPUT_EXISTS"));
    assert_eq!(fs::read(&existing).unwrap(), b"keep-me");

    // --loop-wrap + --window rejected on build and analyze.
    let bad_build = run_maac(&[
        "build",
        score.to_str().unwrap(),
        "--loop-wrap",
        "--window",
        "bars:1-1",
        "-o",
        dir.path().join("nope.wav").to_str().unwrap(),
    ]);
    assert!(!bad_build.status.success());

    let bad_analyze = run_maac(&[
        "analyze",
        score.to_str().unwrap(),
        "--write-wav",
        dir.path().join("nope2.wav").to_str().unwrap(),
        "--loop-wrap",
        "--window",
        "bars:1-1",
    ]);
    assert!(!bad_analyze.status.success());

    // --loop-wrap without --write-wav rejected on analyze.
    let missing_wav = run_maac(&["analyze", score.to_str().unwrap(), "--loop-wrap"]);
    assert!(!missing_wav.status.success());

    // --loop-wrap + --start-frame/--end-frame rejected on render.
    let plan = dir.path().join("plan.json");
    assert!(run_maac(&[
        "compile",
        score.to_str().unwrap(),
        "-o",
        plan.to_str().unwrap(),
    ])
    .status
    .success());
    let bad_render = run_maac(&[
        "--json",
        "render",
        plan.to_str().unwrap(),
        "--loop-wrap",
        "--start-frame",
        "0",
        "--end-frame",
        "100",
        "-o",
        dir.path().join("nope3.wav").to_str().unwrap(),
    ]);
    assert!(!bad_render.status.success());
    let err_render: Value = serde_json::from_slice(&bad_render.stdout).unwrap();
    assert_eq!(err_render["code"].as_str(), Some("E_USAGE"));
}
