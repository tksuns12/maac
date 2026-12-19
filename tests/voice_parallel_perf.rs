//! Regression, bit-identity, schedule-parity, and timing tests for GitHub Issue #93:
//! voice-level parallelization inside heavy instruments and eliminating redundant
//! `DspEngine` builds per edit.

use std::path::Path;
use std::time::{Duration, Instant};

use maac::compiler::compile_bundle_artifact_with_limits;
use maac::dsp::{
    BackgroundSession, CheckpointSet, DspEngine, Playback, PlaybackConfig, PlaybackSwitch,
    RenderSession, RenderSpan, Reuse, SessionPolicy,
};
use maac::plan::PlanLimits;
use maac::{PlanArtifact, SourceBundle};

fn limits() -> PlanLimits {
    PlanLimits::song()
}

fn compile_source(source: &str) -> PlanArtifact {
    compile_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", source.to_string()),
        &limits(),
    )
    .expect("compile test source")
}

fn render_bits(plan: &PlanArtifact, threads: usize) -> (Vec<u64>, u64, usize) {
    let mut engine = DspEngine::new_artifact_with_limits(plan, &limits()).unwrap();
    engine.set_render_threads(threads);
    let mut out = Vec::new();
    engine
        .render(|frame| {
            out.extend(frame.iter().map(|sample| sample.to_bits()));
            Ok(())
        })
        .unwrap();
    (out, engine.parallel_batches(), engine.widest_batch())
}

fn render_full_f64(plan: &PlanArtifact) -> Vec<f64> {
    let mut engine = DspEngine::new_artifact_with_limits(plan, &limits()).unwrap();
    let mut out = Vec::new();
    engine
        .render(|frame| {
            out.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    out
}

fn to_bits(samples: &[f64]) -> Vec<u64> {
    samples.iter().map(|sample| sample.to_bits()).collect()
}

fn solo_modal_chord_source() -> String {
    r#"maac 1;
project p { score = [0q, 2q]; rate = 48000Hz; tail = 250ms; tempo = &clock; meter = &metre; output = &piano:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument modal_piano {
  channels = 2;
  voice v {
    channels = 2;
    amplitude = &amp;
    output = &spread:out;
    node amp { type = "synth.adsr/1"; params = { attack = 2ms; decay = 500ms; sustain = 7/10; release = 150ms; }; }
    node hammer { type = "synth.adsr/1"; params = { attack = 0s; decay = 3ms; sustain = 0; release = 1ms; }; }
    node bank { type = "synth.modal/1"; config = { modes = 48; strings = 2; }; params = { decay = 2.5s; damping = 3/5; position = 1/7; detune = 4; level = 1/5; }; }
    node spread { type = "synth.pan/1"; params = { pan = 0; }; }
    connect strike { from = &hammer:out; to = &bank:in; }
    connect to_pan { from = &bank:out; to = &spread:in; }
  }
}
node piano { instrument = &modal_piano; config = { voices = 8; }; }
pattern chord {
  length = 2q;
  note n1 { at = 0q; dur = 2q; pitch = C4; velocity = 4/5; }
  note n2 { at = 0q; dur = 2q; pitch = E4; velocity = 3/4; }
  note n3 { at = 0q; dur = 2q; pitch = G4; velocity = 39/50; }
  note n4 { at = 0q; dur = 2q; pitch = B4; velocity = 18/25; }
}
track main_track { target = &piano:events; }
place p1 { pattern = &chord; track = &main_track; at = 0q; }
"#
    .to_string()
}

fn solo_modal_8v_chord_source() -> String {
    r#"maac 1;
project p { score = [0q, 2q]; rate = 48000Hz; tail = 250ms; tempo = &clock; meter = &metre; output = &piano:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument modal_piano {
  channels = 2;
  voice v {
    channels = 2;
    amplitude = &amp;
    output = &spread:out;
    node amp { type = "synth.adsr/1"; params = { attack = 2ms; decay = 500ms; sustain = 7/10; release = 150ms; }; }
    node hammer { type = "synth.adsr/1"; params = { attack = 0s; decay = 3ms; sustain = 0; release = 1ms; }; }
    node bank { type = "synth.modal/1"; config = { modes = 48; strings = 2; }; params = { decay = 2.5s; damping = 3/5; position = 1/7; detune = 4; level = 1/10; }; }
    node spread { type = "synth.pan/1"; params = { pan = 0; }; }
    connect strike { from = &hammer:out; to = &bank:in; }
    connect to_pan { from = &bank:out; to = &spread:in; }
  }
}
node piano { instrument = &modal_piano; config = { voices = 12; }; }
pattern chord {
  length = 2q;
  note n1 { at = 0q; dur = 2q; pitch = C3; velocity = 4/5; }
  note n2 { at = 0q; dur = 2q; pitch = G3; velocity = 3/4; }
  note n3 { at = 0q; dur = 2q; pitch = C4; velocity = 39/50; }
  note n4 { at = 0q; dur = 2q; pitch = E4; velocity = 18/25; }
  note n5 { at = 0q; dur = 2q; pitch = G4; velocity = 7/10; }
  note n6 { at = 0q; dur = 2q; pitch = B4; velocity = 17/25; }
  note n7 { at = 0q; dur = 2q; pitch = D5; velocity = 13/20; }
  note n8 { at = 0q; dur = 2q; pitch = F#5; velocity = 3/5; }
}
track main_track { target = &piano:events; }
place p1 { pattern = &chord; track = &main_track; at = 0q; }
"#
    .to_string()
}

fn solo_bow_chord_source(players: u8, dur_q: &str) -> String {
    format!(
        r#"maac 1;
project p {{ score = [0q, {dur_q}]; rate = 48000Hz; tail = 100ms; tempo = &clock; meter = &metre; output = &ensemble:out; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
instrument strings {{
  channels = 2;
  voice v {{
    channels = 2;
    amplitude = &amp;
    output = &section:out;
    node amp {{ type = "synth.adsr/1"; params = {{ attack = 15ms; sustain = 1; release = 80ms; }}; }}
    node section {{ type = "synth.bow/1"; config = {{ players = {players}; body = violin; channels = 2; seed = 7; }}; params = {{ dynamics = 7/10; vibrato = 12; level = 1/4; }}; }}
  }}
}}
node ensemble {{ instrument = &strings; config = {{ voices = 8; }}; }}
pattern chord {{
  length = {dur_q};
  note n1 {{ at = 0q; dur = {dur_q}; pitch = C4; velocity = 7/10; }}
  note n2 {{ at = 0q; dur = {dur_q}; pitch = G4; velocity = 17/25; }}
  note n3 {{ at = 0q; dur = {dur_q}; pitch = E5; velocity = 13/20; }}
  note n4 {{ at = 0q; dur = {dur_q}; pitch = B5; velocity = 31/50; }}
}}
track main_track {{ target = &ensemble:events; }}
place p1 {{ pattern = &chord; track = &main_track; at = 0q; }}
"#
    )
}

fn dominant_bow_in_mix_source(players: u8) -> String {
    format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tail = 100ms; tempo = &clock; meter = &metre; output = &mix:out; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
instrument strings {{
  channels = 2;
  voice v {{
    channels = 2; amplitude = &amp; output = &section:out;
    node amp {{ type = "synth.adsr/1"; params = {{ attack = 10ms; sustain = 1; release = 60ms; }}; }}
    node section {{ type = "synth.bow/1"; config = {{ players = {players}; body = violin; channels = 2; seed = 11; }}; params = {{ level = 1/5; }}; }}
  }}
}}
instrument pad_synth {{
  channels = 2;
  voice v {{
    channels = 2; amplitude = &amp; output = &pan:out;
    node amp {{ type = "synth.adsr/1"; params = {{ attack = 5ms; sustain = 4/5; release = 80ms; }}; }}
    node osc {{ type = "synth.saw/1"; params = {{ level = 1/6; }}; }}
    node filt {{ type = "synth.svf/1"; config = {{ channels = 1; mode = lowpass; }}; params = {{ cutoff = 1800Hz; }}; }}
    node pan {{ type = "synth.pan/1"; params = {{ pan = 0; }}; }}
    connect c1 {{ from = &osc:out; to = &filt:in; }}
    connect c2 {{ from = &filt:out; to = &pan:in; }}
  }}
}}
node ensemble {{ instrument = &strings; config = {{ voices = 8; }}; }}
node pad_a {{ instrument = &pad_synth; config = {{ voices = 4; }}; }}
node pad_b {{ instrument = &pad_synth; config = {{ voices = 4; }}; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}
connect e_mix {{ from = &ensemble:out; to = &mix:in; }}
connect a_mix {{ from = &pad_a:out; to = &mix:in; }}
connect b_mix {{ from = &pad_b:out; to = &mix:in; }}
pattern bow_chord {{
  length = 1q;
  note b1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 7/10; }}
  note b2 {{ at = 0q; dur = 1q; pitch = E4; velocity = 7/10; }}
  note b3 {{ at = 0q; dur = 1q; pitch = G4; velocity = 7/10; }}
  note b4 {{ at = 0q; dur = 1q; pitch = B4; velocity = 7/10; }}
}}
pattern pad_notes {{
  length = 1q;
  note p1 {{ at = 0q; dur = 1q; pitch = C3; velocity = 1/2; }}
  note p2 {{ at = 0q; dur = 1q; pitch = G3; velocity = 1/2; }}
}}
track t_bow {{ target = &ensemble:events; }}
track t_a {{ target = &pad_a:events; }}
track t_b {{ target = &pad_b:events; }}
place pl_bow {{ pattern = &bow_chord; track = &t_bow; at = 0q; }}
place pl_a {{ pattern = &pad_notes; track = &t_a; at = 0q; }}
place pl_b {{ pattern = &pad_notes; track = &t_b; at = 0q; }}
"#
    )
}

#[test]
fn solo_modal_voice_parallel_is_bit_identical() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    // Staggered voices + overlapping release tails + pitch expression.
    let source = r#"maac 1;
project p { score = [0q, 2q]; rate = 48000Hz; tail = 200ms; tempo = &clock; meter = &metre; output = &piano:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument modal_piano {
  channels = 2;
  voice v {
    channels = 2;
    amplitude = &amp;
    output = &spread:out;
    node amp { type = "synth.adsr/1"; params = { attack = 2ms; decay = 300ms; sustain = 3/5; release = 120ms; }; }
    node hammer { type = "synth.adsr/1"; params = { attack = 0s; decay = 3ms; sustain = 0; release = 1ms; }; }
    node bank { type = "synth.modal/1"; config = { modes = 32; strings = 2; }; params = { decay = 2s; damping = 1/2; position = 1/7; detune = 3; level = 1/5; }; }
    node spread { type = "synth.pan/1"; params = { pan = 0; }; }
    connect strike { from = &hammer:out; to = &bank:in; }
    connect to_pan { from = &bank:out; to = &spread:in; }
  }
}
node piano { instrument = &modal_piano; config = { voices = 8; }; }
curve bend { clock = normalized; points = [(0, 0ct, linear), (1, 15ct, step)]; }
pattern chord {
  length = 2q;
  note n1 { at = 0q; dur = 3/2q; pitch = C4; velocity = 4/5; expression b { kind = pitch; curve = &bend; } }
  note n2 { at = 1/8q; dur = 3/2q; pitch = E4; velocity = 3/4; }
  note n3 { at = 1/4q; dur = 5/4q; pitch = G4; velocity = 7/10; }
  note n4 { at = 1/4q; dur = 7/4q; pitch = B4; velocity = 3/5; }
  note n5 { at = 1q; dur = 1q; pitch = D5; velocity = 4/5; }
}
track main_track { target = &piano:events; }
place p1 { pattern = &chord; track = &main_track; at = 0q; }
"#;
    let plan = compile_source(source);
    let (serial, serial_batches, serial_widest) = render_bits(&plan, 1);
    assert_eq!((serial_batches, serial_widest), (0, 0));
    assert!(serial.iter().any(|&bits| bits != 0.0_f64.to_bits()));

    for threads in [2usize, 4, 8] {
        let (parallel, batches, widest) = render_bits(&plan, threads);
        assert!(
            batches > 0,
            "solo modal on {threads} threads did not parallelize voices"
        );
        assert!(
            widest <= threads,
            "widest batch {widest} exceeded thread limit {threads}"
        );
        assert_eq!(serial, parallel, "solo modal differed on {threads} threads");
    }
}

#[test]
fn solo_bow_voice_parallel_is_bit_identical() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    let source = r#"maac 1;
project p { score = [0q, 1q]; rate = 48000Hz; tail = 80ms; tempo = &clock; meter = &metre; output = &ensemble:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument strings {
  channels = 2;
  voice v {
    channels = 2;
    amplitude = &amp;
    output = &section:out;
    node amp { type = "synth.adsr/1"; params = { attack = 10ms; sustain = 1; release = 60ms; }; }
    node section { type = "synth.bow/1"; config = { players = 4; body = violin; channels = 2; seed = 5; }; params = { dynamics = 7/10; vibrato = 10; level = 1/4; }; }
  }
}
node ensemble { instrument = &strings; config = { voices = 8; }; }
pattern chord {
  length = 1q;
  note n1 { at = 0q; dur = 1/2q; pitch = C4; velocity = 7/10; }
  note n1b { at = 1/2q; dur = 1/2q; pitch = D4; velocity = 3/4; slur = true; }
  note n2 { at = 0q; dur = 1q; pitch = G4; velocity = 2/3; }
  note n3 { at = 1/8q; dur = 7/8q; pitch = E5; velocity = 3/5; }
  note n4 { at = 0q; dur = 3/4q; pitch = B5; velocity = 11/20; }
}
track main_track { target = &ensemble:events; }
place p1 { pattern = &chord; track = &main_track; at = 0q; }
"#;
    let plan = compile_source(source);
    let (serial, serial_batches, serial_widest) = render_bits(&plan, 1);
    assert_eq!((serial_batches, serial_widest), (0, 0));
    assert!(serial.iter().any(|&bits| bits != 0.0_f64.to_bits()));

    for threads in [2usize, 4] {
        let (parallel, batches, widest) = render_bits(&plan, threads);
        assert!(
            batches > 0,
            "solo bow on {threads} threads did not parallelize voices"
        );
        assert!(
            widest <= threads,
            "widest batch {widest} exceeded thread limit {threads}"
        );
        assert_eq!(serial, parallel, "solo bow differed on {threads} threads");
    }
}

#[test]
fn polyphonic_synth_and_dominant_mix_are_bit_identical() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    // 1. Polyphonic synth with shared graph and shared CompiledEffect across 2 nodes.
    let synth_source = r#"maac 1;
project p { score = [0q, 2q]; rate = 48000Hz; tail = 150ms; tempo = &clock; meter = &metre; output = &mix:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument poly {
  channels = 2;
  voice v {
    channels = 2; amplitude = &amp; output = &pan:out;
    node amp { type = "synth.adsr/1"; params = { attack = 4ms; decay = 200ms; sustain = 7/10; release = 100ms; }; }
    node osc { type = "synth.saw/1"; params = { level = 1/6; }; }
    node lfo { type = "synth.lfo/1"; params = { frequency = 4Hz; }; }
    node filt { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; }; params = { cutoff = 2200Hz; q = 2; }; }
    node pan { type = "synth.pan/1"; params = { pan = 0; }; }
    connect c1 { from = &osc:out; to = &filt:in; }
    connect c2 { from = &filt:out; to = &pan:in; }
    modulate m1 { from = &lfo:out; to = &filt.params.cutoff; depth = 600Hz; }
  }
  shared s {
    channels = 2; output = &wide:out;
    node wide { type = "synth.width/1"; params = { width = 6/5; }; }
    connect sc { from = &input:out; to = &wide:in; }
  }
}
effect warm {
  channels = 2;
  shared main {
    channels = 2; output = &tone:out;
    node heat { type = "synth.drive/1"; config = { channels = 2; }; params = { drive = 2; }; }
    node tone { type = "synth.onepole/1"; config = { channels = 2; }; params = { cutoff = 5000Hz; }; }
    connect c1 { from = &input:out; to = &heat:in; }
    connect c2 { from = &heat:out; to = &tone:in; }
  }
  control cutoff { target = &main.tone.params.cutoff; default = 5000Hz; }
}
node synth_a { instrument = &poly; config = { voices = 8; }; }
node fx_left { effect = &warm; params = { cutoff = 3500Hz; }; }
node fx_right { effect = &warm; params = { cutoff = 7000Hz; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect a1 { from = &synth_a:out; to = &fx_left:in; }
connect a2 { from = &synth_a:out; to = &fx_right:in; }
connect m1 { from = &fx_left:out; to = &mix:in; }
connect m2 { from = &fx_right:out; to = &mix:in; }
pattern chord {
  length = 2q;
  note n1 { at = 0q; dur = 3/2q; pitch = C4; velocity = 4/5; }
  note n2 { at = 0q; dur = 3/2q; pitch = Eb4; velocity = 3/4; }
  note n3 { at = 0q; dur = 3/2q; pitch = G4; velocity = 7/10; }
  note n4 { at = 1/4q; dur = 3/2q; pitch = Bb4; velocity = 13/20; }
  note n5 { at = 1/2q; dur = 1q; pitch = D5; velocity = 3/5; }
  note n6 { at = 3/4q; dur = 1q; pitch = F5; velocity = 11/20; }
}
track t1 { target = &synth_a:events; }
place p1 { pattern = &chord; track = &t1; at = 0q; }
"#;
    let synth_plan = compile_source(synth_source);
    let (serial, sb, sw) = render_bits(&synth_plan, 1);
    assert_eq!((sb, sw), (0, 0));
    for threads in [2usize, 4] {
        let (parallel, batches, widest) = render_bits(&synth_plan, threads);
        assert!(batches > 0);
        assert!(widest <= threads);
        assert_eq!(serial, parallel, "poly synth differed on {threads} threads");
    }

    // 2. Dominant heavy Bow instrument inside a multi-instrument mix.
    let mix_plan = compile_source(&dominant_bow_in_mix_source(4));
    let (mix_serial, sb, sw) = render_bits(&mix_plan, 1);
    assert_eq!((sb, sw), (0, 0));
    for threads in [2usize, 4] {
        let (mix_parallel, batches, widest) = render_bits(&mix_plan, threads);
        assert!(batches > 0);
        assert!(
            widest <= threads,
            "dominant mix widest {widest} exceeded threads {threads}"
        );
        assert_eq!(
            mix_serial, mix_parallel,
            "dominant bow mix differed on {threads} threads"
        );
    }
}

#[test]
fn voice_parallel_error_matches_serial_frame_and_samples() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    let source = r#"maac 1;
project p { score = [0q, 1q]; rate = 48000Hz; tail = 0s; tempo = &clock; meter = &metre; output = &inst:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument swept {
  channels = 1;
  voice v {
    channels = 1; amplitude = &amp; output = &tone:out;
    node amp { type = "synth.adsr/1"; params = { sustain = 1; release = 50ms; }; }
    node osc { type = "synth.saw/1"; }
    node sweep { type = "synth.lfo/1"; params = { frequency = 4Hz; }; }
    node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; }; params = { cutoff = 900Hz; }; }
    connect c1 { from = &osc:out; to = &tone:in; }
    modulate m1 { from = &sweep:out; to = &tone.params.cutoff; depth = -2000Hz; }
  }
}
node inst { instrument = &swept; config = { voices = 4; }; }
pattern notes {
  length = 1q;
  note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 4/5; }
  note n2 { at = 0q; dur = 1q; pitch = E4; velocity = 3/4; }
  note n3 { at = 0q; dur = 1q; pitch = G4; velocity = 7/10; }
}
track t1 { target = &inst:events; }
place p1 { pattern = &notes; track = &t1; at = 0q; }
"#;
    let plan = compile_source(source);
    let run_fail = |threads: usize| {
        let mut engine = DspEngine::new_artifact_with_limits(&plan, &limits()).unwrap();
        engine.set_render_threads(threads);
        let mut out = Vec::new();
        let err = engine
            .render(|frame| {
                out.extend(frame.iter().map(|s| s.to_bits()));
                Ok(())
            })
            .unwrap_err();
        (out, format!("{err:?}"), engine.parallel_batches())
    };
    let (serial_out, serial_err, serial_batches) = run_fail(1);
    assert_eq!(serial_batches, 0);
    assert!(!serial_out.is_empty());
    let (par_out, par_err, par_batches) = run_fail(4);
    assert!(par_batches > 0);
    assert_eq!(serial_err, par_err);
    assert_eq!(serial_out, par_out);
}

fn read_exact_frames(play: &Playback, frames: usize, step: usize) -> Vec<f64> {
    let channels = play.channels();
    let mut out = Vec::with_capacity(frames * channels);
    let mut buf = vec![0.0; step * channels];
    let started = Instant::now();
    while out.len() < frames * channels {
        let want = step.min(frames - out.len() / channels);
        let got = play.read(&mut buf[..want * channels]);
        out.extend_from_slice(&buf[..got * channels]);
        if got == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "playback stalled: {:?}",
                play.status()
            );
            assert!(play.status().last_error.is_none(), "{:?}", play.status());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    out
}

fn read_until_end(play: &Playback, step: usize, pace_ms: u64) -> Vec<f64> {
    let channels = play.channels();
    let mut out = Vec::new();
    let mut buf = vec![0.0; step * channels];
    let started = Instant::now();
    loop {
        let got = play.read(&mut buf);
        out.extend_from_slice(&buf[..got * channels]);
        let status = play.status();
        assert!(status.last_error.is_none(), "{status:?}");
        if got == 0 && status.ended {
            return out;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "playback stalled: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(pace_ms));
    }
}

fn assert_playback_matches_fresh(
    got: &[f64],
    start: u64,
    switches: &[PlaybackSwitch],
    plans: &[&PlanArtifact],
    label: &str,
) {
    let channels = usize::from(plans[0].output().channels);
    let fresh_renders: Vec<Vec<f64>> = plans.iter().map(|p| render_full_f64(p)).collect();
    let frames = got.len() / channels;
    let mut from = 0usize;
    for (idx, switch) in switches.iter().enumerate() {
        let until = switches
            .get(idx + 1)
            .map_or(frames, |next| (next.frame - start) as usize)
            .min(frames);
        assert!(
            until >= from,
            "{label}: switches out of order: {switches:?}"
        );
        let plan = plans[switch.generation as usize];
        let (base, reference) = match switch.approximate_from {
            None => (0usize, fresh_renders[switch.generation as usize].clone()),
            Some(cold) => {
                let mut out = Vec::new();
                DspEngine::new_artifact_with_limits(plan, &limits())
                    .unwrap()
                    .render_span(
                        RenderSpan {
                            start: cold,
                            end: plan.output().total_frames,
                        },
                        |frame| {
                            out.extend_from_slice(frame);
                            Ok(())
                        },
                    )
                    .unwrap();
                (cold as usize, out)
            }
        };
        let first = start as usize + from;
        let last = start as usize + until;
        let want =
            &reference[(first - base) * channels..((last - base) * channels).min(reference.len())];
        assert_eq!(
            to_bits(want),
            to_bits(&got[from * channels..from * channels + want.len()]),
            "{label}: frames {first}..{last} mismatch for gen {} ({switches:?})",
            switch.generation
        );
        from = until;
    }
}

#[test]
fn caught_swap_live_edit_handoff_is_bit_identical() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    let make_song = |v1: &str, v2: &str| {
        format!(
            r#"maac 1;
project p {{ score = [0q, 4q]; rate = 48000Hz; tail = 500ms; tempo = &clock; meter = &metre; output = &master:out; requires = ["maac.production/1"]; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
instrument bowed {{
  channels = 2;
  voice v {{
    channels = 2; amplitude = &amp; output = &section:out;
    node amp {{ type = "synth.adsr/1"; params = {{ sustain = 1; release = 200ms; }}; }}
    node section {{ type = "synth.bow/1"; config = {{ players = 2; body = violin; channels = 2; seed = 9; }}; params = {{ level = 1/5; }}; }}
  }}
}}
instrument keys {{
  channels = 2;
  voice v {{
    channels = 2; amplitude = &amp; output = &pan:out;
    node amp {{ type = "synth.adsr/1"; params = {{ decay = 300ms; sustain = 1/2; release = 150ms; }}; }}
    node osc {{ type = "synth.saw/1"; params = {{ level = 1/6; }}; }}
    node pan {{ type = "synth.pan/1"; params = {{ pan = 0; }}; }}
    connect c1 {{ from = &osc:out; to = &pan:in; }}
  }}
}}
node strings {{ instrument = &bowed; config = {{ voices = 4; }}; }}
node piano {{ instrument = &keys; config = {{ voices = 4; }}; }}
node room {{ type = "fx.reverb/1"; config = {{ channels = 2; }}; params = {{ mix = 1/4; }}; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}
node master {{ type = "core.fader/1"; config = {{ channels = 2; }}; params = {{ level = -3dB; }}; }}
connect c_s {{ from = &strings:out; to = &room:in; }}
connect c_r {{ from = &room:out; to = &mix:in; }}
connect c_p {{ from = &piano:out; to = &mix:in; }}
connect c_m {{ from = &mix:out; to = &master:in; }}
pattern p_str {{
  length = 4q;
  note s1 {{ at = 0q; dur = 2q; pitch = C4; velocity = {v1}; }}
  note s2 {{ at = 2q; dur = 2q; pitch = G4; velocity = 7/10; slur = true; }}
}}
pattern p_keys {{
  length = 4q;
  note k1 {{ at = 0q; dur = 1q; pitch = E4; velocity = {v2}; }}
  note k2 {{ at = 1q; dur = 1q; pitch = G4; velocity = 3/5; }}
  note k3 {{ at = 2q; dur = 1q; pitch = B4; velocity = 7/10; }}
  note k4 {{ at = 3q; dur = 1q; pitch = C5; velocity = 4/5; }}
}}
track t_str {{ target = &strings:events; }}
track t_keys {{ target = &piano:events; }}
place pl_str {{ pattern = &p_str; track = &t_str; at = 0q; }}
place pl_keys {{ pattern = &p_keys; track = &t_keys; at = 0q; }}
"#
        )
    };
    let plan0 = compile_source(&make_song("7/10", "3/5"));
    let plan1 = compile_source(&make_song("2/5", "3/5"));
    let plan2 = compile_source(&make_song("2/5", "4/5"));

    // Case 1: Caught::Swap without preview, plus consecutive second Caught::Swap edit.
    {
        let bg = BackgroundSession::new_with(&plan0, &limits(), SessionPolicy::new(12_000), false)
            .unwrap();
        let play = bg
            .play(
                0,
                PlaybackConfig {
                    lead_frames: 4_096,
                    chunk_frames: 1_024,
                    pause_prerender: true,
                    preview_preroll_frames: 0,
                    approximate_start: false,
                    render_threads: Some(2),
                    ..PlaybackConfig::default()
                },
            )
            .unwrap();
        let mut got = read_exact_frames(&play, 6_000, 512);
        bg.update(&plan1);
        got.extend(read_exact_frames(&play, 18_000, 512));
        bg.update(&plan2);
        got.extend(read_until_end(&play, 512, 2));
        let status = play.status();
        assert!(status.last_error.is_none() && !status.stale, "{status:?}");
        assert!(
            status
                .switches
                .iter()
                .any(|s| s.generation == 2 && s.approximate_from.is_none()),
            "expected exact switch to generation 2: {status:?}"
        );
        assert_playback_matches_fresh(
            &got,
            0,
            &status.switches,
            &[&plan0, &plan1, &plan2],
            "consecutive Caught::Swap without preview",
        );
    }

    // Case 2: Caught::Swap with preview preroll + approximate start (exercises both
    // start_approximately -> Caught::Swap AND Wake::Edit -> Caught::Swap).
    {
        let bg = BackgroundSession::new_with(&plan0, &limits(), SessionPolicy::new(12_000), false)
            .unwrap();
        let start = 48_000;
        let play = bg
            .play(
                start,
                PlaybackConfig {
                    lead_frames: 6_144,
                    chunk_frames: 1_024,
                    pause_prerender: true,
                    preview_preroll_frames: 8_000,
                    approximate_start: true,
                    render_threads: Some(2),
                    ..PlaybackConfig::default()
                },
            )
            .unwrap();
        let mut got = read_exact_frames(&play, 8_000, 512);
        bg.update(&plan1);
        got.extend(read_until_end(&play, 512, 2));
        let status = play.status();
        assert!(status.last_error.is_none() && !status.stale, "{status:?}");
        assert!(
            status
                .switches
                .iter()
                .any(|s| s.generation == 1 && s.approximate_from.is_none()),
            "expected exact switch to generation 1: {status:?}"
        );
        assert_playback_matches_fresh(
            &got,
            start,
            &status.switches,
            &[&plan0, &plan1],
            "approximate_start + Caught::Swap with preview",
        );
    }
}

#[test]
fn session_reuse_and_schedule_extraction_match_fresh_render() {
    std::env::set_var("MAAC_PARALLEL_MIN_NANOS", "0");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("examples/effects.maac")).unwrap();
    let base = compile_source(&text);
    let needle = "velocity = ";
    let at = text.rfind(needle).unwrap();
    let rest = &text[at + needle.len()..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '/'))
        .unwrap_or(0);
    let edited_text = format!("{}velocity = 0.41{}", &text[..at], &rest[end..]);
    let edited = compile_source(&edited_text);

    let set = CheckpointSet::without_checkpoints(&base, &limits()).unwrap();
    let reuse = set.reuse_for(&edited).unwrap();
    assert!(
        matches!(reuse, Reuse::From(frame) if frame > 0),
        "expected late partial reuse on velocity edit, got {reuse:?}"
    );

    let total = edited.output().total_frames;
    let span_end = (total / 2).max(24_000).min(total);
    let mut session = RenderSession::new(&base, &limits(), SessionPolicy::new(12_000)).unwrap();
    session.render(0, span_end, |_| Ok(())).unwrap();
    session.update(&edited);
    let mut resumed = Vec::new();
    let report = session
        .render(0, span_end, |frame| {
            resumed.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    assert_eq!(report.reuse, reuse);

    let mut fresh = Vec::new();
    DspEngine::new_artifact_with_limits(&edited, &limits())
        .unwrap()
        .render_span(
            RenderSpan {
                start: 0,
                end: span_end,
            },
            |frame| {
                fresh.extend_from_slice(frame);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(to_bits(&fresh), to_bits(&resumed));
}

#[test]
#[ignore]
fn bench_voice_parallel_and_edit_swap() {
    // 1. Solo 4-voice Modal piano (48 modes x 2 strings)
    let modal_plan = compile_source(&solo_modal_chord_source());
    for threads in [1usize, 4] {
        let mut engine = DspEngine::new_artifact_with_limits(&modal_plan, &limits()).unwrap();
        engine.set_render_threads(threads);
        let t0 = Instant::now();
        let mut count = 0usize;
        engine
            .render(|_| {
                count += 1;
                Ok(())
            })
            .unwrap();
        let elapsed = t0.elapsed();
        println!(
            "BENCH solo_modal_4v (threads={threads}): {:.2} ms ({count} frames, batches={}, widest={})",
            elapsed.as_secs_f64() * 1000.0,
            engine.parallel_batches(),
            engine.widest_batch()
        );
    }

    // 2. Solo 8-voice Modal piano chord (48 modes x 2 strings x 8 voices)
    let modal8_plan = compile_source(&solo_modal_8v_chord_source());
    for threads in [1usize, 4] {
        let mut engine = DspEngine::new_artifact_with_limits(&modal8_plan, &limits()).unwrap();
        engine.set_render_threads(threads);
        let t0 = Instant::now();
        let mut count = 0usize;
        engine
            .render(|_| {
                count += 1;
                Ok(())
            })
            .unwrap();
        let elapsed = t0.elapsed();
        println!(
            "BENCH solo_modal_8v (threads={threads}): {:.2} ms ({count} frames, batches={}, widest={})",
            elapsed.as_secs_f64() * 1000.0,
            engine.parallel_batches(),
            engine.widest_batch()
        );
    }

    // 3. Solo 4-voice Bow strings (4 x 16 = 64 players)
    let bow_plan = compile_source(&solo_bow_chord_source(16, "1q"));
    for threads in [1usize, 4] {
        let mut engine = DspEngine::new_artifact_with_limits(&bow_plan, &limits()).unwrap();
        engine.set_render_threads(threads);
        let t0 = Instant::now();
        let mut count = 0usize;
        engine
            .render(|_| {
                count += 1;
                Ok(())
            })
            .unwrap();
        let elapsed = t0.elapsed();
        println!(
            "BENCH solo_bow_4x16 (threads={threads}): {:.2} ms ({count} frames, batches={}, widest={})",
            elapsed.as_secs_f64() * 1000.0,
            engine.parallel_batches(),
            engine.widest_batch()
        );
    }

    // 4. Dominant 4-voice Bow (4 x 16 players) in a 3-instrument mix
    let mix_plan = compile_source(&dominant_bow_in_mix_source(16));
    for threads in [1usize, 4] {
        let mut engine = DspEngine::new_artifact_with_limits(&mix_plan, &limits()).unwrap();
        engine.set_render_threads(threads);
        let t0 = Instant::now();
        let mut count = 0usize;
        engine
            .render(|_| {
                count += 1;
                Ok(())
            })
            .unwrap();
        let elapsed = t0.elapsed();
        println!(
            "BENCH dominant_bow_in_mix (threads={threads}): {:.2} ms ({count} frames, batches={}, widest={})",
            elapsed.as_secs_f64() * 1000.0,
            engine.parallel_batches(),
            engine.widest_batch()
        );
    }

    // 5. CheckpointSet::reuse_for + Playback edit-to-swap latency on `lantern`
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("examples/lantern/lantern.maac")).unwrap();
    let base = compile_source(&text);
    let needle = "velocity = ";
    let at = text.find(needle).unwrap();
    let rest = &text[at + needle.len()..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '/'))
        .unwrap_or(0);
    let edited_text = format!("{}velocity = 0.43{}", &text[..at], &rest[end..]);
    let edited = compile_source(&edited_text);

    let t_set = Instant::now();
    let set = CheckpointSet::without_checkpoints(&base, &limits()).unwrap();
    let set_ms = t_set.elapsed().as_secs_f64() * 1000.0;
    let t_reuse = Instant::now();
    let reuse = set.reuse_for(&edited).unwrap();
    let reuse_ms = t_reuse.elapsed().as_secs_f64() * 1000.0;
    println!(
        "BENCH lantern without_checkpoints: {:.2} ms, reuse_for ({reuse:?}): {:.2} ms",
        set_ms, reuse_ms
    );

    let rate = u64::from(base.output().sample_rate_hz);
    let spacing = rate;
    let bg =
        BackgroundSession::new_with(&base, &limits(), SessionPolicy::new(spacing), false).unwrap();
    let _ = bg.render(0, rate * 3, |_| Ok(())).unwrap();
    let playhead = match reuse {
        Reuse::From(f) => (f + rate / 2).min(rate * 2),
        _ => rate,
    };
    let play = bg
        .play(
            playhead,
            PlaybackConfig {
                lead_frames: 8_192,
                chunk_frames: 1_024,
                pause_prerender: true,
                preview_preroll_frames: 0,
                approximate_start: false,
                render_threads: Some(4),
                ..PlaybackConfig::default()
            },
        )
        .unwrap();
    let channels = play.channels();
    let mut buf = vec![0.0; 1_024 * channels];
    let wait_start = Instant::now();
    while play.status().buffered_frames < 4_096 && wait_start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = play.read(&mut buf);

    let edit_start = Instant::now();
    bg.update(&edited);
    while edit_start.elapsed() < Duration::from_secs(30) {
        let status = play.status();
        if status.switches.len() >= 2 && !status.stale && !status.approximate {
            let swap_ms = edit_start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "BENCH lantern playback edit-to-swap (exact, no preview): {:.2} ms (switches={:?})",
                swap_ms, status.switches
            );
            break;
        }
        let _ = play.read(&mut buf[..128 * channels]);
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(play);

    bg.update(&base);
    let _ = bg.render(0, rate * 3, |_| Ok(())).unwrap();
    let play2 = bg
        .play(
            playhead.max(rate),
            PlaybackConfig {
                lead_frames: 8_192,
                chunk_frames: 1_024,
                pause_prerender: true,
                preview_preroll_frames: 24_000,
                approximate_start: false,
                render_threads: Some(4),
                ..PlaybackConfig::default()
            },
        )
        .unwrap();
    let wait_start = Instant::now();
    while play2.status().buffered_frames < 4_096 && wait_start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = play2.read(&mut buf);
    let edit_start = Instant::now();
    bg.update(&edited);
    while edit_start.elapsed() < Duration::from_secs(30) {
        let status = play2.status();
        if status
            .switches
            .iter()
            .any(|s| s.generation == 3 && s.approximate_from.is_none())
            && !status.stale
            && !status.approximate
        {
            let swap_ms = edit_start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "BENCH lantern playback edit-to-swap (with preview): {:.2} ms (switches={:?})",
                swap_ms, status.switches
            );
            break;
        }
        let _ = play2.read(&mut buf[..128 * channels]);
        std::thread::sleep(Duration::from_millis(1));
    }
}
