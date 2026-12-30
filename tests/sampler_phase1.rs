//! Phase 1 acceptance tests for production sampler extensions:
//! - Single PCM atlas (`asset` in libraries, `slice`, deduplication, 1,024 slices / 1 asset)
//! - `cubic` and `sinc8` interpolation fidelity & anti-aliasing
//! - `loop_crossfade` boundary continuity and range checks
//! - Note-on `offset` (static, control, velocity-modulated, past-end silence, loop wrap)
//! - `MAX_ACTIVE_SAMPLE_LAYERS = 16` enforcement (`E_RESOURCE_LIMIT`)
//! - `N(A)` execution-view backward compatibility for `late` config/param defaults

use std::collections::BTreeMap;

use maac::bundle::{sha256_digest, SourceBundle};
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::diagnostic::DiagnosticCode;
use maac::dsp::{render_artifact_with_limits, DspEngine};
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

fn render_artifact(artifact: &maac::PlanArtifact, limits: &PlanLimits) -> Vec<f64> {
    let mut out = Vec::new();
    render_artifact_with_limits(artifact, limits, |frame| {
        out.extend_from_slice(frame);
        Ok(())
    })
    .unwrap_or_else(|e| panic!("render failed: {e:?}"));
    out
}

fn sine_pcm(frames: usize, freq_hz: f64, rate_hz: f64) -> Vec<f32> {
    (0..frames)
        .map(|i| (std::f64::consts::TAU * freq_hz * i as f64 / rate_hz).sin() as f32)
        .collect()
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
fn single_pcm_atlas_1024_samples_renders_with_one_audio_asset() {
    // Pack 1,024 distinct stereo slices (64 frames each) into ONE bank PCM file:
    // 128 keys x 8 velocity layers = 1,024 slices, 1 single AudioAsset.
    let slice_frames = 64usize;
    let num_slices = 1_024usize;
    let total_frames = slice_frames * num_slices;
    let mut bank_samples = Vec::with_capacity(total_frames * 2);
    for slice_idx in 0..num_slices {
        let l_val = ((slice_idx as f32) + 1.0) / 2048.0;
        let r_val = -l_val * 0.5;
        for _ in 0..slice_frames {
            bank_samples.push(l_val);
            bank_samples.push(r_val);
        }
    }
    let bank_bytes = pcm_f32le(&bank_samples);
    let bank_hash = sha256_digest(&bank_bytes);

    let mut lib = format!(
        "maac 1;\n\
         library atlas1024 {{ version = \"1.0.0\"; }}\n\
         asset bank {{ kind = audio; path = \"atlas.pcm\"; hash = \"{bank_hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 2; frames = {total_frames}; }}\n"
    );
    let mut zones = Vec::with_capacity(num_slices);
    for key in 0..128usize {
        for vel_layer in 0..8usize {
            let idx = key * 8 + vel_layer;
            let start = idx * slice_frames;
            let end = start + slice_frames;
            lib.push_str(&format!(
                "sample s_{idx} {{ asset = &bank; slice = [{start}frame, {end}frame]; root = key({key}); }}\n"
            ));
            let v0 = format!("{vel_layer}/8");
            let v1 = format!("{}/8", vel_layer + 1);
            zones.push(format!(
                "{{ sample = &s_{idx}; low = key({key}); high = key({key}); velocity = [{v0}, {v1}]; }}"
            ));
        }
    }
    lib.push_str(&format!(
        "instrument piano {{\n\
           channels = 2;\n\
           voice v {{\n\
             channels = 2; amplitude = &amp; output = &smp:out;\n\
             node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; release = 1ms; }}; }}\n\
             node smp {{ type = \"synth.sample/1\"; config = {{ channels = 2; interpolation = cubic; zones = [\n\
               {}\n\
             ]; }}; }}\n\
           }}\n\
         }}\n",
        zones.join(",\n")
    ));
    let lib_hash = sha256_digest(lib.as_bytes());

    let song = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/4q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         import a {{ path = \"lib/atlas.maac\"; hash = \"{lib_hash}\"; }}\n\
         node k {{ instrument = &a.piano; }}\n\
         pattern pat {{ length = 1/4q;\n\
           note n1 {{ at = 0q; dur = 1/16q; pitch = key(60); velocity = 5/16; }}\n\
           note n2 {{ at = 1/8q; dur = 1/16q; pitch = key(100); velocity = 15/16; }}\n\
         }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );

    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), song), ("lib/atlas.maac".into(), lib)]),
        assets: BTreeMap::from([("lib/atlas.pcm".into(), bank_bytes)]),
    };
    let limits = PlanLimits::song();
    let artifact = compile_bundle_artifact_with_limits(&bundle, &limits)
        .unwrap_or_else(|e| panic!("1024-slice atlas compile failed: {e:?}"));

    let wire: serde_json::Value =
        serde_json::from_slice(&artifact.to_json_with_limits(&limits).unwrap()).unwrap();
    let audio_assets = wire["audio_assets"].as_array().unwrap();
    assert_eq!(
        audio_assets.len(),
        1,
        "expected 1 shared backing AudioAsset"
    );
    assert_eq!(audio_assets[0]["id"], "__lib_asset_0");
    assert_eq!(
        wire["instruments"]["samples"].as_array().unwrap().len(),
        1_024
    );

    let audio = render_artifact(&artifact, &limits);
    // Note 1: key 60, vel 5/16 = 2.5/8 -> vel_layer 2 -> slice idx = 60*8 + 2 = 482.
    let expected_l1 = f64::from((482.0f32 + 1.0) / 2048.0) * (5.0 / 16.0);
    let expected_r1 = -expected_l1 * 0.5;
    assert!((audio[10 * 2] - expected_l1).abs() < 1e-6);
    assert!((audio[10 * 2 + 1] - expected_r1).abs() < 1e-6);

    // Note 2 starts at 1/8q = 3000 frames at 120bpm/48kHz: key 100, vel 15/16 -> vel_layer 7 -> idx = 100*8 + 7 = 807.
    let start2 = 3_000usize;
    let expected_l2 = f64::from((807.0f32 + 1.0) / 2048.0) * (15.0 / 16.0);
    let expected_r2 = -expected_l2 * 0.5;
    assert!((audio[(start2 + 10) * 2] - expected_l2).abs() < 1e-6);
    assert!((audio[(start2 + 10) * 2 + 1] - expected_r2).abs() < 1e-6);
}

#[test]
fn library_private_asset_rules_deduplication_and_slice_validation() {
    let pcm = pcm_f32le(&vec![0.5f32; 256]);
    let hash = sha256_digest(&pcm);
    let limits = PlanLimits::song();

    // 1. Descriptor assets are forbidden in libraries (E_CAPABILITY).
    let desc_lib = format!(
        "maac 1;\n\
         library bad {{ version = \"1.0.0\"; }}\n\
         asset s {{ kind = descriptor; path = \"a.pcm\"; hash = \"{hash}\"; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "bad.maac".into(),
            sources: BTreeMap::from([("bad.maac".into(), desc_lib)]),
            assets: BTreeMap::from([("a.pcm".into(), pcm.clone())]),
        },
        &limits,
    )
    .expect_err("descriptor asset in library must fail");
    assert!(
        err.iter().any(|d| d.code == DiagnosticCode::Capability),
        "{err:?}"
    );

    // 2. Callers cannot reference a library's private asset via `&lib.bank`.
    let lib_a = format!(
        "maac 1;\n\
         library a {{ version = \"1.0.0\"; }}\n\
         asset bank {{ kind = audio; path = \"shared.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 256; }}\n\
         sample s {{ asset = &bank; slice = [0frame, 128frame]; root = A4; }}\n"
    );
    let lib_a_hash = sha256_digest(lib_a.as_bytes());
    let leak_song = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         import a {{ path = \"a.maac\"; hash = \"{lib_a_hash}\"; }}\n\
         sample stolen {{ asset = &a.bank; root = A4; }}\n\
         node k {{ type = \"core.sine/1\"; config = {{ voices = 1; }}; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([
                ("main.maac".into(), leak_song),
                ("a.maac".into(), lib_a.clone()),
            ]),
            assets: BTreeMap::from([("shared.pcm".into(), pcm.clone())]),
        },
        &limits,
    )
    .expect_err("referencing private library asset must fail");
    assert!(
        err.iter().any(|d| d.code == DiagnosticCode::Reference),
        "{err:?}"
    );

    // 3. Two libraries pinning the same PCM bank deduplicate to 1 plan AudioAsset.
    let lib_b = format!(
        "maac 1;\n\
         library b {{ version = \"1.0.0\"; }}\n\
         asset bank_b {{ kind = audio; path = \"shared.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 256; }}\n\
         sample s {{ asset = &bank_b; slice = [128frame, 256frame]; root = A4; }}\n"
    );
    let lib_b_hash = sha256_digest(lib_b.as_bytes());
    let dedup_song = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         import a {{ path = \"a.maac\"; hash = \"{lib_a_hash}\"; }}\n\
         import b {{ path = \"b.maac\"; hash = \"{lib_b_hash}\"; }}\n\
         instrument dual {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
           node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
           node smp {{ type = \"synth.sample/1\"; config = {{ zones = [\n\
             {{ sample = &a.s; low = key(0); high = key(60); }},\n\
             {{ sample = &b.s; low = key(61); high = key(127); }}\n\
           ]; }}; }}\n\
         }} }}\n\
         node k {{ instrument = &dual; }}\n\
         pattern pat {{ length = 1/4q; note n {{ at = 0q; dur = 1/8q; pitch = A4; }} }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );
    let artifact = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([
                ("main.maac".into(), dedup_song),
                ("a.maac".into(), lib_a.clone()),
                ("b.maac".into(), lib_b),
            ]),
            assets: BTreeMap::from([("shared.pcm".into(), pcm.clone())]),
        },
        &limits,
    )
    .expect("deduplicated library bank compiles");
    let wire: serde_json::Value = serde_json::from_slice(&artifact.to_json().unwrap()).unwrap();
    assert_eq!(wire["audio_assets"].as_array().unwrap().len(), 1);

    // 4. Out-of-bounds slice and slice-relative loop fail with E_RANGE.
    for bad_fields in [
        "slice = [128frame, 128frame]; root = A4;",
        "slice = [0frame, 257frame]; root = A4;",
        "slice = [100frame, 200frame]; loop = [0frame, 101frame]; root = A4;",
    ] {
        let bad = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset bank {{ kind = audio; path = \"shared.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 256; }}\n\
             sample s {{ asset = &bank; {bad_fields} }}\n\
             node k {{ type = \"core.sine/1\"; config = {{ voices = 1; }}; }}\n"
        );
        let err = compile_bundle_artifact_with_limits(
            &SourceBundle {
                entry: "main.maac".into(),
                sources: BTreeMap::from([("main.maac".into(), bad)]),
                assets: BTreeMap::from([("shared.pcm".into(), pcm.clone())]),
            },
            &limits,
        )
        .expect_err("invalid slice/loop must fail");
        assert!(
            err.iter().any(|d| d.code == DiagnosticCode::Range),
            "{bad_fields}: {err:?}"
        );
    }
}

#[test]
fn cubic_and_sinc8_improve_hf_fidelity_and_suppress_pitch_up_aliasing() {
    let rate = 48_000.0;
    let frames = 8_192usize;
    let limits = PlanLimits::song();

    let run_mode = |samples: &[f32], interp: &str, pitch_midi: u8| -> Vec<f64> {
        let bytes = pcm_f32le(samples);
        let hash = sha256_digest(&bytes);
        let src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset tone {{ kind = audio; path = \"tone.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {frames}; }}\n\
             sample s {{ asset = &tone; root = key(69); }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ interpolation = {interp}; zones = [{{ sample = &s; low = key(0); high = key(127); }}]; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n\
             pattern pat {{ length = 1/4q; note n {{ at = 0q; dur = 1/8q; pitch = key({pitch_midi}); velocity = 1; }} }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        );
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src)]),
            assets: BTreeMap::from([("tone.pcm".into(), bytes)]),
        };
        let artifact = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        render_artifact(&artifact, &limits)
    };

    // Part A: 7,000 Hz sine pitched up +5 semitones (step = 2^(5/12) ≈ 1.3348,
    // target fundamental ≈ 9,343.88 Hz). Linear interpolation suffers heavy HF
    // droop compared to cubic.
    let tone_hf = sine_pcm(frames, 7_000.0, rate);
    let target_hz = 7_000.0 * 2.0_f64.powf(5.0 / 12.0);
    let out_lin = run_mode(&tone_hf, "linear", 74);
    let out_cub = run_mode(&tone_hf, "cubic", 74);
    let window = 100..2100;
    let mag_lin = dft_magnitude(&out_lin[window.clone()], target_hz, rate);
    let mag_cub = dft_magnitude(&out_cub[window.clone()], target_hz, rate);
    assert!(
        (1.0 - mag_cub).abs() < (1.0 - mag_lin).abs() * 0.25,
        "cubic should preserve HF amplitude much better than linear: linear={mag_lin:.5}, cubic={mag_cub:.5}"
    );

    // Part B: 15,000 Hz sine pitched up +12 semitones (step = 2.0 -> 30 kHz >
    // 24 kHz Nyquist, folding back to 18 kHz). Sinc8's band-limited kernel
    // suppresses the folded 18 kHz alias by > 20 dB relative to linear.
    let tone_alias = sine_pcm(frames, 15_000.0, rate);
    let alias_lin = run_mode(&tone_alias, "linear", 81);
    let alias_sinc = run_mode(&tone_alias, "sinc8", 81);
    let fold_lin = dft_magnitude(&alias_lin[window.clone()], 18_000.0, rate);
    let fold_sinc = dft_magnitude(&alias_sinc[window], 18_000.0, rate);
    assert!(
        fold_sinc < fold_lin * 0.1,
        "sinc8 must suppress folded alias by >20 dB: linear={fold_lin:.5}, sinc8={fold_sinc:.5}"
    );
}

#[test]
fn loop_crossfade_smooths_discontinuous_loop_boundary_and_checks_bounds() {
    // Construct a waveform where pre-loop [80..100) ramps up into +0.8 at 100,
    // while [100..200) ramps linearly down from +0.8 to -0.8 (a 1.6 jump at wrap).
    let frames = 256usize;
    let mut wave = vec![0.0f32; frames];
    for (i, sample) in wave.iter_mut().enumerate().take(100) {
        *sample = 0.8 * (i as f32 / 100.0);
    }
    for (offset, sample) in wave[100..200].iter_mut().enumerate() {
        let t = offset as f32 / 100.0;
        *sample = 0.8 - 1.6 * t;
    }
    let bytes = pcm_f32le(&wave);
    let hash = sha256_digest(&bytes);
    let limits = PlanLimits::song();

    let render_xfade = |xfade_clause: &str, interp: &str, fade_shape: &str| -> Vec<f64> {
        let src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/8q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset w {{ kind = audio; path = \"w.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {frames}; }}\n\
             sample s {{ asset = &w; root = A4; loop = [100frame, 200frame]; {xfade_clause} }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ fade_shape = {fade_shape}; interpolation = {interp}; zones = [{{ sample = &s; low = key(0); high = key(127); }}]; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n\
             pattern pat {{ length = 1/8q; note n {{ at = 0q; dur = 1/8q; pitch = A4; velocity = 1; }} }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        );
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src)]),
            assets: BTreeMap::from([("w.pcm".into(), bytes.clone())]),
        };
        let artifact = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        render_artifact(&artifact, &limits)
    };

    let max_jump = |buf: &[f64]| -> f64 {
        buf[150..450]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f64, f64::max)
    };
    let raw_jump = max_jump(&render_xfade("", "linear", "linear"));
    assert!(
        raw_jump > 1.5,
        "raw loop jump should be ~1.6, got {raw_jump}"
    );

    for interp in ["linear", "cubic", "sinc8"] {
        for fade_shape in ["linear", "equal_power"] {
            let smooth = render_xfade("loop_crossfade = 20frame;", interp, fade_shape);
            let jump = max_jump(&smooth);
            assert!(
                jump < 0.15,
                "loop_crossfade ({interp}/{fade_shape}) failed to eliminate click: jump={jump}"
            );
        }
    }

    // Invalid loop_crossfade bounds fail with E_RANGE.
    for bad_sample in [
        "sample s { asset = &w; root = A4; loop_crossfade = 4frame; }",
        "sample s { asset = &w; root = A4; loop = [10frame, 100frame]; loop_crossfade = 11frame; }",
        "sample s { asset = &w; root = A4; loop = [100frame, 140frame]; loop_crossfade = 21frame; }",
    ] {
        let src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/8q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset w {{ kind = audio; path = \"w.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {frames}; }}\n\
             {bad_sample}\n\
             node k {{ type = \"core.sine/1\"; config = {{ voices = 1; }}; }}\n"
        );
        let err = compile_bundle_artifact_with_limits(
            &SourceBundle {
                entry: "main.maac".into(),
                sources: BTreeMap::from([("main.maac".into(), src)]),
                assets: BTreeMap::from([("w.pcm".into(), bytes.clone())]),
            },
            &limits,
        )
        .expect_err("invalid loop_crossfade must fail");
        assert!(
            err.iter().any(|d| d.code == DiagnosticCode::Range),
            "{bad_sample}: {err:?}"
        );
    }
}

#[test]
fn note_on_offset_supports_static_velocity_modulation_past_end_silence_and_loop_wrap() {
    let frames = 1_000usize;
    let ramp: Vec<f32> = (0..frames).map(|i| i as f32 / 1_000.0).collect();
    let bytes = pcm_f32le(&ramp);
    let hash = sha256_digest(&bytes);
    let limits = PlanLimits::song();

    // Velocity modulates offset by +10ms (480 frames at 48 kHz), with base 5ms (240 frames).
    // Soft note (vel = 0.25): offset = 5ms + 2.5ms = 7.5ms = frame 360.
    // Loud note (vel = 0.75): offset = 5ms + 7.5ms = 12.5ms = frame 600.
    let src = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/2q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset r {{ kind = audio; path = \"r.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {frames}; }}\n\
         sample unlooped {{ asset = &r; root = A4; }}\n\
         sample looped {{ asset = &r; root = A4; loop = [200frame, 400frame]; }}\n\
         instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
           node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
           node vel {{ type = \"synth.velocity/1\"; }}\n\
           node smp {{ type = \"synth.sample/1\"; config = {{ zones = [\n\
             {{ sample = &unlooped; low = key(69); high = key(69); }},\n\
             {{ sample = &looped; low = key(70); high = key(70); }}\n\
           ]; }}; params = {{ offset = 5ms; }}; }}\n\
           modulate skip {{ from = &vel:out; to = &smp.params.offset; depth = 10ms; }}\n\
         }} }}\n\
         node k {{ instrument = &inst; }}\n\
         pattern pat {{ length = 1/2q;\n\
           note soft {{ at = 0q; dur = 1/16q; pitch = key(69); velocity = 1/4; }}\n\
           note loud {{ at = 1/8q; dur = 1/16q; pitch = key(69); velocity = 3/4; }}\n\
           note wrap {{ at = 1/4q; dur = 1/16q; pitch = key(70); velocity = 1; }}\n\
         }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );
    let artifact = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src)]),
            assets: BTreeMap::from([("r.pcm".into(), bytes.clone())]),
        },
        &limits,
    )
    .unwrap();
    let audio = render_artifact(&artifact, &limits);

    // soft: frame 0 -> ramp[360] * 0.25
    assert!((audio[0] - f64::from(ramp[360]) * 0.25).abs() < 1e-6);
    // loud: starts at 1/8q = 3,000 frames -> ramp[600] * 0.75
    assert!((audio[3_000] - f64::from(ramp[600]) * 0.75).abs() < 1e-6);
    // wrap: starts at 1/4q = 6,000 frames, offset = 15ms = 720 frames on loop [200, 400):
    // 200 + (720 - 200) % 200 = 200 + 120 = 320.
    assert!((audio[6_000] - f64::from(ramp[320])).abs() < 1e-6);

    // Past-end offset on unlooped sample renders exact silence cleanly.
    let past_end_src = format!(
        "maac 1;\n\
         project p {{ score = [0q, 1/8q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
         tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter m {{ points = [(0q, 4, 4)]; }}\n\
         asset r {{ kind = audio; path = \"r.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = {frames}; }}\n\
         sample unlooped {{ asset = &r; root = A4; }}\n\
         instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
           node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
           node smp {{ type = \"synth.sample/1\"; config = {{ zones = [{{ sample = &unlooped; low = key(0); high = key(127); }}]; }}; params = {{ offset = 1s; }}; }}\n\
         }} }}\n\
         node k {{ instrument = &inst; }}\n\
         pattern pat {{ length = 1/8q; note n {{ at = 0q; dur = 1/8q; pitch = A4; velocity = 1; }} }}\n\
         track t {{ target = &k:events; }}\n\
         place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
    );
    let past_artifact = compile_bundle_artifact_with_limits(
        &SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), past_end_src)]),
            assets: BTreeMap::from([("r.pcm".into(), bytes)]),
        },
        &limits,
    )
    .unwrap();
    let silent = render_artifact(&past_artifact, &limits);
    assert!(silent.iter().all(|&v| v == 0.0));
}

#[test]
fn max_active_sample_layers_allows_16_and_refuses_17_with_resource_limit() {
    let bytes = pcm_f32le(&vec![0.05f32; 128]);
    let hash = sha256_digest(&bytes);
    let limits = PlanLimits::song();

    let run = |layer_count: usize| {
        let zones = vec!["{ sample = &s; low = key(0); high = key(127); }"; layer_count].join(", ");
        let src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/16q]; rate = 48000Hz; tail = 0s; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset w {{ kind = audio; path = \"w.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 128; }}\n\
             sample s {{ asset = &w; root = A4; }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ zones = [{zones}]; }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n\
             pattern pat {{ length = 1/16q; note n {{ at = 0q; dur = 1/16q; pitch = A4; velocity = 1; }} }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        );
        let artifact = compile_bundle_artifact_with_limits(
            &SourceBundle {
                entry: "main.maac".into(),
                sources: BTreeMap::from([("main.maac".into(), src)]),
                assets: BTreeMap::from([("w.pcm".into(), bytes.clone())]),
            },
            &limits,
        )
        .unwrap();
        let mut engine = DspEngine::new_artifact_with_limits(&artifact, &limits).unwrap();
        engine.render(|_| Ok(()))
    };

    assert!(run(16).is_ok(), "16 active layers must succeed");
    let err = run(17).expect_err("17 active layers must fail");
    assert_eq!(err.code(), "E_RESOURCE_LIMIT", "{err:?}");
}

#[test]
fn late_sample_defaults_leave_execution_view_unchanged() {
    let bytes = pcm_f32le(&vec![0.25f32; 256]);
    let hash = sha256_digest(&bytes);

    let make_doc = |sample_extra: &str, config_extra: &str, params_extra: &str| {
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             asset w {{ kind = audio; path = \"w.pcm\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = 48000Hz; channels = 1; frames = 256; }}\n\
             sample s {{ asset = &w; root = A4; loop = [64frame, 192frame]; {sample_extra} }}\n\
             instrument inst {{ channels = 1; voice v {{ channels = 1; amplitude = &amp; output = &smp:out;\n\
               node amp {{ type = \"synth.adsr/1\"; params = {{ sustain = 1; }}; }}\n\
               node smp {{ type = \"synth.sample/1\"; config = {{ {config_extra} zones = [{{ sample = &s; low = key(0); high = key(127); }}]; }}; params = {{ level = 1; {params_extra} }}; }}\n\
             }} }}\n\
             node k {{ instrument = &inst; }}\n"
        )
    };

    let exec_of = |src: String| {
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources: BTreeMap::from([("main.maac".into(), src.clone())]),
            assets: BTreeMap::from([("w.pcm".into(), bytes.clone())]),
        };
        let resolved = bundle.resolve().unwrap();
        let libs = LibrarySet::resolve(&resolved).unwrap();
        let ast = parse(&src).unwrap().to_syntax_json_value();
        let ctx = NormalizationContext::new(&ast, "main.maac", Some(&libs)).unwrap();
        execution_view(&normalize_document(&ctx).unwrap())
    };

    let legacy = exec_of(make_doc("", "", ""));
    let explicit_defaults = exec_of(make_doc(
        "loop_crossfade = 0frame;",
        "interpolation = linear;",
        "offset = 0s;",
    ));
    assert_eq!(legacy, explicit_defaults);

    let smp = &legacy["objects"]["inst"]["children"]["v"]["children"]["smp"]["fields"];
    assert!(smp["config"]["fields"].get("interpolation").is_none());
    assert!(smp["params"]["fields"].get("offset").is_none());
    assert!(legacy["objects"]["s"]["fields"]
        .get("loop_crossfade")
        .is_none());
}
