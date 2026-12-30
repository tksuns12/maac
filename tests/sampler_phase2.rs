//! Phase 2 acceptance tests for production sampler extensions:
//! - Deterministic round-robin (`rr_group`, `rr_index`, `rr_count`): sequential
//!   cycling without repeats, thread-count invariance (`1` vs `4`), `reset()`,
//!   and `CheckpointSet` / `RenderSession` resume bit-identity.
//! - Round-robin validation errors (`E_RANGE`).
//! - Release-trigger samples (`trigger = release`): silence while held,
//!   note-off activation driven by `release_velocity`, note-off `offset`
//!   capture, independent attack damper + long amplitude tail, and refusal of
//!   looped release samples or `on_join = crossfade`.
//! - Connected-note zone crossfade (`on_join = crossfade`, `join_fade`):
//!   smooth linear / equal-power blending, frozen departing pitch during fade,
//!   rapid consecutive joins, RR + offset on join, zero lookahead for
//!   `RenderSession` checkpoint reuse, and validation errors.
//! - `execution_view` backward compatibility for Phase 2 `late` defaults.

use std::collections::BTreeMap;

use maac::bundle::{sha256_digest, SourceBundle};
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::diagnostic::DiagnosticCode;
use maac::dsp::{DspEngine, RenderSession, Reuse, SessionPolicy};
use maac::library::LibrarySet;
use maac::normalization::{execution_view, normalize_document, NormalizationContext};
use maac::plan::PlanLimits;
use maac::syntax::parse;

fn pcm_f32le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn bits(samples: &[f64]) -> Vec<u64> {
    samples.iter().map(|s| s.to_bits()).collect()
}

fn render_with_threads(
    artifact: &maac::PlanArtifact,
    limits: &PlanLimits,
    threads: usize,
) -> Vec<f64> {
    let mut engine = DspEngine::new_artifact_with_limits(artifact, limits).unwrap();
    engine.set_render_threads(threads);
    let mut out = Vec::new();
    engine
        .render(|frame| {
            out.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    out
}

fn dft_magnitude(signal: &[f64], freq_hz: f64, rate_hz: f64) -> f64 {
    let n = signal.len() as f64;
    let mut re = 0.0;
    let mut im = 0.0;
    for (k, &x) in signal.iter().enumerate() {
        let angle = std::f64::consts::TAU * freq_hz * k as f64 / rate_hz;
        re += x * angle.cos();
        im -= x * angle.sin();
    }
    2.0 * (re * re + im * im).sqrt() / n
}

#[test]
fn round_robin_cycles_deterministically_across_threads_reset_and_checkpoints() {
    // 4 distinct DC levels for RR slots 0..4 plus a 2-slot independent group
    // stacked on top, so every note produces a unique deterministic sum:
    //   slot4: [0.10, 0.20, 0.30, 0.40]
    //   slot2: [0.01, 0.05]
    //   notes 0..5 -> 0.11, 0.25, 0.31, 0.45, 0.11
    let slice_frames = 256usize;
    let levels = [0.10f32, 0.20, 0.30, 0.40, 0.01, 0.05];
    let mut bank = Vec::with_capacity(slice_frames * levels.len());
    for &lv in &levels {
        bank.extend(std::iter::repeat_n(lv, slice_frames));
    }
    let bank_bytes = pcm_f32le(&bank);
    let bank_hash = sha256_digest(&bank_bytes);
    let total_frames = slice_frames * levels.len();

    let make_song = |last_note_vel: &str| {
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 5/4q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset bank {{ kind = audio; path = \"rr.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {total_frames}; }}\n\
             sample s0 {{ asset = &bank; slice = [0frame, 256frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             sample s1 {{ asset = &bank; slice = [256frame, 512frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             sample s2 {{ asset = &bank; slice = [512frame, 768frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             sample s3 {{ asset = &bank; slice = [768frame, 1024frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             sample b0 {{ asset = &bank; slice = [1024frame, 1280frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             sample b1 {{ asset = &bank; slice = [1280frame, 1536frame]; root = A4; loop = [16frame, 240frame]; }}\n\
             instrument kit {{\n\
               channels = 1;\n\
               voice v {{\n\
                 channels = 1; amplitude = &amp; output = &smp:out;\n\
                 node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 0s; }}; }}\n\
                 node smp {{\n\
                   type = \"synth.sample/1\";\n\
                   config = {{\n\
                     zones = [\n\
                       {{ sample = &s0; low = key(0); high = key(127); rr_group = \"main\"; rr_index = 0; rr_count = 4; }},\n\
                       {{ sample = &s1; low = key(0); high = key(127); rr_group = \"main\"; rr_index = 1; rr_count = 4; }},\n\
                       {{ sample = &s2; low = key(0); high = key(127); rr_group = \"main\"; rr_index = 2; rr_count = 4; }},\n\
                       {{ sample = &s3; low = key(0); high = key(127); rr_group = \"main\"; rr_index = 3; rr_count = 4; }},\n\
                       {{ sample = &b0; low = key(0); high = key(127); rr_group = \"body\"; rr_index = 0; rr_count = 2; }},\n\
                       {{ sample = &b1; low = key(0); high = key(127); rr_group = \"body\"; rr_index = 1; rr_count = 2; }}\n\
                     ];\n\
                   }};\n\
                 }}\n\
               }}\n\
             }}\n\
             node k {{ instrument = &kit; }}\n\
             pattern pat {{ length = 5/4q;\n\
               note n0 {{ at = 0q;   dur = 1/8q; pitch = A4; velocity = 1; }}\n\
               note n1 {{ at = 1/4q; dur = 1/8q; pitch = A4; velocity = 1; }}\n\
               note n2 {{ at = 2/4q; dur = 1/8q; pitch = A4; velocity = 1; }}\n\
               note n3 {{ at = 3/4q; dur = 1/8q; pitch = A4; velocity = 1; }}\n\
               note n4 {{ at = 4/4q; dur = 1/8q; pitch = A4; velocity = {last_note_vel}; }}\n\
             }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        )
    };

    let limits = PlanLimits::song();
    let bundle_a = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), make_song("1"))]),
        assets: BTreeMap::from([("rr.pcm".into(), bank_bytes.clone())]),
    };
    let plan_a = compile_bundle_artifact_with_limits(&bundle_a, &limits).unwrap();

    // 1. Verify exact 0 -> 1 -> 2 -> 3 -> 0 cycling (and parallel 0 -> 1 -> 0 -> 1 -> 0).
    let out_1t = render_with_threads(&plan_a, &limits, 1);
    let expected = [0.11_f64, 0.25, 0.31, 0.45, 0.11];
    for (note_idx, &exp) in expected.iter().enumerate() {
        // 1/4q = 6,000 frames at 120 bpm / 48 kHz.
        let sample = out_1t[note_idx * 6_000 + 50];
        assert!(
            (sample - exp).abs() < 1e-6,
            "note {note_idx}: expected {exp}, got {sample}"
        );
    }

    // 2. Multi-threaded render is bit-identical to single-threaded render.
    let out_4t = render_with_threads(&plan_a, &limits, 4);
    assert_eq!(bits(&out_1t), bits(&out_4t));

    // 3. DspEngine::reset() resets RR counters cleanly back to slot 0.
    let mut engine = DspEngine::new_artifact_with_limits(&plan_a, &limits).unwrap();
    let mut first_pass = Vec::new();
    engine
        .render(|frame| {
            first_pass.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    engine.reset();
    let mut second_pass = Vec::new();
    engine
        .render(|frame| {
            second_pass.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    assert_eq!(bits(&first_pass), bits(&second_pass));

    // 4. Checkpoint resume preserves RR counter state across an edit after note 3.
    let bundle_b = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), make_song("1/2"))]),
        assets: BTreeMap::from([("rr.pcm".into(), bank_bytes)]),
    };
    let plan_b = compile_bundle_artifact_with_limits(&bundle_b, &limits).unwrap();
    let cold_b = render_with_threads(&plan_b, &limits, 1);
    assert!((cold_b[4 * 6_000 + 50] - 0.11 * 0.5).abs() < 1e-6);

    let mut session = RenderSession::new(&plan_a, &limits, SessionPolicy::new(4_800)).unwrap();
    let mut initial_out = Vec::new();
    session
        .render(0, plan_a.output().total_frames, |frame| {
            initial_out.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    assert_eq!(bits(&initial_out), bits(&out_1t));

    session.update(&plan_b);
    let mut resumed_tail = Vec::new();
    let report = session
        .render(18_000, plan_b.output().total_frames, |frame| {
            resumed_tail.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    assert_eq!(report.reuse, Reuse::From(24_000));
    assert!(
        report.started_at > 0,
        "expected checkpoint resume, got started_at=0"
    );
    assert_eq!(bits(&resumed_tail), bits(&cold_b[18_000..]));
}

#[test]
fn round_robin_validation_rejects_malformed_declarations() {
    let pcm = pcm_f32le(&vec![0.5f32; 64]);
    let hash = sha256_digest(&pcm);
    let limits = PlanLimits::song();

    let cases = [
        // Unpaired rr_index without rr_count
        r#"[{ sample = &s; low = key(0); high = key(127); rr_index = 0; }]"#,
        // Unpaired rr_count without rr_index
        r#"[{ sample = &s; low = key(0); high = key(127); rr_count = 2; }]"#,
        // rr_group without rr_index/rr_count
        r#"[{ sample = &s; low = key(0); high = key(127); rr_group = "g"; }]"#,
        // rr_count below 2
        r#"[{ sample = &s; low = key(0); high = key(127); rr_index = 0; rr_count = 1; }]"#,
        // rr_count above 32
        r#"[{ sample = &s; low = key(0); high = key(127); rr_index = 0; rr_count = 33; }]"#,
        // rr_index >= rr_count
        r#"[
            { sample = &s; low = key(0); high = key(127); rr_index = 0; rr_count = 2; },
            { sample = &s; low = key(0); high = key(127); rr_index = 2; rr_count = 2; }
        ]"#,
        // Conflicting rr_count within one rr_group
        r#"[
            { sample = &s; low = key(0); high = key(127); rr_group = "g"; rr_index = 0; rr_count = 2; },
            { sample = &s; low = key(0); high = key(127); rr_group = "g"; rr_index = 1; rr_count = 3; }
        ]"#,
        // Missing slot 1 of 3
        r#"[
            { sample = &s; low = key(0); high = key(127); rr_group = "g"; rr_index = 0; rr_count = 3; },
            { sample = &s; low = key(0); high = key(127); rr_group = "g"; rr_index = 2; rr_count = 3; }
        ]"#,
        // Empty rr_group string
        r#"[
            { sample = &s; low = key(0); high = key(127); rr_group = ""; rr_index = 0; rr_count = 2; },
            { sample = &s; low = key(0); high = key(127); rr_group = ""; rr_index = 1; rr_count = 2; }
        ]"#,
        // Invalid character in rr_group
        r#"[
            { sample = &s; low = key(0); high = key(127); rr_group = "bad space"; rr_index = 0; rr_count = 2; },
            { sample = &s; low = key(0); high = key(127); rr_group = "bad space"; rr_index = 1; rr_count = 2; }
        ]"#,
    ];

    for zones in cases {
        let src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset a {{ kind = audio; path = \"a.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 64; }}\n\
             sample s {{ asset = &a; root = A4; }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ zones = {zones}; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n"
        );
        let err = compile_bundle_artifact_with_limits(
            &SourceBundle {
                entry: "main.maac".into(),
                sources: BTreeMap::from([("main.maac".into(), src)]),
                assets: BTreeMap::from([("a.pcm".into(), pcm.clone())]),
            },
            &limits,
        )
        .expect_err("malformed RR zones must fail");
        assert!(
            err.iter().any(|d| d.code == DiagnosticCode::Range),
            "zones={zones}: expected E_RANGE, got {err:?}"
        );
    }
}

#[test]
fn release_trigger_fires_at_note_off_with_release_velocity_offset_and_rejects_invalid_configs() {
    // Release soft sample: ramp 0.10 -> 0.50 over 2,400 frames so offset is observable.
    // Release hard sample: constant -0.80 over 2,400 frames.
    // Attack sample: constant +0.40 over 2,400 frames (looped).
    let frames = 2_400usize;
    let atk_pcm: Vec<f32> = vec![0.40; frames];
    let rel_soft_pcm: Vec<f32> = (0..frames)
        .map(|i| 0.10 + 0.40 * (i as f32 / frames as f32))
        .collect();
    let rel_hard_pcm: Vec<f32> = vec![-0.80; frames];

    let mut bank = Vec::with_capacity(frames * 3);
    bank.extend_from_slice(&atk_pcm);
    bank.extend_from_slice(&rel_soft_pcm);
    bank.extend_from_slice(&rel_hard_pcm);
    let bank_bytes = pcm_f32le(&bank);
    let bank_hash = sha256_digest(&bank_bytes);
    let total = frames * 3;
    let limits = PlanLimits::song();

    // Note 1: dur = 1/4q (6,000 frames), release_velocity = 1/4 (soft layer),
    //   with public control `rel_off` automated from 0s at 0q to 25ms (1,200 frames = half of 2,400)
    //   at 1/8q (before note-off at 1/4q!) so note-off captures offset = 25ms -> rel_soft starts at 0.30!
    // Note 2: at 1/2q (12,000), dur = 1/4q (off at 18,000), release_velocity = 7/8 (hard layer = -0.80).
    let src = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1q]; rate = 48000Hz; tail = 1/2s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset bank {{ kind = audio; path = \"rel.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {total}; }}\n\
         sample atk {{ asset = &bank; slice = [0frame, 2400frame]; root = A4; loop = [16frame, 2000frame]; }}\n\
         sample rsoft {{ asset = &bank; slice = [2400frame, 4800frame]; root = A4; }}\n\
         sample rhard {{ asset = &bank; slice = [4800frame, 7200frame]; root = A4; }}\n\
         instrument piano {{\n\
           channels = 1;\n\
           control rel_off {{ target = &v.rel.params.offset; default = 0s; }}\n\
           voice v {{\n\
             channels = 1; amplitude = &amp; output = &mix:out;\n\
             node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 200ms; }}; }}\n\
             node damper {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 0s; }}; }}\n\
             node smp {{ type = \"synth.sample/1\"; config = {{ zones = [{{ sample = &atk; low = key(0); high = key(127); }}]; }}; }}\n\
             node atk_g {{ type = \"synth.gain/1\"; config = {{ channels = 1; }}; params = {{ level = 0; }}; }}\n\
             connect s_to_g {{ from = &smp:out; to = &atk_g:in; }}\n\
             modulate d_env {{ from = &damper:out; to = &atk_g.params.level; depth = 1; }}\n\
             node rel {{\n\
               type = \"synth.sample/1\";\n\
               config = {{\n\
                 trigger = release;\n\
                 zones = [\n\
                   {{ sample = &rsoft; low = key(0); high = key(127); velocity = [0, 1/2]; }},\n\
                   {{ sample = &rhard; low = key(0); high = key(127); velocity = [1/2, 1]; }}\n\
                 ];\n\
               }};\n\
             }}\n\
             node mix {{ type = \"synth.mix/1\"; config = {{ channels = 1; }}; }}\n\
             connect a_to_m {{ from = &atk_g:out; to = &mix:in; }}\n\
             connect r_to_m {{ from = &rel:out; to = &mix:in; }}\n\
           }}\n\
         }}\n\
         node k {{ instrument = &piano; }}\n\
         curve off_curve {{ clock = score; points = [(0q, 0s, step), (1/8q, 25ms, step)]; }}\n\
         automation auto_off {{ target = &k.params.rel_off; curve = &off_curve; at = 0q; }}\n\
         pattern pat {{ length = 1q;\n\
           note n1 {{ at = 0q;   dur = 1/4q; pitch = A4; velocity = 1; release_velocity = 1/4; }}\n\
           note n2 {{ at = 1/2q; dur = 1/4q; pitch = A4; velocity = 1; release_velocity = 7/8; }}\n\
         }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );

    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), src)]),
        assets: BTreeMap::from([("rel.pcm".into(), bank_bytes.clone())]),
    };
    let artifact = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
    let out = render_with_threads(&artifact, &limits, 1);

    // While note 1 is held (frame 1000 < 6000): release sample is completely silent,
    // only attack sample (+0.40) sounds.
    assert!(
        (out[1_000] - 0.40).abs() < 1e-6,
        "held note should play only attack sample (+0.40), got {}",
        out[1_000]
    );
    // At note 1 release (frame 6,000): damper drops to 0 instantly, amp is at 1.0,
    // and rel_soft starts at offset = 25ms (frame 1,200 of 2,400 -> value 0.30).
    assert!(
        (out[6_000] - 0.30).abs() < 1e-4,
        "release_velocity=1/4 with note-off offset=25ms should start near +0.30, got {}",
        out[6_000]
    );
    // At note 2 release (frame 18,000): release_velocity = 7/8 selects rhard (-0.80).
    assert!(
        (out[18_000] - (-0.80)).abs() < 1e-4,
        "release_velocity=7/8 should trigger hard release layer (-0.80), got {}",
        out[18_000]
    );

    // Refusal 1: looped sample on `trigger = release` -> E_RANGE.
    let looped_rel = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset bank {{ kind = audio; path = \"rel.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {total}; }}\n\
         sample looped {{ asset = &bank; slice = [0frame, 2400frame]; root = A4; loop = [16frame, 2000frame]; }}\n\
         instrument bad {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &rel:out;\n\
           node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 100ms; }}; }}\n\
           node rel {{ type = \"synth.sample/1\"; config = {{ trigger = release; zones = [{{ sample = &looped; low = key(0); high = key(127); }}]; }}; }}\n\
         }} }}\n\
         node k {{ instrument = &bad; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), looped_rel)]),
            assets: BTreeMap::from([("rel.pcm".into(), bank_bytes.clone())]),
        },
        &limits,
    )
    .expect_err("looped release trigger must fail");
    assert!(
        err.iter().any(|d| d.code == DiagnosticCode::Range),
        "{err:?}"
    );

    // Refusal 2: `trigger = release` combined with `on_join = crossfade` -> E_RANGE.
    let bad_combo = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset bank {{ kind = audio; path = \"rel.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {total}; }}\n\
         sample unlooped {{ asset = &bank; slice = [2400frame, 4800frame]; root = A4; }}\n\
         instrument bad {{ channels = 1; voice v {{ channels = 1; connected = true; amplitude = &amp; output = &rel:out;\n\
           node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 100ms; }}; }}\n\
           node rel {{ type = \"synth.sample/1\"; config = {{ trigger = release; on_join = crossfade; zones = [{{ sample = &unlooped; low = key(0); high = key(127); }}]; }}; }}\n\
         }} }}\n\
         node k {{ instrument = &bad; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), bad_combo)]),
            assets: BTreeMap::from([("rel.pcm".into(), bank_bytes)]),
        },
        &limits,
    )
    .expect_err("trigger=release + on_join=crossfade must fail");
    assert!(
        err.iter().any(|d| d.code == DiagnosticCode::Range),
        "{err:?}"
    );
}

#[test]
fn on_join_crossfade_blends_zones_freezes_old_pitch_and_keeps_zero_lookahead() {
    // Part A: Exact DC crossfade verification for linear and equal_power shapes,
    // plus rapid consecutive joins mid-crossfade, plus zero-lookahead checkpoint reuse.
    let frames = 4_800usize;
    let mut bank = Vec::with_capacity(frames * 2);
    bank.extend(std::iter::repeat_n(0.8f32, frames)); // low zone (C4)
    bank.extend(std::iter::repeat_n(-0.4f32, frames)); // high zone (G4)
    let bank_bytes = pcm_f32le(&bank);
    let bank_hash = sha256_digest(&bank_bytes);
    let limits = PlanLimits::song();

    let build_dc_song = |fade_shape: &str, third_pitch: &str| {
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 1q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset bank {{ kind = audio; path = \"xf.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 9600; }}\n\
             sample lo {{ asset = &bank; slice = [0frame, 4800frame]; root = C4; loop = [16frame, 4000frame]; }}\n\
             sample hi {{ asset = &bank; slice = [4800frame, 9600frame]; root = G4; loop = [16frame, 4000frame]; }}\n\
             instrument legato {{\n\
               channels = 1;\n\
               voice v {{\n\
                 channels = 1; connected = true; amplitude = &amp; output = &smp:out;\n\
                 node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 0s; }}; }}\n\
                 node smp {{\n\
                   type = \"synth.sample/1\";\n\
                   config = {{\n\
                     fade_shape = {fade_shape};\n\
                     on_join = crossfade;\n\
                     join_fade = 20ms;\n\
                     zones = [\n\
                       {{ sample = &lo; low = key(0); high = key(63); }},\n\
                       {{ sample = &hi; low = key(64); high = key(127); }}\n\
                     ];\n\
                   }};\n\
                 }}\n\
               }}\n\
             }}\n\
             node k {{ instrument = &legato; }}\n\
             pattern pat {{ length = 1q;\n\
               note n1 {{ at = 0q;   dur = 1/4q; pitch = C4; velocity = 1; }}\n\
               note n2 {{ at = 1/4q; dur = 1/4q; pitch = G4; velocity = 1; slur = true; }}\n\
               note n3 {{ at = 1/2q; dur = 1/2q; pitch = {third_pitch}; velocity = 1; slur = true; }}\n\
             }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        )
    };

    // 1/4q = 6,000 frames; join_fade = 20ms = 960 frames.
    // Linear midpoint (frame 6,000 + 480): 0.5 * 0.8 + 0.5 * (-0.4) = +0.2.
    let plan_lin = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), build_dc_song("linear", "C4"))]),
            assets: BTreeMap::from([("xf.pcm".into(), bank_bytes.clone())]),
        },
        &limits,
    )
    .unwrap();
    let out_lin = render_with_threads(&plan_lin, &limits, 1);
    assert!((out_lin[5_999] - 0.8).abs() < 1e-6);
    assert!(
        (out_lin[6_000] - 0.8).abs() < 1e-6,
        "frame 0 of crossfade must start seamlessly at outgoing level (0.8), got {}",
        out_lin[6_000]
    );
    assert!(
        (out_lin[6_480] - 0.2).abs() < 1e-5,
        "linear midpoint expected 0.2, got {}",
        out_lin[6_480]
    );
    assert!((out_lin[6_960] - (-0.4)).abs() < 1e-6);

    // Equal-power midpoint: cos(pi/4)*0.8 + sin(pi/4)*(-0.4) = sqrt(0.5) * 0.4.
    let plan_ep = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), build_dc_song("equal_power", "C4"))]),
            assets: BTreeMap::from([("xf.pcm".into(), bank_bytes.clone())]),
        },
        &limits,
    )
    .unwrap();
    let out_ep = render_with_threads(&plan_ep, &limits, 1);
    let expected_ep = std::f64::consts::FRAC_1_SQRT_2 * (0.8 - 0.4);
    assert!(
        (out_ep[6_480] - expected_ep).abs() < 1e-5,
        "equal_power midpoint expected {expected_ep}, got {}",
        out_ep[6_480]
    );

    // Zero-lookahead checkpoint reuse check: editing n3 at 1/2q (frame 12,000)
    // keeps checkpoints right up to frame 12,000 (not pulled back by 500ms!).
    let plan_lin_edited = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), build_dc_song("linear", "G4"))]),
            assets: BTreeMap::from([("xf.pcm".into(), bank_bytes.clone())]),
        },
        &limits,
    )
    .unwrap();
    let cold_edited = render_with_threads(&plan_lin_edited, &limits, 1);
    let mut session = RenderSession::new(&plan_lin, &limits, SessionPolicy::new(4_800)).unwrap();
    session
        .render(0, plan_lin.output().total_frames, |_| Ok(()))
        .unwrap();
    session.update(&plan_lin_edited);
    let mut resumed = Vec::new();
    let report = session
        .render(9_600, plan_lin_edited.output().total_frames, |frame| {
            resumed.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        report.reuse,
        Reuse::From(12_000),
        "on_join = crossfade must have zero lookahead penalty"
    );
    assert_eq!(bits(&resumed), bits(&cold_edited[9_600..]));

    // Part B: Rapid consecutive joins mid-crossfade remain bounded and click-free.
    // n1 (C4 = +0.8) -> n2 (G4 = -0.4) at 1/8q (3,000) with 40ms (1,920-frame) fade,
    // then n3 (C4 = +0.8) arrives 20ms (960 frames = 1/25q) later at frame 3,960 (mid-crossfade!).
    let rapid_src = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/2q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset bank {{ kind = audio; path = \"xf.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 9600; }}\n\
         sample lo {{ asset = &bank; slice = [0frame, 4800frame]; root = C4; loop = [16frame, 4000frame]; }}\n\
         sample hi {{ asset = &bank; slice = [4800frame, 9600frame]; root = G4; loop = [16frame, 4000frame]; }}\n\
         instrument legato {{\n\
           channels = 1;\n\
           voice v {{\n\
             channels = 1; connected = true; amplitude = &amp; output = &smp:out;\n\
             node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 0s; }}; }}\n\
             node smp {{\n\
               type = \"synth.sample/1\";\n\
               config = {{\n\
                 fade_shape = linear;\n\
                 on_join = crossfade;\n\
                 join_fade = 40ms;\n\
                 zones = [\n\
                   {{ sample = &lo; low = key(0); high = key(63); }},\n\
                   {{ sample = &hi; low = key(64); high = key(127); }}\n\
                 ];\n\
               }};\n\
             }}\n\
           }}\n\
         }}\n\
         node k {{ instrument = &legato; }}\n\
         pattern pat {{ length = 1/2q;\n\
           note n1 {{ at = 0q;       dur = 1/8q;   pitch = C4; velocity = 1; }}\n\
           note n2 {{ at = 1/8q;     dur = 1/25q;  pitch = G4; velocity = 1; slur = true; }}\n\
           note n3 {{ at = 33/200q;  dur = 1/4q;   pitch = C4; velocity = 1; slur = true; }}\n\
         }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );
    let rapid_plan = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), rapid_src)]),
            assets: BTreeMap::from([("xf.pcm".into(), bank_bytes.clone())]),
        },
        &limits,
    )
    .unwrap();
    let rapid_out = render_with_threads(&rapid_plan, &limits, 1);
    // At frame 3,960 (join into n3), outgoing n2 was at u=0.5 so scaled by 0.5 -> -0.2;
    // after 1,920 frames (frame 5,880), n3 reaches +0.8 cleanly.
    assert!(
        (rapid_out[3_960] - (-0.2)).abs() < 1e-4,
        "mid-fade join start: {}",
        rapid_out[3_960]
    );
    assert!(
        (rapid_out[5_880] - 0.8).abs() < 1e-6,
        "mid-fade join end: {}",
        rapid_out[5_880]
    );
    assert!(rapid_out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));

    // Part C: Departing layer MUST keep its old pitch frozen during crossfade.
    // Play 440 Hz sine on note 1 (A4), join into A5 (880 Hz) over a 100ms
    // crossfade (4,800 frames). During the first half of the crossfade, 440 Hz
    // energy must remain strong (proving outgoing layer did NOT jump to 880 Hz).
    let sine_frames = 4_800usize;
    let sine_440: Vec<f32> = (0..sine_frames)
        .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32)
        .collect();
    let sine_silence = vec![0.0f32; sine_frames];
    let mut pitch_bank = Vec::with_capacity(sine_frames * 2);
    pitch_bank.extend_from_slice(&sine_440);
    pitch_bank.extend_from_slice(&sine_silence);
    let pitch_bytes = pcm_f32le(&pitch_bank);
    let pitch_hash = sha256_digest(&pitch_bytes);

    let pitch_src = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/2q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset bank {{ kind = audio; path = \"p.pcm\"; hash = \"{pitch_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 9600; }}\n\
         sample lo {{ asset = &bank; slice = [0frame, 4800frame]; root = A4; loop = [0frame, 4800frame]; }}\n\
         sample hi {{ asset = &bank; slice = [4800frame, 9600frame]; root = A5; loop = [0frame, 4800frame]; }}\n\
         instrument legato {{\n\
           channels = 1;\n\
           voice v {{\n\
             channels = 1; connected = true; amplitude = &amp; output = &smp:out;\n\
             node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 0s; }}; }}\n\
             node smp {{\n\
               type = \"synth.sample/1\";\n\
               config = {{\n\
                 on_join = crossfade;\n\
                 join_fade = 100ms;\n\
                 zones = [\n\
                   {{ sample = &lo; low = key(0); high = key(75); }},\n\
                   {{ sample = &hi; low = key(76); high = key(127); }}\n\
                 ];\n\
               }};\n\
             }}\n\
           }}\n\
         }}\n\
         node k {{ instrument = &legato; }}\n\
         pattern pat {{ length = 1/2q;\n\
           note n1 {{ at = 0q;   dur = 1/4q; pitch = A4; velocity = 1; }}\n\
           note n2 {{ at = 1/4q; dur = 1/4q; pitch = A5; velocity = 1; slur = true; }}\n\
         }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );
    let pitch_plan = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), pitch_src)]),
            assets: BTreeMap::from([("p.pcm".into(), pitch_bytes)]),
        },
        &limits,
    )
    .unwrap();
    let pitch_out = render_with_threads(&pitch_plan, &limits, 1);
    // Outgoing layer is fading out from frame 6,000..10,800 while incoming hi is silent.
    let fade_slice = &pitch_out[6_000..8_400];
    let mag_440 = dft_magnitude(fade_slice, 440.0, 48_000.0);
    let mag_880 = dft_magnitude(fade_slice, 880.0, 48_000.0);
    assert!(
        mag_440 > 0.5 && mag_880 < 0.05,
        "departing layer must stay frozen at 440 Hz during crossfade: mag440={mag_440:.4}, mag880={mag_880:.4}"
    );

    // Part C: Validation rejects `join_fade` when `on_join = pitch` and out-of-range `join_fade`.
    for bad_cfg in [
        "join_fade = 20ms;",
        "on_join = pitch; join_fade = 30ms;",
        "on_join = crossfade; join_fade = 0s;",
        "on_join = crossfade; join_fade = 600ms;",
    ] {
        let bad_src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset bank {{ kind = audio; path = \"xf.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 9600; }}\n\
             sample lo {{ asset = &bank; slice = [0frame, 4800frame]; root = C4; }}\n\
             instrument bad {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ {bad_cfg} zones = [{{ sample = &lo; low = key(0); high = key(127); }}]; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &bad; }}\n"
        );
        let err = compile_bundle_artifact_with_limits(
            &SourceBundle {
                entry: "main.maac".into(),
                sources: BTreeMap::from([("main.maac".into(), bad_src)]),
                assets: BTreeMap::from([("xf.pcm".into(), bank_bytes.clone())]),
            },
            &limits,
        )
        .expect_err("invalid join_fade config must fail");
        assert!(
            err.iter().any(|d| d.code == DiagnosticCode::Range),
            "bad_cfg={bad_cfg}: expected E_RANGE, got {err:?}"
        );
    }
}

#[test]
fn phase2_late_defaults_keep_execution_view_hash_identical() {
    let pcm = pcm_f32le(&vec![0.25f32; 64]);
    let hash = sha256_digest(&pcm);

    let make = |extra_cfg: &str| {
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset a {{ kind = audio; path = \"a.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 64; }}\n\
             sample s {{ asset = &a; root = A4; }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ {extra_cfg} zones = [{{ sample = &s; low = key(0); high = key(127); }}]; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n"
        )
    };

    let exec_json = |src: &str| {
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src.to_owned())]),
            assets: BTreeMap::from([("a.pcm".into(), pcm.clone())]),
        };
        let resolved = bundle.resolve().unwrap();
        let libs = LibrarySet::resolve(&resolved).unwrap();
        let doc = parse(src).unwrap().to_syntax_json_value();
        let ctx = NormalizationContext::new(&doc, "main.maac", Some(&libs)).unwrap();
        let norm = normalize_document(&ctx).unwrap();
        serde_json::to_string(&execution_view(&norm)).unwrap()
    };

    let implicit = exec_json(&make(""));
    let explicit = exec_json(&make("trigger = attack; on_join = pitch;"));
    assert_eq!(
        implicit, explicit,
        "explicit Phase 2 late defaults must leave execution_view byte-identical"
    );
}
