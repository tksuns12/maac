use std::fs;
use std::path::PathBuf;
use std::process::Command;

use hound::WavReader;
use oxideav_vorbis::{decode_ogg_to_pcm, ogg_packets, parse_comment_header};
use serde_json::Value;
use tempfile::tempdir;

const LOOP_OGG_SCORE: &str = r#"maac 1;

project ogg_loop_test {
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
  params = { decay = 1.6s; mix = 0.45; };
}

connect c1 { from = &keys:out; to = &verb:in; }

pattern late_chord {
  length = 4q;
  chord end_hit { at = 3q; dur = 1q; pitches = [C4, E4, G4]; velocity = 0.8; }
}

track t_keys { target = &keys:events; }
place p_keys { pattern = &late_chord; track = &t_keys; at = 0q; }
"#;

fn run_maac(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maac"))
        .args(args)
        .output()
        .expect("run maac binary")
}

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[test]
fn build_render_and_analyze_produce_valid_deterministic_loop_wrapped_ogg() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("loop.maac");
    let plain_ogg = dir.path().join("plain.ogg");
    let wrap_ogg = dir.path().join("wrap.ogg");
    let plan_json = dir.path().join("plan.json");
    let render_ogg = dir.path().join("render_wrap.ogg");
    let analyze_ogg = dir.path().join("analyze_wrap.ogg");
    fs::write(&src, LOOP_OGG_SCORE).unwrap();

    // 1. Plain build --format ogg (4q at 120bpm = 2s + 2s tail = 4s = 192,000 frames).
    let out_plain = run_maac(&[
        "--json",
        "build",
        src.to_str().unwrap(),
        "-o",
        plain_ogg.to_str().unwrap(),
        "--format",
        "ogg",
    ]);
    assert!(
        out_plain.status.success(),
        "plain ogg build failed: {}",
        String::from_utf8_lossy(&out_plain.stderr)
    );
    let plain_meta: Value = serde_json::from_slice(&out_plain.stdout).unwrap();
    assert_eq!(plain_meta["format"], "ogg");
    assert_eq!(plain_meta["frames"], 192_000);

    let plain_bytes = fs::read(&plain_ogg).unwrap();
    let plain_dec = decode_ogg_to_pcm(&plain_bytes).expect("decode plain ogg");
    assert_eq!(plain_dec.channels, 2);
    assert_eq!(plain_dec.sample_rate, 48_000);
    assert_eq!(plain_dec.pcm.len(), 2);
    assert_eq!(plain_dec.pcm[0].len(), 192_000);
    let plain_pkts = ogg_packets(&plain_bytes).unwrap();
    let plain_comments = parse_comment_header(&plain_pkts[1]).unwrap();
    assert!(
        !plain_comments
            .comments
            .iter()
            .any(|c| c.starts_with("LOOPSTART=")),
        "plain OGG should not embed LOOPSTART"
    );

    // 2. Loop-wrapped build --format ogg (score = 2s = 96,000 frames, LOOPSTART/LOOPLENGTH).
    let out_wrap = run_maac(&[
        "--json",
        "build",
        src.to_str().unwrap(),
        "-o",
        wrap_ogg.to_str().unwrap(),
        "--format",
        "ogg",
        "--loop-wrap",
    ]);
    assert!(
        out_wrap.status.success(),
        "loop-wrap ogg build failed: {}",
        String::from_utf8_lossy(&out_wrap.stderr)
    );
    let wrap_meta: Value = serde_json::from_slice(&out_wrap.stdout).unwrap();
    assert_eq!(wrap_meta["format"], "ogg");
    assert_eq!(wrap_meta["frames"], 96_000);

    let wrap_bytes = fs::read(&wrap_ogg).unwrap();
    let wrap_dec = decode_ogg_to_pcm(&wrap_bytes).expect("decode loop-wrap ogg");
    assert_eq!(wrap_dec.channels, 2);
    assert_eq!(wrap_dec.sample_rate, 48_000);
    assert_eq!(wrap_dec.pcm.len(), 2);
    assert_eq!(wrap_dec.pcm[0].len(), 96_000);
    let wrap_pkts = ogg_packets(&wrap_bytes).unwrap();
    let wrap_comments = parse_comment_header(&wrap_pkts[1]).unwrap();
    assert!(wrap_comments.comments.iter().any(|c| c == "LOOPSTART=0"));
    assert!(wrap_comments
        .comments
        .iter()
        .any(|c| c == "LOOPLENGTH=96000"));

    // Beat 1 (frames 0..24000) is silent in plain render, but audible with folded tail in wrap!
    let plain_beat1_rms: f64 = (plain_dec.pcm[0][..24_000]
        .iter()
        .chain(plain_dec.pcm[1][..24_000].iter())
        .map(|&s| f64::from(s) * f64::from(s))
        .sum::<f64>()
        / 48_000.0)
        .sqrt();
    let wrap_beat1_rms: f64 = (wrap_dec.pcm[0][..24_000]
        .iter()
        .chain(wrap_dec.pcm[1][..24_000].iter())
        .map(|&s| f64::from(s) * f64::from(s))
        .sum::<f64>()
        / 48_000.0)
        .sqrt();
    assert!(
        plain_beat1_rms < 1e-4,
        "expected silent beat 1 on plain OGG, got {plain_beat1_rms}"
    );
    assert!(
        wrap_beat1_rms > 2e-3 && wrap_beat1_rms > plain_beat1_rms * 50.0,
        "expected folded reverb tail on beat 1 of loop-wrap OGG, got wrap={wrap_beat1_rms} vs plain={plain_beat1_rms}"
    );

    // 3. compile -> render --loop-wrap --format ogg matches build byte-for-byte.
    assert!(run_maac(&[
        "compile",
        src.to_str().unwrap(),
        "-o",
        plan_json.to_str().unwrap(),
    ])
    .status
    .success());
    let out_render = run_maac(&[
        "render",
        plan_json.to_str().unwrap(),
        "-o",
        render_ogg.to_str().unwrap(),
        "--format",
        "ogg",
        "--loop-wrap",
    ]);
    assert!(
        out_render.status.success(),
        "render --format ogg failed: {}",
        String::from_utf8_lossy(&out_render.stderr)
    );
    assert_eq!(fs::read(&render_ogg).unwrap(), wrap_bytes);

    // 4. Single-pass analyze --write-wav <OGG> --format ogg --loop-wrap is byte-identical too!
    let out_analyze = run_maac(&[
        "--json",
        "analyze",
        src.to_str().unwrap(),
        "--write-wav",
        analyze_ogg.to_str().unwrap(),
        "--format",
        "ogg",
        "--loop-wrap",
    ]);
    assert!(
        out_analyze.status.success(),
        "analyze --write-wav --format ogg failed: {}",
        String::from_utf8_lossy(&out_analyze.stderr)
    );
    let analyze_meta: Value = serde_json::from_slice(&out_analyze.stdout).unwrap();
    assert_eq!(analyze_meta["format"], "ogg");
    assert!(analyze_meta["analysis"].is_object());
    assert_eq!(fs::read(&analyze_ogg).unwrap(), wrap_bytes);
}

#[test]
fn export_sfx_slices_regions_trims_silence_generates_variations_and_ogg() {
    let dir = tempdir().unwrap();
    let pack = repo_path("skills/maac-audio/examples/game-sfx-pack.maac");
    let out1 = dir.path().join("sfx_pcm16");
    let out2 = dir.path().join("sfx_pcm16_repeat");
    let out_ogg = dir.path().join("sfx_ogg_single");

    // 1. Batch export all 4 regions x 3 deterministic variations (pcm16 + trim + pitch jitter + manifest).
    let res = run_maac(&[
        "--json",
        "export-sfx",
        pack.to_str().unwrap(),
        "-o",
        out1.to_str().unwrap(),
        "--format",
        "pcm16",
        "--trim-silence",
        "--variations",
        "3",
        "--seed-stride",
        "7",
        "--pitch-jitter-cents",
        "35",
        "--manifest",
        "--profile",
        "song",
    ]);
    assert!(
        res.status.success(),
        "export-sfx failed: {} / {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    let json: Value = serde_json::from_slice(&res.stdout).unwrap();
    assert_eq!(json["ok"], true);
    let report = &json["sfx_export"];
    assert_eq!(report["regions"], 4);
    assert_eq!(report["variations"], 3);
    assert_eq!(report["trim_silence"], true);
    assert!(
        report["rewritten_seeds"].as_u64().unwrap() >= 1,
        "expected game-sfx-pack noise seeds to be rewritten"
    );
    let clips = report["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 12);

    // Manifest written and parseable.
    assert!(out1.join("sfx-manifest.json").exists());
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(out1.join("sfx-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["clips"].as_array().unwrap().len(), 12);

    // Every clip exists, is audible, and trailing silence was trimmed on short one-shots.
    let mut trimmed_any = false;
    for clip in clips {
        let filename = clip["file"].as_str().unwrap();
        let path = out1.join(filename);
        assert!(path.exists(), "missing clip {}", path.display());
        if clip["trimmed_trailing_frames"].as_u64().unwrap() > 0 {
            trimmed_any = true;
        }
        let mut reader = WavReader::open(&path).unwrap();
        let peak = reader
            .samples::<i16>()
            .map(|s| s.unwrap().unsigned_abs())
            .max()
            .unwrap_or(0);
        assert!(
            peak > 500,
            "expected audible SFX clip {filename}, peak={peak}"
        );
    }
    assert!(
        trimmed_any,
        "expected --trim-silence to trim trailing dead air"
    );

    // Variation 1 has 0 pitch shift, variations 2 & 3 differ from variation 1 and each other.
    let hit1 = fs::read(out1.join("hit_01.wav")).unwrap();
    let hit2 = fs::read(out1.join("hit_02.wav")).unwrap();
    let hit3 = fs::read(out1.join("hit_03.wav")).unwrap();
    assert_ne!(hit1, hit2, "variation 1 and 2 must differ");
    assert_ne!(hit2, hit3, "variation 2 and 3 must differ");
    assert_ne!(hit1, hit3, "variation 1 and 3 must differ");

    // Re-running into a second directory produces byte-identical output (deterministic).
    let res2 = run_maac(&[
        "export-sfx",
        pack.to_str().unwrap(),
        "-o",
        out2.to_str().unwrap(),
        "--format",
        "pcm16",
        "--trim-silence",
        "--variations",
        "3",
        "--seed-stride",
        "7",
        "--pitch-jitter-cents",
        "35",
        "--profile",
        "song",
    ]);
    assert!(res2.status.success());
    assert_eq!(fs::read(out2.join("hit_02.wav")).unwrap(), hit2);
    assert_eq!(
        fs::read(out2.join("coin_03.wav")).unwrap(),
        fs::read(out1.join("coin_03.wav")).unwrap()
    );

    // Preflight refuses overwrite without --force.
    let clobber = run_maac(&[
        "--json",
        "export-sfx",
        pack.to_str().unwrap(),
        "-o",
        out1.to_str().unwrap(),
        "--format",
        "pcm16",
        "--variations",
        "3",
        "--profile",
        "song",
    ]);
    assert!(!clobber.status.success());
    let clobber_json: Value = serde_json::from_slice(&clobber.stdout).unwrap();
    assert_eq!(clobber_json["code"], "E_OUTPUT_EXISTS");

    // Unknown --region fails with E_REFERENCE.
    let bad_region = run_maac(&[
        "--json",
        "export-sfx",
        pack.to_str().unwrap(),
        "-o",
        out_ogg.to_str().unwrap(),
        "--region",
        "nonexistent",
        "--profile",
        "song",
    ]);
    assert!(!bad_region.status.success());
    let bad_json: Value = serde_json::from_slice(&bad_region.stdout).unwrap();
    assert_eq!(bad_json["code"], "E_REFERENCE");

    // 2. Single --region hit exported directly as Ogg Vorbis.
    let single_ogg = run_maac(&[
        "--json",
        "export-sfx",
        pack.to_str().unwrap(),
        "-o",
        out_ogg.to_str().unwrap(),
        "--region",
        "hit",
        "--format",
        "ogg",
        "--trim-silence",
        "--profile",
        "song",
    ]);
    assert!(
        single_ogg.status.success(),
        "single ogg export-sfx failed: {}",
        String::from_utf8_lossy(&single_ogg.stderr)
    );
    let ogg_path = out_ogg.join("hit.ogg");
    assert!(ogg_path.exists());
    assert!(!out_ogg.join("coin.ogg").exists());
    let ogg_bytes = fs::read(&ogg_path).unwrap();
    let decoded = decode_ogg_to_pcm(&ogg_bytes).expect("decode hit.ogg");
    let peak = decoded
        .pcm
        .iter()
        .flat_map(|ch| ch.iter().copied())
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    assert!(peak > 0.05, "expected audible hit.ogg, got peak={peak}");
}
