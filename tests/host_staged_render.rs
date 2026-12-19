//! Regression tests for GitHub Issue #81: core host-insert staged renderer
//! (`DspEngine::render_staged_chunk_with_host`).
//!
//! Covers all four bugs and enforces 100% `f64` bit-identity when an identity
//! (`pass-through`) `HostProcessor` is attached as a node insert on one or more
//! nodes:
//! 1. LFO / control-node evaluation & automation caching across multiple stages.
//! 2. Event timing, short notes, kit hits, and parallel prefill in `stage_idx >= 1`.
//! 3. `core.delay/1` feed-forward, feedback (long and short, outside/inside insert
//!    loops), delay chains, and inserts directly on delay nodes.
//! 4. Multi-chunk preview renders (`render_preview_chunk_with_host`) with carried
//!    notes ending in chunk 2+ and joined continuations.

use std::collections::HashMap;
use std::path::PathBuf;

use maac::bundle::SourceBundle;
use maac::bundle_fs::load_bundle;
use maac::compiler::{compile_bundle_artifact, compile_bundle_artifact_with_limits};
use maac::dsp::{DspEngine, HostBlockContext, HostNoteEvent, HostProcessor, RenderSpan};
use maac::plan::PlanLimits;
use maac::PlanArtifact;

/// Configurable host processor for verifying both bit-identical pass-through
/// inserts and active gain/polarity inserts, while recording call counts and
/// block sizes per node.
struct ScriptedInsertHost {
    /// Map of `node_id -> multiplier` (`1.0` = bit-identical pass-through;
    /// `-1.0` = polarity invert; `0.5` = -6 dB, etc.).
    node_inserts: HashMap<String, f64>,
    /// Records `(start_frame, frames)` for every `process_node_insert` call per node.
    insert_calls: HashMap<String, Vec<(u64, usize)>>,
}

impl ScriptedInsertHost {
    fn identity(nodes: &[&str]) -> Self {
        Self {
            node_inserts: nodes.iter().map(|&id| (id.to_owned(), 1.0)).collect(),
            insert_calls: HashMap::new(),
        }
    }

    fn with_gains(pairs: &[(&str, f64)]) -> Self {
        Self {
            node_inserts: pairs.iter().map(|&(id, g)| (id.to_owned(), g)).collect(),
            insert_calls: HashMap::new(),
        }
    }

    fn calls_for(&self, node_id: &str) -> &[(u64, usize)] {
        self.insert_calls.get(node_id).map_or(&[], Vec::as_slice)
    }
}

impl HostProcessor for ScriptedInsertHost {
    fn has_any_active(&self) -> bool {
        !self.node_inserts.is_empty()
    }

    fn has_instrument_override(&self, _node_id: &str) -> bool {
        false
    }

    fn has_node_insert(&self, node_id: &str) -> bool {
        self.node_inserts.contains_key(node_id)
    }

    fn has_master_insert(&self) -> bool {
        false
    }

    fn process_instrument(
        &mut self,
        _node_id: &str,
        _ctx: HostBlockContext,
        _events: &[HostNoteEvent],
        _channels: usize,
        _out: &mut [f64],
    ) {
    }

    fn process_node_insert(
        &mut self,
        node_id: &str,
        ctx: HostBlockContext,
        _channels: usize,
        io: &mut [f64],
    ) {
        self.insert_calls
            .entry(node_id.to_owned())
            .or_default()
            .push((ctx.start_frame, ctx.frames));
        if let Some(&gain) = self.node_inserts.get(node_id) {
            if gain != 1.0 {
                for sample in io {
                    *sample *= gain;
                }
            }
        }
    }

    fn process_master_insert(&mut self, _ctx: HostBlockContext, _channels: usize, _io: &mut [f64]) {
    }

    fn reset(&mut self, _sample_rate_hz: f64, _max_block_frames: usize) {}
}

fn compile_source(source: &str) -> PlanArtifact {
    let compiled = compile_bundle_artifact(&SourceBundle::new("test.maac", source))
        .unwrap_or_else(|diags| panic!("compile failed: {diags:?}\n{source}"));
    PlanArtifact::from_json(&compiled.to_json().unwrap()).unwrap()
}

fn bits(samples: &[f64]) -> Vec<u64> {
    samples.iter().map(|s| s.to_bits()).collect()
}

fn render_span_plain(plan: &PlanArtifact, span: RenderSpan, threads: usize) -> Vec<f64> {
    let mut engine = DspEngine::new_artifact_with_limits(plan, &PlanLimits::song()).unwrap();
    engine.set_render_threads(threads);
    let mut out = Vec::new();
    engine
        .render_span(span, |frame| {
            out.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    out
}

fn render_chunked_with_host(
    plan: &PlanArtifact,
    span: RenderSpan,
    chunk_frames: u64,
    threads: usize,
    host: &mut dyn HostProcessor,
) -> Vec<f64> {
    let mut engine = DspEngine::new_artifact_with_limits(plan, &PlanLimits::song()).unwrap();
    engine.set_render_threads(threads);
    let mut out = Vec::new();
    let mut pos = span.start;
    while pos < span.end {
        let end = (pos + chunk_frames).min(span.end);
        let chunk = RenderSpan { start: pos, end };
        if span.start == 0 {
            engine
                .render_chunk_with_host(chunk, host, |frame| {
                    out.extend_from_slice(frame);
                    Ok(())
                })
                .unwrap();
        } else {
            engine
                .render_preview_chunk_with_host(chunk, host, |frame| {
                    out.extend_from_slice(frame);
                    Ok(())
                })
                .unwrap();
        }
        pos = end;
    }
    out
}

// =========================================================================
// Bug 1: LFO / control-node evaluation & automation caching across stages
// =========================================================================

#[test]
fn bug1_lfo_and_stage_automations_are_bit_identical_across_four_stages() {
    // Three serial inserts (`g1`, `g2`, `g3`) produce 4 stages.
    // - `lfo` (core.lfo/1) modulates `g1`, `g2`, `g3`, and `post_gain` (stage 3).
    // - `chain_const` (core.constant/1) is modulated by `lfo` and automated by a
    //   linear ramp curve, then modulates `post_gain`.
    // - `auto_gain` (in stage 3, no modulation) has a ramp + step automation
    //   lane, directly exercising `parameters_valid_until` across stages.
    let source = r#"maac 1;
project p {
  score = [0q, 1/20q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node src { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node g1 { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node g2 { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node g3 { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node post_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node auto_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.2; }; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }

connect c0 { from = &src:out; to = &g1:in; }
connect c1 { from = &g1:out; to = &g2:in; }
connect c2 { from = &g2:out; to = &g3:in; }
connect c3 { from = &g3:out; to = &post_gain:in; }
connect c4 { from = &g3:out; to = &auto_gain:in; }
connect c5 { from = &post_gain:out; to = &mix:in; }
connect c6 { from = &auto_gain:out; to = &mix:in; }

node lfo { type = "core.lfo/1"; config = { period = 1/100s; phase = 0; wave = sine; }; }
node chain_const { type = "core.constant/1"; params = { value = 0.25; }; }
curve const_ramp { clock = seconds; points = [(0s, 0.1, linear), (1/40s, 0.5, step)]; }
automation const_auto { target = &chain_const.params.value; curve = &const_ramp; at = 0s; }

curve stage3_ramp {
  clock = seconds;
  points = [(0s, 0.2, linear), (1/200s, 0.9, step), (1/100s, 0.4, linear), (1/40s, 1.0, step)];
}
automation stage3_auto { target = &auto_gain.params.gain; curve = &stage3_ramp; at = 0s; }

modulate m1 { from = &lfo:out; target = &g1.params.gain; amount = 1/4; }
modulate m2 { from = &lfo:out; target = &g2.params.gain; amount = 1/5; }
modulate m3 { from = &lfo:out; target = &g3.params.gain; amount = 1/6; }
modulate mc { from = &lfo:out; target = &chain_const.params.value; amount = 1/8; }
modulate mp { from = &chain_const:out; target = &post_gain.params.gain; amount = 1/2; }

pattern phrase {
  length = 1/20q;
  note n { at = 0q; dur = 1/20q; pitch = A4; velocity = 0.9; }
}
track t { target = &src:events; }
place play { pattern = &phrase; track = &t; at = 0q; }
"#;

    let plan = compile_source(source);
    let total = plan.output().total_frames;
    let span = RenderSpan {
        start: 0,
        end: total,
    };
    let expected = render_span_plain(&plan, span, 1);

    let mut host = ScriptedInsertHost::identity(&["g1", "g2", "g3"]);
    let staged = render_chunked_with_host(&plan, span, 256, 1, &mut host);

    assert_eq!(bits(&staged), bits(&expected));
    let expected_chunks = total.div_ceil(256) as usize;
    for id in ["g1", "g2", "g3"] {
        assert_eq!(host.calls_for(id).len(), expected_chunks);
    }

    // Active insert on g2 (gain = 0.5) must scale the entire downstream output by 0.5.
    let mut half_host = ScriptedInsertHost::with_gains(&[("g1", 1.0), ("g2", 0.5), ("g3", 1.0)]);
    let halved = render_chunked_with_host(&plan, span, 256, 1, &mut half_host);
    for (a, b) in halved.iter().zip(&expected) {
        assert!(
            (a - 0.5 * b).abs() < 1e-12,
            "expected halved sample {}, got {a}",
            0.5 * b
        );
    }
}

#[test]
fn bug1_v1_automation_on_post_insert_node_is_not_frozen_by_valid_until_cache() {
    // Non-v7 plan (no core.lfo/1) with an automated gain node in stage 1.
    // Previously stage 0 advanced `parameters_valid_until[post_gain]` to >= chunk_end,
    // causing stage 1 to skip parameter evaluation and freeze at the last frame's value.
    let source = r#"maac 1;
project p {
  score = [0q, 1/20q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &post_gain:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node src { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node pre_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node post_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.1; }; }

connect c0 { from = &src:out; to = &pre_gain:in; }
connect c1 { from = &pre_gain:out; to = &post_gain:in; }

curve ramp {
  clock = seconds;
  points = [(0s, 0.0, linear), (1/200s, 1.0, step), (1/100s, 0.25, linear), (1/40s, 0.75, step)];
}
automation post_auto { target = &post_gain.params.gain; curve = &ramp; at = 0s; }

pattern phrase {
  length = 1/20q;
  note n { at = 0q; dur = 1/20q; pitch = A4; velocity = 1; }
}
track t { target = &src:events; }
place play { pattern = &phrase; track = &t; at = 0q; }
"#;

    let plan = compile_source(source);
    let span = RenderSpan {
        start: 0,
        end: plan.output().total_frames,
    };
    let expected = render_span_plain(&plan, span, 1);

    let mut host = ScriptedInsertHost::identity(&["pre_gain"]);
    let staged = render_chunked_with_host(&plan, span, 512, 1, &mut host);

    assert_eq!(bits(&staged), bits(&expected));
}

// =========================================================================
// Bug 2: Event timing, short notes, & prefill for stage_idx >= 1
// =========================================================================

#[test]
fn bug2_stage1_and_stage2_instruments_keep_exact_note_timing_and_short_notes() {
    // Alphabetical topo order places:
    // - `a_lead` in stage 0 (host insert #1)
    // - `m_mid` in stage 1 (host insert #2)
    // - `z_short` (core.sine/1), `z_synth_a`, and `z_synth_b` (compiled instruments
    //   exercising parallel prefill) in stage 2!
    //
    // `z_short` plays a short note strictly inside chunk 0 (frames 120..180,
    // 0s attack/release) and a second note crossing chunk 0->1 (frames 400..700).
    // Previously, stage 0 ran all events for 0..512 before stage 2 rendered t=0,
    // dropping the short note completely and starting the 400..700 note at t=0.
    let source = r#"maac 1;
project p {
  score = [0q, 1/20q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &z_mix:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

instrument tone {
  channels = 1;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &osc:out;
    node amp { type = "synth.adsr/1"; params = { attack = 0s; decay = 0s; sustain = 1; release = 0s; }; }
    node osc { type = "synth.sine/1"; params = { level = 0.5; }; }
  }
  control gain_lvl { target = &v.osc.params.level; default = 0.5; }
}

node a_lead { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.25; }; }
node m_mid { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node z_short { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node z_synth_a { instrument = &tone; config = { voices = 4; }; }
node z_synth_b { instrument = &tone; config = { voices = 4; }; }
node z_mix { type = "core.sum/1"; config = { channels = 1; }; }

connect ca { from = &a_lead:out; to = &m_mid:in; }
connect cb { from = &m_mid:out; to = &z_mix:in; }
connect cc { from = &z_short:out; to = &z_mix:in; }
connect cd { from = &z_synth_a:out; to = &z_mix:in; }
connect ce { from = &z_synth_b:out; to = &z_mix:in; }

// Automate z_synth_a mid-chunk so prefill_instruments + update_controls would crash
// if stage 0 prefilled stage 2 instruments!
curve synth_auto_curve { clock = seconds; points = [(0s, 0.2, step), (1/480s, 0.7, linear), (1/100s, 0.4, step)]; }
automation synth_auto { target = &z_synth_a.params.gain_lvl; curve = &synth_auto_curve; at = 0s; }

// At 60 bpm & 48 kHz: 1q = 48000 frames -> 1/400q = 120 frames, 1/800q = 60 frames.
pattern p_lead {
  length = 1/20q;
  note n0 { at = 1/24q; dur = 1/120q; pitch = C4; velocity = 0.5; }
}
pattern p_short {
  length = 1/20q;
  note short_inside_c0 { at = 1/400q; dur = 1/800q; pitch = A4; velocity = 1; }
  note cross_c0_c1 { at = 1/120q; dur = 1/160q; pitch = E5; velocity = 0.8; }
}
pattern p_synth {
  length = 1/20q;
  note s0 { at = 1/480q; dur = 1/480q; pitch = G4; velocity = 0.7; }
  note s1 { at = 1/160q; dur = 1/120q; pitch = D5; velocity = 0.9; }
}

track t_lead { target = &a_lead:events; }
track t_short { target = &z_short:events; }
track t_sa { target = &z_synth_a:events; }
track t_sb { target = &z_synth_b:events; }

place pl0 { pattern = &p_lead; track = &t_lead; at = 0q; }
place pl1 { pattern = &p_short; track = &t_short; at = 0q; }
place pl2 { pattern = &p_synth; track = &t_sa; at = 0q; }
place pl3 { pattern = &p_synth; track = &t_sb; at = 0q; }
"#;

    let plan = compile_source(source);
    let span = RenderSpan {
        start: 0,
        end: plan.output().total_frames,
    };
    let expected = render_span_plain(&plan, span, 1);

    // Silence before the first stage-2 note (frame 100 = 1/480q):
    assert!(
        expected[..100].iter().all(|&s| s == 0.0),
        "expected silence before frame 100"
    );
    // Non-zero audio during the short note (frames 120..180):
    let short_peak = expected[120..180]
        .iter()
        .fold(0.0_f64, |acc, &x| acc.max(x.abs()));
    assert!(short_peak > 0.1, "short note must be audible");

    for threads in [1usize, 4usize] {
        let mut host = ScriptedInsertHost::identity(&["a_lead", "m_mid"]);
        let staged = render_chunked_with_host(&plan, span, 512, threads, &mut host);
        assert_eq!(
            bits(&staged),
            bits(&expected),
            "stage-2 instruments must be bit-identical with threads={threads}"
        );
    }
}

// =========================================================================
// Bug 3: core.delay/1 (feed-forward, long/short feedback, chains, delay insert)
// =========================================================================

#[test]
fn bug3_feedforward_delay_before_and_after_insert_is_bit_identical_and_processes_insert() {
    let source = r#"maac 1;
project p {
  score = [0q, 1/50q];
  tail = 64/48000s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &post_delay:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node src { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.8; }; }
node pre_delay { type = "core.delay/1"; config = { channels = 1; frames = 16; }; }
node mid { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node post_delay { type = "core.delay/1"; config = { channels = 1; frames = 24; }; }

connect c0 { from = &src:out; to = &pre_delay:in; }
connect c1 { from = &pre_delay:out; to = &mid:in; }
connect c2 { from = &mid:out; to = &post_delay:in; }

pattern phrase {
  length = 1/50q;
  note n { at = 0q; dur = 1/50q; pitch = A4; velocity = 1; }
}
track t { target = &src:events; }
place play { pattern = &phrase; track = &t; at = 0q; }
"#;

    let plan = compile_source(source);
    let total = plan.output().total_frames;
    let span = RenderSpan {
        start: 0,
        end: total,
    };
    let expected = render_span_plain(&plan, span, 1);

    // Output must be silent for the first 16 + 24 = 40 frames, then audible.
    assert!(expected[..40].iter().all(|&s| s == 0.0));
    assert!(expected[40..].iter().any(|&s| s.abs() > 0.1));

    // Identity insert on `mid`: bit-identical and zero sub-blocking!
    let mut id_host = ScriptedInsertHost::identity(&["mid"]);
    let staged = render_chunked_with_host(&plan, span, 256, 1, &mut id_host);
    assert_eq!(bits(&staged), bits(&expected));
    assert_eq!(
        id_host.calls_for("mid").len(),
        total.div_ceil(256) as usize,
        "feed-forward delays should not force sub-blocking"
    );

    // Polarity-inverting insert on `mid` must negate the entire delayed output
    // (proving inserts are NOT skipped when `core.delay/1` is present!).
    let mut inv_host = ScriptedInsertHost::with_gains(&[("mid", -1.0)]);
    let inverted = render_chunked_with_host(&plan, span, 256, 1, &mut inv_host);
    for (a, b) in inverted.iter().zip(&expected) {
        assert!((a + b).abs() < 1e-12, "expected negation: {a} vs -{b}");
    }
}

#[test]
fn bug3_core_delay_example_feedback_loop_is_bit_identical_without_subblocking() {
    let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/core-delay.maac");
    let bundle = load_bundle(&entry, entry.parent().unwrap()).unwrap();
    let plan = compile_bundle_artifact_with_limits(&bundle, &PlanLimits::song()).unwrap();

    // Render 8 chunks (4096 frames > delay length 2400) so feedback echoes arrive!
    let span = RenderSpan {
        start: 0,
        end: 4_096,
    };
    let expected = render_span_plain(&plan, span, 1);
    assert!(
        expected[2_400..].iter().any(|&s| s.abs() > 1e-3),
        "echo must be audible past 2400 frames"
    );

    // Test identity insert on EVERY node in the graph (upstream `tone`,
    // feedback summer `mix`, feedback return `feedback`, and `delay` itself!).
    for target in ["tone", "mix", "feedback", "delay"] {
        let mut host = ScriptedInsertHost::identity(&[target]);
        let staged = render_chunked_with_host(&plan, span, 512, 1, &mut host);
        assert_eq!(
            bits(&staged),
            bits(&expected),
            "examples/core-delay.maac with identity insert on `{target}` must be bit-identical"
        );
        // Because delay.frames (2400) >= chunk (512), EVERY target runs with ZERO sub-blocking!
        assert_eq!(
            host.calls_for(target).len(),
            8,
            "delay=2400 >= chunk=512 should call host once per 512-frame chunk for `{target}`"
        );
    }

    // Active insert on `tone` (-1.0) must exactly negate the whole feedback signal.
    let mut inv_tone = ScriptedInsertHost::with_gains(&[("tone", -1.0)]);
    let negated = render_chunked_with_host(&plan, span, 512, 1, &mut inv_tone);
    for (a, b) in negated.iter().zip(&expected) {
        assert!((a + b).abs() < 1e-12);
    }

    // Active insert on `feedback` (0.0 = mute feedback return) must suppress echoes past 2400.
    let mut mute_fb = ScriptedInsertHost::with_gains(&[("feedback", 0.0)]);
    let dry_only = render_chunked_with_host(&plan, span, 512, 1, &mut mute_fb);
    // Dry note ends at 1/8q = 3000 frames (120 bpm, 48 kHz) + 30ms release,
    // while before 2400 frames dry_only == expected (first echo hasn't returned yet!).
    assert_eq!(bits(&dry_only[..2_400]), bits(&expected[..2_400]));
    let diff_after_echo = dry_only[2_400..]
        .iter()
        .zip(&expected[2_400..])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        diff_after_echo > 1e-3,
        "muting feedback insert must remove the delay echo"
    );
}

#[test]
fn bug3_short_feedback_delays_outside_and_inside_insert_loops_are_bit_identical() {
    // 1-frame and 16-frame feedback loops where delay.frames < chunk_frames (64):
    for delay_frames in [1usize, 16usize] {
        let source = format!(
            r#"maac 1;
project p {{
  score = [0q, 1/200q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &sum:out;
}}
tempo clock {{ points = [(0q, 60bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

node sine {{ type = "core.sine/1"; params = {{ attack = 0s; release = 0s; level = 1; }}; }}
node sum {{ type = "core.sum/1"; config = {{ channels = 1; }}; }}
node delay {{ type = "core.delay/1"; config = {{ channels = 1; frames = {delay_frames}; }}; }}
node gain {{ type = "core.gain/1"; config = {{ channels = 1; }}; params = {{ gain = 1/2; }}; }}

connect z_source {{ from = &sine:out; to = &sum:in; }}
connect a_delayed {{ from = &delay:out; to = &gain:in; }}
connect b_gain {{ from = &gain:out; to = &sum:in; }}
connect c_sum {{ from = &sum:out; to = &delay:in; }}

pattern phrase {{
  length = 1/200q;
  note n {{ at = 0q; dur = 1/200q; pitch = 12000Hz; velocity = 1; }}
}}
track notes {{ target = &sine:events; }}
place play {{ pattern = &phrase; track = &notes; at = 0q; }}
"#
        );

        let plan = compile_source(&source);
        let total = plan.output().total_frames; // 240 frames
        let span = RenderSpan {
            start: 0,
            end: total,
        };
        let expected = render_span_plain(&plan, span, 1);

        // 1. Insert OUTSIDE the feedback loop (`sine`): bit-identical AND zero sub-blocking!
        let mut outside = ScriptedInsertHost::identity(&["sine"]);
        let out_outside = render_chunked_with_host(&plan, span, 64, 1, &mut outside);
        assert_eq!(bits(&out_outside), bits(&expected));
        assert_eq!(
            outside.calls_for("sine").len(),
            total.div_ceil(64) as usize,
            "insert outside {delay_frames}-frame feedback loop must not sub-block"
        );

        // 2. Insert INSIDE the feedback loop (`gain`, `sum`, `delay`):
        //    bit-identical via automatic sub-blocking to `delay_frames`!
        for target in ["gain", "sum", "delay"] {
            let mut inside = ScriptedInsertHost::identity(&[target]);
            let out_inside = render_chunked_with_host(&plan, span, 64, 1, &mut inside);
            assert_eq!(
                bits(&out_inside),
                bits(&expected),
                "delay={delay_frames} with identity insert on `{target}` must be bit-identical"
            );
            // Verify sub-block size matches `delay_frames` (not smaller than necessary).
            for &(_, sub_len) in inside.calls_for(target) {
                assert!(sub_len <= delay_frames);
            }
            if delay_frames == 16 {
                // First chunk (64 frames) splits into exactly 4 sub-blocks of 16 frames.
                assert_eq!(
                    &inside.calls_for(target)[..4],
                    &[(0, 16), (16, 16), (32, 16), (48, 16)]
                );
            }
        }
    }

    // Verify a non-identity insert inside a 1-frame feedback loop matches the
    // exact sample recurrence: y[n] = x[n] + (0.5 * 0.5) * y[n - 1] = x[n] + 0.25 * y[n - 1]
    // where x[0..4] = [0.0, 1.0, 0.0, -1.0] (12 kHz sine at 48 kHz).
    let rec_source = r#"maac 1;
project p {
  score = [0q, 1/12000q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &sum:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node sine { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 1; }; }
node sum { type = "core.sum/1"; config = { channels = 1; }; }
node delay { type = "core.delay/1"; config = { channels = 1; frames = 1; }; }
node gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1/2; }; }
connect z_source { from = &sine:out; to = &sum:in; }
connect a_delayed { from = &delay:out; to = &gain:in; }
connect b_gain { from = &gain:out; to = &sum:in; }
connect c_sum { from = &sum:out; to = &delay:in; }
pattern phrase { length = 1/12000q; note n { at = 0q; dur = 1/12000q; pitch = 12000Hz; velocity = 1; } }
track notes { target = &sine:events; }
place play { pattern = &phrase; track = &notes; at = 0q; }
"#;
    let rec_plan = compile_source(rec_source);
    let mut half_fb = ScriptedInsertHost::with_gains(&[("gain", 0.5)]);
    let rec_out = render_chunked_with_host(
        &rec_plan,
        RenderSpan { start: 0, end: 4 },
        4,
        1,
        &mut half_fb,
    );
    // y[0]=0, y[1]=1, y[2]=0 + 0.25*1 = 0.25, y[3]=-1 + 0.25*0.25 = -0.9375
    for (actual, expected_val) in rec_out.iter().zip([0.0, 1.0, 0.25, -0.9375]) {
        assert!(
            (actual - expected_val).abs() < 1e-12,
            "expected {expected_val}, got {actual}"
        );
    }
}

#[test]
fn bug3_two_delay_cycle_and_delay_output_node_are_bit_identical() {
    let source = r#"maac 1;
project cycle_project {
  score = [0q, 1/1000q];
  tail = 4/48000s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &z_delay:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node sine { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 1; }; }
node sum { type = "core.sum/1"; config = { channels = 1; }; }
node a_delay { type = "core.delay/1"; config = { channels = 1; frames = 1; }; }
node z_delay { type = "core.delay/1"; config = { channels = 1; frames = 2; }; }
node feedback_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1/2; }; }
connect z_feedback { from = &z_delay:out; to = &feedback_gain:in; }
connect x_source { from = &sine:out; to = &sum:in; }
connect feedback_to_sum { from = &feedback_gain:out; to = &sum:in; }
connect sum_to_a { from = &sum:out; to = &a_delay:in; }
connect a_to_z { from = &a_delay:out; to = &z_delay:in; }
pattern phrase { length = 1/1000q; note n { at = 0q; dur = 1/1000q; pitch = 12000Hz; velocity = 1; } }
track notes { target = &sine:events; }
place play { pattern = &phrase; track = &notes; at = 0q; }
"#;

    let plan = compile_source(source);
    let span = RenderSpan {
        start: 0,
        end: plan.output().total_frames,
    };
    let expected = render_span_plain(&plan, span, 1);

    for target in ["sine", "feedback_gain", "a_delay", "z_delay"] {
        let mut host = ScriptedInsertHost::identity(&[target]);
        let staged = render_chunked_with_host(&plan, span, 16, 1, &mut host);
        assert_eq!(
            bits(&staged),
            bits(&expected),
            "two-delay cycle with identity insert on `{target}` must be bit-identical"
        );
    }
}

// =========================================================================
// Bug 4: Multi-chunk preview renders with carried notes ending in chunk 2+
// =========================================================================

#[test]
fn bug4_preview_chunk2_releases_carried_notes_in_all_stages_without_hanging() {
    // At 60 bpm & 48 kHz: 1q = 48000 frames -> 1/480q = 100 frames.
    // - `a_pad` (stage 0, has host insert) has:
    //   * `done_before`: 0..200 (ends before preview origin 512)
    //   * `carried_c2`:  100..1200 (started before 512, ends in chunk 2: 1024..1536!)
    // - `z_lead` (stage 1, post-insert!) has:
    //   * `carried_c3`:  200..1700 (started before 512, ends in chunk 3: 1536..2048!)
    //   * `fresh_c2`:    1300..1400 (short note in chunk 2)
    //
    // Preview starts at frame 512 and renders 5 chunks of 512 frames (512..3072).
    // Past frame 1700 (with 0s release), ALL notes have ended so chunk 4 (2560..3072)
    // MUST be exact silence (0.0) — proving zero stuck/hanging notes!
    let source = r#"maac 1;
project p {
  score = [0q, 1/12q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &z_mix:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node a_pad { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.4; }; }
node z_lead { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.4; }; }
node z_mix { type = "core.sum/1"; config = { channels = 1; }; }

connect ca { from = &a_pad:out; to = &z_mix:in; }
connect cz { from = &z_lead:out; to = &z_mix:in; }

pattern pad_pat {
  length = 1/12q;
  note done_before { at = 0q; dur = 1/240q; pitch = C4; velocity = 0.8; }
  note carried_c2 { at = 1/480q; dur = 11/480q; pitch = A4; velocity = 0.8; }
}
pattern lead_pat {
  length = 1/12q;
  note carried_c3 { at = 1/240q; dur = 15/480q; pitch = E5; velocity = 0.8; }
  note fresh_c2 { at = 13/480q; dur = 1/480q; pitch = G5; velocity = 0.9; }
}

track t_pad { target = &a_pad:events; }
track t_lead { target = &z_lead:events; }
place pl_pad { pattern = &pad_pat; track = &t_pad; at = 0q; }
place pl_lead { pattern = &lead_pat; track = &t_lead; at = 0q; }
"#;

    let plan = compile_source(source);
    let preview_span = RenderSpan {
        start: 512,
        end: 3_072,
    };
    let expected_preview = render_span_plain(&plan, preview_span, 1);

    // Confirm baseline preview is audible while carried notes hold and silent past frame 1700.
    assert!(
        expected_preview[..600].iter().any(|&s| s.abs() > 0.1),
        "carried notes should sound in chunk 1"
    );
    assert!(
        expected_preview[(1_700 - 512)..].iter().all(|&s| s == 0.0),
        "baseline preview must be silent after all carried notes end"
    );

    let mut host = ScriptedInsertHost::identity(&["a_pad"]);
    let staged_preview = render_chunked_with_host(&plan, preview_span, 512, 1, &mut host);

    // Must be 100% bit-identical to plain preview render AND silent past frame 1700!
    assert_eq!(bits(&staged_preview), bits(&expected_preview));
    assert!(
        staged_preview[(1_700 - 512)..].iter().all(|&s| s == 0.0),
        "carried notes ending in chunk 2+ must NOT hang!"
    );
}

#[test]
fn bug4_preview_chunk2_joined_note_continues_carried_voice_identically() {
    // Tests the `unstarted` set fix on preview chunk 2+:
    // A carried note starts at frame 0, continues past preview origin 512,
    // and is joined (slurred) at frame 1200 (in chunk 2!) by a second note
    // ending at frame 1800 (in chunk 3!).
    // With a `slur = true` on a `connected = true` voice whose `tongue` envelope
    // restarts on a new voice, misclassifying the carried note as `unstarted` in
    // chunk 2 would start a fresh voice (audible burst + wrong pitch/phase).
    let source = r#"maac 1;
project p {
  score = [0q, 1/16q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &post:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

instrument reed {
  channels = 1;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &out:out;
    connected = true;
    node amp { type = "synth.adsr/1"; params = { attack = 5ms; sustain = 1; release = 2ms; }; }
    node osc { type = "synth.sine/1"; params = { level = 0.5; }; }
    node tongue { type = "synth.adsr/1"; config = { on_join = restart; }; params = { decay = 10ms; sustain = 0; }; }
    node hiss { type = "synth.noise/1"; params = { level = 0; }; }
    node out { type = "synth.mix/1"; config = { channels = 1; }; }
    modulate shape { from = &tongue:out; to = &hiss.params.level; depth = 0.5; }
    connect c_osc { from = &osc:out; to = &out:in; }
    connect c_hiss { from = &hiss:out; to = &out:in; }
  }
}

node solo { instrument = &reed; config = { voices = 2; }; }
node post { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
connect c0 { from = &solo:out; to = &post:in; }

pattern phrase {
  length = 1/16q;
  note first { at = 0q; dur = 1/40q; pitch = A4; velocity = 0.7; }
  note second { at = 1/40q; dur = 1/80q; pitch = B4; velocity = 0.7; slur = true; }
}
track t { target = &solo:events; }
place pl { pattern = &phrase; track = &t; at = 0q; }
"#;

    let plan = compile_source(source);
    let preview_span = RenderSpan {
        start: 512,
        end: 2_560,
    };
    let expected = render_span_plain(&plan, preview_span, 1);

    let mut host = ScriptedInsertHost::identity(&["solo"]);
    let staged = render_chunked_with_host(&plan, preview_span, 512, 1, &mut host);

    assert_eq!(bits(&staged), bits(&expected));
    // After second note ends (frame 1800) + 2ms release (~96 frames), tail settles to silence.
    assert!(
        staged[(2_048 - 512)..].iter().all(|&s| s == 0.0),
        "slurred carried note ending in chunk 3 must release cleanly"
    );
}

#[test]
fn bug1_and_bug2_core_modulation_example_with_multiple_inserts_is_bit_identical() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let entry = root.join("examples/core-modulation.maac");
    let bundle = load_bundle(&entry, &root).unwrap();
    let plan = compile_bundle_artifact_with_limits(&bundle, &PlanLimits::song()).unwrap();

    // Render 4096 frames across 8 chunks with inserts on multiple nodes in the
    // real core-modulation example (audio clips, core.kit/1, core.sine/1,
    // core.lfo/1, core.constant/1, fx.reverb/1, tempo ramps).
    let span = RenderSpan {
        start: 0,
        end: 4_096,
    };
    let expected = render_span_plain(&plan, span, 1);

    let mut host = ScriptedInsertHost::identity(&["kit", "mix", "room"]);
    let staged = render_chunked_with_host(&plan, span, 512, 1, &mut host);

    assert_eq!(bits(&staged), bits(&expected));
    for id in ["kit", "mix", "room"] {
        assert_eq!(host.calls_for(id).len(), 8);
    }
}

// =========================================================================
// Combined stress test: ALL 4 features together + checkpoint resume
// =========================================================================

#[test]
fn combined_lfo_post_insert_instruments_delay_and_multi_chunk_preview_are_bit_identical() {
    // Combines in a single graph:
    // - core.lfo/1 modulating both stage-0 and stage-2 nodes
    // - 2 host inserts (`a_lead`, `fx_mid`) creating 3 stages
    // - stage-2 instrument (`z_pad`) with mid-chunk short notes & carried notes
    // - core.delay/1 feedback loop (`delay` = 32 frames < chunk 512, inside stage 2,
    //   plus a second `outer_delay` = 600 frames >= chunk 512 feeding back across `fx_mid`!)
    let source = r#"maac 1;
project p {
  score = [0q, 1/12q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &z_out:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node a_lead { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.4; }; }
node fx_mid { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.8; }; }
node outer_delay { type = "core.delay/1"; config = { channels = 1; frames = 600; }; }
node outer_fb { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.25; }; }
node pre_mix { type = "core.sum/1"; config = { channels = 1; }; }

node z_pad { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.35; }; }
node z_loop_sum { type = "core.sum/1"; config = { channels = 1; }; }
node z_short_delay { type = "core.delay/1"; config = { channels = 1; frames = 32; }; }
node z_loop_fb { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.3; }; }
node z_out { type = "core.sum/1"; config = { channels = 1; }; }

connect c_lead { from = &a_lead:out; to = &pre_mix:in; }
connect c_outer_fb { from = &outer_fb:out; to = &pre_mix:in; }
connect c_pre_mid { from = &pre_mix:out; to = &fx_mid:in; }
connect c_mid_outer { from = &fx_mid:out; to = &outer_delay:in; }
connect c_outer_to_fb { from = &outer_delay:out; to = &outer_fb:in; }
connect c_mid_out { from = &fx_mid:out; to = &z_out:in; }

connect c_pad { from = &z_pad:out; to = &z_loop_sum:in; }
connect c_lfb { from = &z_loop_fb:out; to = &z_loop_sum:in; }
connect c_lsum_d { from = &z_loop_sum:out; to = &z_short_delay:in; }
connect c_ld_fb { from = &z_short_delay:out; to = &z_loop_fb:in; }
connect c_lsum_out { from = &z_loop_sum:out; to = &z_out:in; }

node lfo { type = "core.lfo/1"; config = { period = 1/80s; phase = 0; wave = triangle; }; }
modulate m_mid { from = &lfo:out; target = &fx_mid.params.gain; amount = 1/5; }
modulate m_lfb { from = &lfo:out; target = &z_loop_fb.params.gain; amount = 1/10; }

pattern p_lead {
  length = 1/12q;
  note carried_l { at = 0q; dur = 1/30q; pitch = A4; velocity = 0.8; }
}
pattern p_pad {
  length = 1/12q;
  note carried_p { at = 1/480q; dur = 13/480q; pitch = C5; velocity = 0.7; }
  note short_p { at = 1/160q; dur = 1/960q; pitch = G5; velocity = 0.9; }
}

track t_lead { target = &a_lead:events; }
track t_pad { target = &z_pad:events; }
place pl_lead { pattern = &p_lead; track = &t_lead; at = 0q; }
place pl_pad { pattern = &p_pad; track = &t_pad; at = 0q; }
"#;

    let plan = compile_source(source);
    let full_span = RenderSpan {
        start: 0,
        end: 3_072,
    };

    // 1. Exact chunked render from 0:
    let expected_exact = render_span_plain(&plan, full_span, 1);
    let mut exact_host = ScriptedInsertHost::identity(&["a_lead", "fx_mid"]);
    let staged_exact = render_chunked_with_host(&plan, full_span, 512, 1, &mut exact_host);
    assert_eq!(bits(&staged_exact), bits(&expected_exact));
    // outer_delay (600 >= 512) and z_short_delay (32, uncut inside stage 2) require ZERO sub-blocking!
    assert_eq!(exact_host.calls_for("a_lead").len(), 6);
    assert_eq!(exact_host.calls_for("fx_mid").len(), 6);

    // 2. Multi-chunk preview starting at frame 512 (carried notes end in chunks 2 & 3!):
    let preview_span = RenderSpan {
        start: 512,
        end: 3_072,
    };
    let expected_preview = render_span_plain(&plan, preview_span, 1);
    let mut preview_host = ScriptedInsertHost::identity(&["a_lead", "fx_mid"]);
    let staged_preview = render_chunked_with_host(&plan, preview_span, 512, 1, &mut preview_host);
    assert_eq!(bits(&staged_preview), bits(&expected_preview));

    // 3. Checkpoint resume into staged host rendering:
    let mut base_engine = DspEngine::new_artifact_with_limits(&plan, &PlanLimits::song()).unwrap();
    let checkpoints = base_engine
        .render_with_checkpoints_at(&[1_024], |_| Ok(()))
        .unwrap();
    let mut resumed = DspEngine::new_artifact_with_limits(&plan, &PlanLimits::song()).unwrap();
    resumed.restore_from(&checkpoints[0]).unwrap();
    let mut resume_host = ScriptedInsertHost::identity(&["a_lead", "fx_mid"]);
    let mut resumed_out = Vec::new();
    for start in (1_024..3_072u64).step_by(512) {
        resumed
            .render_chunk_with_host(
                RenderSpan {
                    start,
                    end: start + 512,
                },
                &mut resume_host,
                |frame| {
                    resumed_out.extend_from_slice(frame);
                    Ok(())
                },
            )
            .unwrap();
    }
    assert_eq!(bits(&resumed_out), bits(&expected_exact[1_024..]));
}

#[test]
fn host_override_plus_subblocked_feedback_insert_and_live_mutes_are_exact() {
    // Combines an external instrument override on `src` with an insert inside a
    // 16-frame feedback loop (forcing sub-blocks of 16 within 64-frame chunks),
    // verifying `chunk_t` indexing into `override_buffers` across sub-blocks.
    struct OverrideAndInsertHost {
        insert_gain: f64,
    }

    impl HostProcessor for OverrideAndInsertHost {
        fn has_any_active(&self) -> bool {
            true
        }
        fn has_instrument_override(&self, node_id: &str) -> bool {
            node_id == "src"
        }
        fn has_node_insert(&self, node_id: &str) -> bool {
            node_id == "fb"
        }
        fn has_master_insert(&self) -> bool {
            false
        }
        fn process_instrument(
            &mut self,
            _node_id: &str,
            ctx: HostBlockContext,
            _events: &[HostNoteEvent],
            channels: usize,
            out: &mut [f64],
        ) {
            // Emit a unique ramp value per absolute frame so any wrong sub-block
            // offset in `override_buffers` immediately fails the exact check.
            for t in 0..ctx.frames {
                let sample = (ctx.start_frame + t as u64 + 1) as f64 * 0.001;
                for ch in 0..channels {
                    out[t * channels + ch] = sample;
                }
            }
        }
        fn process_node_insert(
            &mut self,
            _node_id: &str,
            _ctx: HostBlockContext,
            _channels: usize,
            io: &mut [f64],
        ) {
            for s in io {
                *s *= self.insert_gain;
            }
        }
        fn process_master_insert(
            &mut self,
            _ctx: HostBlockContext,
            _channels: usize,
            _io: &mut [f64],
        ) {
        }
        fn reset(&mut self, _sample_rate_hz: f64, _max_block_frames: usize) {}
    }

    let source = r#"maac 1;
project p {
  score = [0q, 1/375q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &sum:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node src { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0; }; }
node sum { type = "core.sum/1"; config = { channels = 1; }; }
node delay { type = "core.delay/1"; config = { channels = 1; frames = 16; }; }
node fb { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1/2; }; }
connect c0 { from = &src:out; to = &sum:in; }
connect c1 { from = &delay:out; to = &fb:in; }
connect c2 { from = &fb:out; to = &sum:in; }
connect c3 { from = &sum:out; to = &delay:in; }
"#;

    let plan = compile_source(source);
    let total = plan.output().total_frames; // 128 frames
    assert_eq!(total, 128);
    let mut host = OverrideAndInsertHost { insert_gain: 0.5 };
    let out = render_chunked_with_host(
        &plan,
        RenderSpan {
            start: 0,
            end: total,
        },
        64,
        1,
        &mut host,
    );

    // Exact recurrence: y[n] = (n + 1) * 0.001 + (if n >= 16 { 0.25 * y[n - 16] } else { 0.0 })
    let mut expected = vec![0.0_f64; total as usize];
    for n in 0..total as usize {
        let dry = (n + 1) as f64 * 0.001;
        let wet = if n >= 16 {
            0.25 * expected[n - 16]
        } else {
            0.0
        };
        expected[n] = dry + wet;
    }
    for (n, (&actual, &exp)) in out.iter().zip(&expected).enumerate() {
        assert!(
            (actual - exp).abs() < 1e-12,
            "frame {n}: expected {exp}, got {actual}"
        );
    }

    // Also verify live mute ramp bit-identity between plain render_chunk and
    // staged render_chunk_with_host (identity insert).
    let mute_source = r#"maac 1;
project p {
  score = [0q, 1/50q];
  tail = 0s;
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}
tempo clock { points = [(0q, 60bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node a { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node b { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect ca { from = &a:out; to = &mix:in; }
connect cb { from = &b:out; to = &mix:in; }
pattern pat { length = 1/50q; note n { at = 0q; dur = 1/50q; pitch = A4; velocity = 1; } }
track ta { target = &a:events; }
track tb { target = &b:events; }
place pa { pattern = &pat; track = &ta; at = 0q; }
place pb { pattern = &pat; track = &tb; at = 0q; }
"#;
    let mute_plan = compile_source(mute_source);
    let muted: std::collections::HashSet<String> = ["b".to_owned()].into_iter().collect();

    let mut plain_eng = DspEngine::new_artifact(&mute_plan).unwrap();
    plain_eng.set_muted_nodes(&muted);
    let mut plain_out = Vec::new();
    for start in (0..512u64).step_by(256) {
        plain_eng
            .render_chunk(
                RenderSpan {
                    start,
                    end: start + 256,
                },
                |f| {
                    plain_out.extend_from_slice(f);
                    Ok(())
                },
            )
            .unwrap();
    }

    let mut staged_eng = DspEngine::new_artifact(&mute_plan).unwrap();
    staged_eng.set_muted_nodes(&muted);
    let mut id_host = ScriptedInsertHost::identity(&["a"]);
    let mut staged_out = Vec::new();
    for start in (0..512u64).step_by(256) {
        staged_eng
            .render_chunk_with_host(
                RenderSpan {
                    start,
                    end: start + 256,
                },
                &mut id_host,
                |f| {
                    staged_out.extend_from_slice(f);
                    Ok(())
                },
            )
            .unwrap();
    }
    assert_eq!(bits(&staged_out), bits(&plain_out));
}
