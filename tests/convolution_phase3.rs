//! Phase 3 integration tests: `impulse` declarations, `synth.convolve/1`
//! (instrument shared & effect graphs), `PlanV8` & `fx.convolve/1` (mono,
//! stereo, true-stereo pairs, slices, predelay, disk-media), `CompiledResources`
//! IR cache hits, `RenderSession` checkpoint bit-identity, `maac analyze`
//! tail-clipping warning, and backward compatibility.

use std::collections::BTreeMap;
use std::io::Cursor;

use maac::analyze::{analyze_artifact, AnalyzeOptions};
use maac::bundle::{sha256_digest, SourceBundle};
use maac::compiler::{compile_bundle_artifact_with_limits, compile_bundle_with_limits};
use maac::dsp::{DspEngine, RenderSession, SessionPolicy};
use maac::plan::PlanLimits;
use maac::PlanArtifact;

fn wav_f32(samples: &[f32], channels: u16, rate: u32) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels,
                sample_rate: rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for &s in samples {
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();
    }
    bytes.into_inner()
}

fn pcm_f32le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn render_frames(artifact: &PlanArtifact, limits: &PlanLimits, threads: usize) -> Vec<Vec<f64>> {
    let mut engine = DspEngine::new_artifact_with_limits(artifact, limits).unwrap();
    engine.set_render_threads(threads);
    let mut out = Vec::with_capacity(artifact.output().total_frames as usize);
    engine
        .render(|frame| {
            out.push(frame.to_vec());
            Ok(())
        })
        .unwrap();
    out
}

fn direct_fir_mono(x: &[f64], h: &[f64]) -> Vec<f64> {
    let mut y = vec![0.0_f64; x.len()];
    for n in 0..x.len() {
        let mut acc = 0.0;
        let max_k = h.len().min(n + 1);
        for k in 0..max_k {
            acc += h[k] * x[n - k];
        }
        y[n] = acc;
    }
    y
}

#[test]
fn synth_convolve_matches_direct_fir_with_zero_latency_in_shared_and_effect() {
    // 1,200-frame IR spanning head (0..128) + stage 1 (128..640) + stage 2 (640..1200).
    let ir_len = 1_200usize;
    let ir_f32: Vec<f32> = (0..ir_len)
        .map(|k| {
            let env = (-0.004 * k as f64).exp();
            (env * (0.19 * k as f64).cos() * 0.5) as f32
        })
        .collect();
    let ir_f64: Vec<f64> = ir_f32.iter().map(|&v| f64::from(v)).collect();
    let ir_wav = wav_f32(&ir_f32, 1, 48_000);
    let ir_hash = sha256_digest(&ir_wav);

    let dry_source = r#"maac 1;
project p { score = [0q, 1/8q]; rate = 48000Hz; tail = 1/20s; tempo = &t; meter = &m; output = &inst:out; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
instrument dry {
  channels = 1;
  voice v {
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp { type = "synth.adsr/1"; params = { attack = 0s; sustain = 1; release = 10ms; }; }
    node osc { type = "synth.saw/1"; params = { level = 1/4; }; }
  }
}
node inst { instrument = &dry; }
track tr { target = &inst:events; }
pattern pat { length = 1/8q; note n { at = 0q; dur = 1/16q; pitch = A4; } }
place pl { pattern = &pat; track = &tr; at = 0q; }
"#;

    let shared_source = format!(
        r#"maac 1;
project p {{ score = [0q, 1/8q]; rate = 48000Hz; tail = 1/20s; tempo = &t; meter = &m; output = &inst:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse body {{ path = "ir.wav"; hash = "{ir_hash}"; }}
instrument wet {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp {{ type = "synth.adsr/1"; params = {{ attack = 0s; sustain = 1; release = 10ms; }}; }}
    node osc {{ type = "synth.saw/1"; params = {{ level = 1/4; }}; }}
  }}
  shared s {{
    channels = 1; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &body; }}; params = {{ mix = 1; gain = 1; }}; }}
    connect c0 {{ from = &input:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &wet; }}
track tr {{ target = &inst:events; }}
pattern pat {{ length = 1/8q; note n {{ at = 0q; dur = 1/16q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
    );

    let effect_source = format!(
        r#"maac 1;
project p {{ score = [0q, 1/8q]; rate = 48000Hz; tail = 1/20s; tempo = &t; meter = &m; output = &fx:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse body {{ path = "ir.wav"; hash = "{ir_hash}"; }}
instrument dry {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp {{ type = "synth.adsr/1"; params = {{ attack = 0s; sustain = 1; release = 10ms; }}; }}
    node osc {{ type = "synth.saw/1"; params = {{ level = 1/4; }}; }}
  }}
}}
effect body_fx {{
  channels = 1;
  shared s {{
    channels = 1; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &body; }}; params = {{ mix = 1; gain = 1; }}; }}
    connect c0 {{ from = &input:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &dry; }}
node fx {{ effect = &body_fx; }}
connect c1 {{ from = &inst:out; to = &fx:in; }}
track tr {{ target = &inst:events; }}
pattern pat {{ length = 1/8q; note n {{ at = 0q; dur = 1/16q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
    );

    let limits = PlanLimits::song();
    let dry_art =
        compile_bundle_artifact_with_limits(&SourceBundle::new("main.maac", dry_source), &limits)
            .unwrap();
    let shared_art = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), shared_source)]),
            assets: BTreeMap::from([("ir.wav".into(), ir_wav.clone())]),
        },
        &limits,
    )
    .unwrap();
    let effect_art = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), effect_source)]),
            assets: BTreeMap::from([("ir.wav".into(), ir_wav)]),
        },
        &limits,
    )
    .unwrap();

    // Without fx.convolve/1 or audio assets, synth.convolve/1 stays on legacy V2!
    assert_eq!(shared_art.version(), 2);
    assert_eq!(effect_art.version(), 2);

    let dry_frames: Vec<f64> = render_frames(&dry_art, &limits, 1)
        .into_iter()
        .map(|f| f[0])
        .collect();
    let shared_frames = render_frames(&shared_art, &limits, 1);
    let effect_frames = render_frames(&effect_art, &limits, 1);

    let expected = direct_fir_mono(&dry_frames, &ir_f64);
    assert_eq!(shared_frames.len(), expected.len());
    assert_eq!(effect_frames.len(), expected.len());

    let mut max_err_shared = 0.0_f64;
    let mut max_err_effect = 0.0_f64;
    for i in 0..expected.len() {
        max_err_shared = max_err_shared.max((shared_frames[i][0] - expected[i]).abs());
        max_err_effect = max_err_effect.max((effect_frames[i][0] - expected[i]).abs());
        // Shared graph and effect graph produce bit-identical output.
        assert_eq!(shared_frames[i][0].to_bits(), effect_frames[i][0].to_bits());
    }
    assert!(
        max_err_shared < 1e-12,
        "synth.convolve/1 max error {max_err_shared:e} >= 1e-12"
    );
    assert!(max_err_effect < 1e-12);
}

#[test]
fn synth_convolve_validation_refuses_voice_placement_bad_rate_length_and_channels() {
    let ok_ir = wav_f32(&[1.0, 0.5, 0.25, 0.125], 1, 48_000);
    let ok_hash = sha256_digest(&ok_ir);

    // 1. Refused in voice graph (`E_CAPABILITY`).
    let in_voice = format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tempo = &t; meter = &m; output = &inst:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse ir {{ path = "ir.wav"; hash = "{ok_hash}"; }}
instrument bad {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &conv:out;
    node amp {{ type = "synth.adsr/1"; }}
    node osc {{ type = "synth.sine/1"; }}
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &ir; }}; }}
    connect c0 {{ from = &osc:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &bad; }}
"#
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), in_voice)]),
            assets: BTreeMap::from([("ir.wav".into(), ok_ir.clone())]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_CAPABILITY"),
        "expected E_CAPABILITY for voice-stage synth.convolve/1, got: {err:?}"
    );

    // 2. Non-48 kHz impulse rejected (`E_RANGE`).
    let bad_rate_ir = wav_f32(&[1.0, 0.5, 0.25, 0.125], 1, 44_100);
    let bad_rate_src = format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tempo = &t; meter = &m; output = &inst:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse ir {{ path = "ir.wav"; hash = "{}"; }}
instrument bad {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp {{ type = "synth.adsr/1"; }}
    node osc {{ type = "synth.sine/1"; }}
  }}
  shared s {{
    channels = 1; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &ir; }}; }}
    connect c0 {{ from = &input:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &bad; }}
"#,
        sha256_digest(&bad_rate_ir)
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), bad_rate_src)]),
            assets: BTreeMap::from([("ir.wav".into(), bad_rate_ir)]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_RANGE"),
        "expected E_RANGE for 44.1 kHz impulse, got: {err:?}"
    );

    // 3. Stereo IR in mono synth.convolve/1 rejected (`E_PORT_TYPE`).
    let stereo_ir = wav_f32(&[1.0, 0.5, 0.25, 0.125], 2, 48_000);
    let bad_ch_src = format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tempo = &t; meter = &m; output = &inst:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse ir {{ path = "ir.wav"; hash = "{}"; }}
instrument bad {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp {{ type = "synth.adsr/1"; }}
    node osc {{ type = "synth.sine/1"; }}
  }}
  shared s {{
    channels = 1; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &ir; }}; }}
    connect c0 {{ from = &input:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &bad; }}
"#,
        sha256_digest(&stereo_ir)
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), bad_ch_src)]),
            assets: BTreeMap::from([("ir.wav".into(), stereo_ir)]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_PORT_TYPE"),
        "expected E_PORT_TYPE for stereo IR in mono convolver, got: {err:?}"
    );

    // 4. Impulse > 8,192 frames rejected (`E_RESOURCE_LIMIT`).
    let long_ir = wav_f32(&vec![0.0_f32; 8_193], 1, 48_000);
    let too_long_src = format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tempo = &t; meter = &m; output = &inst:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
impulse ir {{ path = "ir.wav"; hash = "{}"; }}
instrument bad {{
  channels = 1;
  voice v {{
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp {{ type = "synth.adsr/1"; }}
    node osc {{ type = "synth.sine/1"; }}
  }}
  shared s {{
    channels = 1; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 1; ir = &ir; }}; }}
    connect c0 {{ from = &input:out; to = &conv:in; }}
  }}
}}
node inst {{ instrument = &bad; }}
"#,
        sha256_digest(&long_ir)
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), too_long_src)]),
            assets: BTreeMap::from([("ir.wav".into(), long_ir)]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_RESOURCE_LIMIT"),
        "expected E_RESOURCE_LIMIT for >8,192 frame impulse, got: {err:?}"
    );
}

#[test]
fn synth_convolve_asset_backed_slice_and_mono_broadcast_work_in_library() {
    // Packed 2-IR atlas: frames [0..64) and [64..320) (256 frames -> crosses head + stage 1).
    let mut atlas = vec![0.0_f32; 320];
    atlas[0] = 1.0;
    for k in 0..256 {
        atlas[64 + k] = ((-0.01 * k as f64).exp() * 0.4) as f32;
    }
    let atlas_pcm = pcm_f32le(&atlas);
    let atlas_hash = sha256_digest(&atlas_pcm);

    let lib = format!(
        r#"maac 1;
library rig {{ version = "1.0.0"; }}
asset ir_bank {{
  kind = audio; path = "bank.pcm"; hash = "{atlas_hash}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 1; frames = 320;
}}
impulse cab {{ asset = &ir_bank; slice = [64frame, 320frame]; }}
instrument stereo_cab {{
  channels = 2;
  voice v {{
    channels = 2; amplitude = &amp; output = &pan:out;
    node amp {{ type = "synth.adsr/1"; params = {{ sustain = 1; release = 10ms; }}; }}
    node osc {{ type = "synth.sine/1"; params = {{ level = 1/4; }}; }}
    node pan {{ type = "synth.pan/1"; params = {{ pan = -1/2; }}; }}
    connect c0 {{ from = &osc:out; to = &pan:in; }}
  }}
  shared s {{
    channels = 2; output = &conv:out;
    node conv {{ type = "synth.convolve/1"; config = {{ channels = 2; ir = &cab; }}; }}
    connect c1 {{ from = &input:out; to = &conv:in; }}
  }}
}}
"#
    );
    let lib_hash = sha256_digest(lib.as_bytes());
    let main = format!(
        r#"maac 1;
project p {{ score = [0q, 1/8q]; rate = 48000Hz; tail = 1/20s; tempo = &t; meter = &m; output = &g:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
import rig {{ path = "rig.maac"; hash = "{lib_hash}"; }}
node g {{ instrument = &rig.stereo_cab; }}
track tr {{ target = &g:events; }}
pattern pat {{ length = 1/8q; note n {{ at = 0q; dur = 1/16q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
    );
    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), main), ("rig.maac".into(), lib)]),
        assets: BTreeMap::from([("bank.pcm".into(), atlas_pcm)]),
    };

    // Asset-backed impulses refuse legacy V2 compile_bundle API with E_CAPABILITY.
    let legacy_err = compile_bundle_with_limits(&bundle, &PlanLimits::default()).unwrap_err();
    assert!(
        legacy_err.iter().any(|d| d.code_str() == "E_CAPABILITY"),
        "expected E_CAPABILITY for asset-backed impulse on legacy plan API, got: {legacy_err:?}"
    );

    let artifact = compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default()).unwrap();
    assert_eq!(artifact.version(), 4);
    let frames = render_frames(&artifact, &PlanLimits::default(), 1);
    assert!(frames
        .iter()
        .any(|f| f[0].abs() > 1e-3 && f[1].abs() > 1e-3));
    // Panned left -> left channel energy > right channel energy, both convolved cleanly.
    let l_energy: f64 = frames.iter().map(|f| f[0] * f[0]).sum();
    let r_energy: f64 = frames.iter().map(|f| f[1] * f[1]).sum();
    assert!(l_energy > r_energy * 2.0);
}

#[test]
fn fx_convolve_true_stereo_plan_v8_roundtrip_threads_checkpoints_and_cache() {
    // 3,200-frame true-stereo pair crossing Head + Stage 1 + Stage 2 + Stage 3.
    let ir_frames = 3_200usize;
    let mut left_pcm = Vec::with_capacity(ir_frames * 2);
    let mut right_pcm = Vec::with_capacity(ir_frames * 2);
    for k in 0..ir_frames {
        let e = (-0.0015 * k as f64).exp() * 0.2;
        left_pcm.push((e * (0.11 * k as f64).cos()) as f32); // LL
        left_pcm.push((e * (0.07 * k as f64).sin() * 0.4) as f32); // LR (crossfeed!)
        right_pcm.push((e * (0.09 * k as f64).sin() * 0.3) as f32); // RL
        right_pcm.push((e * (0.13 * k as f64).cos()) as f32); // RR
    }
    let left_bytes = pcm_f32le(&left_pcm);
    let right_bytes = pcm_f32le(&right_pcm);
    let left_hash = sha256_digest(&left_bytes);
    let right_hash = sha256_digest(&right_bytes);

    let make_source = |note_pitch: &str, tail: &str| {
        format!(
            r#"maac 1;
project p {{
  score = [0q, 1/4q];
  rate = 48000Hz;
  tail = {tail};
  tempo = &t;
  meter = &m;
  output = &hall:out;
  requires = ["maac.production/1"];
}}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset hall_l {{
  kind = audio; path = "hall_l.pcm"; hash = "{left_hash}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = {ir_frames};
}}
asset hall_r {{
  kind = audio; path = "hall_r.pcm"; hash = "{right_hash}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = {ir_frames};
}}
node src {{ type = "core.sine/1"; params = {{ attack = 0s; release = 10ms; level = 1/2; }}; }}
node pan {{ type = "core.pan/1"; params = {{ pan = -1; }}; }}
node hall {{
  type = "fx.convolve/1";
  config = {{
    channels = 2;
    ir_left = &hall_l;
    ir_right = &hall_r;
    slice_left = [0frame, 3000frame];
    slice_right = [0frame, 3000frame];
    predelay = 10ms;
  }};
  params = {{ mix = 1; gain = -6dB; }};
}}
connect c0 {{ from = &src:out; to = &pan:in; }}
connect c1 {{ from = &pan:out; to = &hall:in; }}
track tr {{ target = &src:events; }}
pattern pat {{ length = 1/4q; note a {{ at = 0q; dur = 1/8q; pitch = {note_pitch}; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
        )
    };

    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), make_source("A4", "1/10s"))]),
        assets: BTreeMap::from([
            ("hall_l.pcm".into(), left_bytes.clone()),
            ("hall_r.pcm".into(), right_bytes.clone()),
        ]),
    };

    let limits = PlanLimits::song();
    let artifact = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
    assert_eq!(artifact.version(), 8);

    // PlanV8 JSON wire roundtrip is byte-identical.
    let wire = artifact.to_json_with_limits(&limits).unwrap();
    let reloaded = PlanArtifact::from_json_with_limits(&wire, &limits).unwrap();
    assert_eq!(reloaded.version(), 8);
    assert_eq!(reloaded.to_json_with_limits(&limits).unwrap(), wire);

    // Changing version to 7 must fail with E_VERSION.
    let mut v7_val: serde_json::Value = serde_json::from_slice(&wire).unwrap();
    v7_val["version"] = serde_json::json!(7);
    let v7_bytes = serde_json::to_vec(&v7_val).unwrap();
    assert!(PlanArtifact::from_json_with_limits(&v7_bytes, &limits).is_err());

    // Exact determinism: 1 thread vs 4 threads, repeated runs.
    let r1 = render_frames(&artifact, &limits, 1);
    let r4 = render_frames(&artifact, &limits, 4);
    assert_eq!(r1.len(), r4.len());
    for (a, b) in r1.iter().zip(&r4) {
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }

    // Hard-left input (`pan = -1`) must produce nonzero right-channel output
    // via the true-stereo L->R crossfeed path, after the 480-frame (10 ms) predelay!
    for frame in &r1[..480] {
        assert_eq!(frame[0], 0.0, "predelay must silence first 480 wet frames");
        assert_eq!(frame[1], 0.0);
    }
    let right_crossfeed_peak = r1[480..].iter().map(|f| f[1].abs()).fold(0.0_f64, f64::max);
    assert!(
        right_crossfeed_peak > 1e-3,
        "expected true-stereo L->R crossfeed after predelay, got peak {right_crossfeed_peak}"
    );

    // Checkpoint resume mid-tail is bit-for-bit identical via RenderSession,
    // and editing a later note reuses the cached PreparedIr cleanly.
    let mut session = RenderSession::new(&artifact, &limits, SessionPolicy::new(1_024)).unwrap();
    let total_frames = artifact.output().total_frames;
    let mut full = Vec::new();
    session
        .render(0, total_frames, |frame| {
            full.push(frame.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(full.len(), r1.len());
    for (a, b) in full.iter().zip(&r1) {
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }

    // Edit note pitch -> triggers re-render using the same session (CompiledResources IR cache).
    let edited_bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), make_source("C5", "1/10s"))]),
        assets: BTreeMap::from([
            ("hall_l.pcm".into(), left_bytes.clone()),
            ("hall_r.pcm".into(), right_bytes.clone()),
        ]),
    };
    let edited_art = compile_bundle_artifact_with_limits(&edited_bundle, &limits).unwrap();
    let edited_ref = render_frames(&edited_art, &limits, 1);
    session.update(&edited_art);
    let mut edited_session_out = Vec::new();
    session
        .render(0, edited_art.output().total_frames, |frame| {
            edited_session_out.push(frame.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(edited_session_out.len(), edited_ref.len());
    for (a, b) in edited_session_out.iter().zip(&edited_ref) {
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }

    // Checkpoint restore on a mid-tail frame (frame 2048) matches full render bit-for-bit.
    let mut eng = DspEngine::new_artifact_with_limits(&artifact, &limits).unwrap();
    let checkpoints = eng.render_with_checkpoints(1_024, |_| Ok(())).unwrap();
    let cp = checkpoints
        .iter()
        .find(|c| c.frame() == 2_048)
        .expect("checkpoint at 2048");
    let mut resumed = DspEngine::new_artifact_with_limits(&artifact, &limits).unwrap();
    resumed.restore_from(cp).unwrap();
    let mut tail_out = Vec::new();
    resumed
        .render_span(
            maac::dsp::RenderSpan {
                start: 2_048,
                end: artifact.output().total_frames,
            },
            |frame| {
                tail_out.push(frame.to_vec());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(tail_out.len(), r1.len() - 2_048);
    for (a, b) in tail_out.iter().zip(&r1[2_048..]) {
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }
}

#[test]
fn fx_convolve_validation_refuses_missing_capability_conflict_and_ir_cell_limit() {
    let ir_pcm = pcm_f32le(&vec![0.5_f32; 512]);
    let ir_hash = sha256_digest(&ir_pcm);

    // 1. Missing requires = ["maac.production/1"] -> E_CAPABILITY.
    let no_req = format!(
        r#"maac 1;
project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &c:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir {{ kind = audio; path = "ir.pcm"; hash = "{ir_hash}"; format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 1; frames = 512; }}
node s {{ type = "core.sine/1"; }}
node c {{ type = "fx.convolve/1"; config = {{ channels = 1; ir = &ir; }}; }}
connect c0 {{ from = &s:out; to = &c:in; }}
"#
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), no_req)]),
            assets: BTreeMap::from([("ir.pcm".into(), ir_pcm.clone())]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_CAPABILITY"),
        "expected E_CAPABILITY without maac.production/1, got: {err:?}"
    );

    // 2. Mutually exclusive ir + ir_left/ir_right -> E_CONFLICT.
    let stereo_pcm = pcm_f32le(&vec![0.25_f32; 256 * 2]);
    let stereo_hash = sha256_digest(&stereo_pcm);
    let conflict = format!(
        r#"maac 1;
project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &c:out; requires = ["maac.production/1"]; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir {{ kind = audio; path = "ir.pcm"; hash = "{stereo_hash}"; format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = 256; }}
node s {{ type = "core.sine/1"; }}
node p0 {{ type = "core.pan/1"; }}
node c {{ type = "fx.convolve/1"; config = {{ channels = 2; ir = &ir; ir_left = &ir; ir_right = &ir; }}; }}
connect c0 {{ from = &s:out; to = &p0:in; }}
connect c1 {{ from = &p0:out; to = &c:in; }}
"#
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), conflict)]),
            assets: BTreeMap::from([("ir.pcm".into(), stereo_pcm.clone())]),
        },
        &PlanLimits::default(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_CONFLICT"),
        "expected E_CONFLICT for ir + ir_left/ir_right, got: {err:?}"
    );

    // 3. Tight max_convolution_ir_cells limit -> E_RESOURCE_LIMIT.
    let valid = format!(
        r#"maac 1;
project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &c:out; requires = ["maac.production/1"]; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir {{ kind = audio; path = "ir.pcm"; hash = "{stereo_hash}"; format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = 256; }}
node s {{ type = "core.sine/1"; }}
node p0 {{ type = "core.pan/1"; }}
node c {{ type = "fx.convolve/1"; config = {{ channels = 2; ir = &ir; }}; }}
connect c0 {{ from = &s:out; to = &p0:in; }}
connect c1 {{ from = &p0:out; to = &c:in; }}
"#
    );
    let tight_limits = PlanLimits {
        max_convolution_ir_cells: 500, // 256 * 2 = 512 > 500
        ..PlanLimits::default()
    };
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), valid)]),
            assets: BTreeMap::from([("ir.pcm".into(), stereo_pcm)]),
        },
        &tight_limits,
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code_str() == "E_RESOURCE_LIMIT"),
        "expected E_RESOURCE_LIMIT for max_convolution_ir_cells, got: {err:?}"
    );
}

#[test]
fn analyze_warns_when_connected_fx_convolve_exceeds_project_tail() {
    // 24,000-frame (0.5 s) IR + 100 ms predelay = 0.6 s needed.
    let ir_frames = 24_000usize;
    let mut ir = vec![0.0_f32; ir_frames];
    ir[0] = 0.5;
    ir[1_000] = 0.25;
    let ir_bytes = pcm_f32le(&ir);
    let ir_hash = sha256_digest(&ir_bytes);

    let make = |tail: &str| {
        let src = format!(
            r#"maac 1;
project p {{
  score = [0q, 1/2q];
  rate = 48000Hz;
  tail = {tail};
  tempo = &t;
  meter = &m;
  output = &hall:out;
  requires = ["maac.production/1"];
}}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir {{
  kind = audio; path = "ir.pcm"; hash = "{ir_hash}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 1; frames = {ir_frames};
}}
node s {{ type = "core.sine/1"; }}
node hall {{
  type = "fx.convolve/1";
  config = {{ channels = 1; ir = &ir; predelay = 100ms; }};
  params = {{ mix = 1; gain = 0dB; }};
}}
connect c0 {{ from = &s:out; to = &hall:in; }}
track tr {{ target = &s:events; }}
pattern pat {{ length = 1/2q; note n {{ at = 0q; dur = 1/4q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
        );
        SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src)]),
            assets: BTreeMap::from([("ir.pcm".into(), ir_bytes.clone())]),
        }
    };

    let limits = PlanLimits::song();
    // Short tail (0.2 s < 0.6 s) -> emits non-fatal `convolve_tail_clipped` warning.
    let short_art = compile_bundle_artifact_with_limits(&make("200ms"), &limits).unwrap();
    let short_report =
        analyze_artifact(&short_art, None, &AnalyzeOptions::default(), &limits).unwrap();
    assert!(
        short_report
            .findings
            .iter()
            .any(|f| f.kind == "convolve_tail_clipped"
                && f.severity == "warning"
                && f.source == "hall:out"),
        "expected convolve_tail_clipped finding, got: {:?}",
        short_report.findings
    );

    // Sufficient tail (0.6 s == 0.6 s) -> no `convolve_tail_clipped` warning.
    let ok_art = compile_bundle_artifact_with_limits(&make("600ms"), &limits).unwrap();
    let ok_report = analyze_artifact(&ok_art, None, &AnalyzeOptions::default(), &limits).unwrap();
    assert!(
        !ok_report
            .findings
            .iter()
            .any(|f| f.kind == "convolve_tail_clipped"),
        "unexpected convolve_tail_clipped finding when tail is sufficient: {:?}",
        ok_report.findings
    );
}

#[test]
fn fx_convolve_disk_storage_mode_matches_memory_mode_bit_for_bit() {
    let ir_frames = 1_600usize;
    let ir: Vec<f32> = (0..ir_frames * 2)
        .map(|i| ((-0.002 * (i / 2) as f64).exp() * 0.25 * (0.17 * i as f64).sin()) as f32)
        .collect();
    let ir_bytes = pcm_f32le(&ir);
    let ir_hash = sha256_digest(&ir_bytes);
    let src = format!(
        r#"maac 1;
project p {{
  score = [0q, 1/4q];
  rate = 48000Hz;
  tail = 1/20s;
  tempo = &t;
  meter = &m;
  output = &hall:out;
  requires = ["maac.production/1"];
}}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir {{
  kind = audio; path = "ir.pcm"; hash = "{ir_hash}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = {ir_frames};
}}
node s {{ type = "core.sine/1"; }}
node pan {{ type = "core.pan/1"; params = {{ pan = 1/3; }}; }}
node hall {{
  type = "fx.convolve/1";
  config = {{ channels = 2; ir = &ir; slice = [100frame, 1500frame]; predelay = 5ms; }};
  params = {{ mix = 3/4; gain = 3dB; }};
}}
connect c0 {{ from = &s:out; to = &pan:in; }}
connect c1 {{ from = &pan:out; to = &hall:in; }}
track tr {{ target = &s:events; }}
pattern pat {{ length = 1/4q; note n {{ at = 0q; dur = 1/8q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
    );
    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), src)]),
        assets: BTreeMap::from([("ir.pcm".into(), ir_bytes)]),
    };
    let limits = PlanLimits::song();
    let art = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
    let mem = render_frames(&art, &limits, 1);

    let mut disk_engine = DspEngine::new_artifact_with_limits_and_storage_mode(
        &art,
        &limits,
        maac::dsp::AudioStorageMode::Disk,
    )
    .unwrap();
    let mut disk = Vec::with_capacity(mem.len());
    disk_engine
        .render(|frame| {
            disk.push(frame.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(mem.len(), disk.len());
    for (a, b) in mem.iter().zip(&disk) {
        assert_eq!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[1].to_bits(), b[1].to_bits());
    }
}

#[test]
fn plans_without_fx_convolve_keep_pre_v8_version_and_omit_empty_impulse_fields() {
    let src = r#"maac 1;
project p { score = [0q, 1/4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &inst:out; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
instrument plain {
  channels = 1;
  voice v {
    channels = 1; amplitude = &amp; output = &osc:out;
    node amp { type = "synth.adsr/1"; }
    node osc { type = "synth.sine/1"; }
  }
}
node inst { instrument = &plain; }
"#;
    let art = compile_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", src),
        &PlanLimits::default(),
    )
    .unwrap();
    assert_eq!(art.version(), 2);
    let json = String::from_utf8(art.to_json().unwrap()).unwrap();
    assert!(
        !json.contains("\"impulses\""),
        "empty impulses must be omitted from wire JSON: {json}"
    );
    assert!(
        !json.contains("\"impulse_sources\""),
        "empty impulse_sources must be omitted from wire JSON: {json}"
    );
}
