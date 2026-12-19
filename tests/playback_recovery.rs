//! Regression tests for GitHub Issue #85:
//! 1. Edit-after-error recovery when the ring is full or finished (no manual seek).
//! 2. Seeking during error recovery clears `last_error` and keeps underrun counting active.
//! 3. `Playback::drop()`, `Playback::seek()`, and superseding edits return promptly
//!    during `hold == true` catch-up (when the old plan finishes before a longer new plan).
//! 4. Sticky taint tracking prevents live mutes, live parameter overrides, and active
//!    `HostProcessor` hooks from poisoning `history`, `loop_cache`, `Wake::Loop`, or
//!    `Wake::Edit` fast-switches after being cleared/detached.

use std::collections::HashSet;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use maac::dsp::{
    BackgroundSession, CheckpointSet, DspEngine, HostBlockContext, HostNoteEvent, HostProcessor,
    Playback, PlaybackConfig, RenderSpan, Reuse, SessionPolicy,
};
use maac::plan::PlanLimits;
use maac::{PlanArtifact, SourceBundle};

#[path = "common/song_edits.rs"]
mod song_edits;
use song_edits::*;

const SPACING: u64 = 4_801;
const WAIT: Duration = Duration::from_secs(60);

fn limits() -> PlanLimits {
    PlanLimits::song()
}

fn bits(frames: &[f64]) -> Vec<u64> {
    frames.iter().map(|sample| sample.to_bits()).collect()
}

fn compile_text(text: String) -> PlanArtifact {
    maac::compiler::compile_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", text),
        &limits(),
    )
    .unwrap()
}

fn render_full(plan: &PlanArtifact) -> Vec<f64> {
    let mut out = Vec::new();
    DspEngine::new_artifact_with_limits(plan, &limits())
        .unwrap()
        .render(|frame| {
            out.extend_from_slice(frame);
            Ok(())
        })
        .unwrap();
    out
}

fn stereo_version(song: &Song) -> PlanArtifact {
    let stereo = compile_text(
        source(song)
            .replace("output = &fader:out;", "output = &wide:out;")
            .replace(
                "node fader {",
                "node wide { type = \"core.matrix/1\"; config = { inputs = 1; outputs = 2; \
                 coefficients = [[3/4], [1/2]]; }; }\n\
                 connect fader_wide { from = &fader:out; to = &wide:in; }\nnode fader {",
            ),
    );
    assert_eq!(stereo.output().channels, 2);
    stereo
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn read_exactly(play: &Playback, frames: usize, size: usize) -> Vec<f64> {
    let channels = play.channels();
    let mut out = Vec::with_capacity(frames * channels);
    let mut buffer = vec![0.0; size * channels];
    let started = Instant::now();
    while out.len() < frames * channels {
        let want = size.min(frames - out.len() / channels);
        let got = play.read(&mut buffer[..want * channels]);
        out.extend_from_slice(&buffer[..got * channels]);
        if got == 0 {
            let status = play.status();
            assert!(status.last_error.is_none(), "{status:?}");
            assert!(started.elapsed() < WAIT, "playback stalled: {status:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    out
}

fn read_to_end(play: &Playback, size: usize) -> Vec<f64> {
    let channels = play.channels();
    let mut out = Vec::new();
    let mut buffer = vec![0.0; size * channels];
    let started = Instant::now();
    loop {
        let got = play.read(&mut buffer);
        out.extend_from_slice(&buffer[..got * channels]);
        if got == 0 {
            let status = play.status();
            assert!(status.last_error.is_none(), "{status:?}");
            if status.ended {
                return out;
            }
            assert!(started.elapsed() < WAIT, "playback stalled: {status:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn base_config() -> PlaybackConfig {
    PlaybackConfig {
        lead_frames: 2_048,
        chunk_frames: 512,
        pause_prerender: false,
        preview_preroll_frames: 0,
        approximate_start: false,
        ..PlaybackConfig::default()
    }
}

// ---- Bug 1: edit-after-error recovery without manual seek -----------------

#[test]
fn edit_after_error_recovers_while_ring_is_full_without_seek() {
    let song = base_song(6);
    let plan = compile(&song).unwrap();
    let stereo = stereo_version(&song);
    let fresh = render_full(&plan);

    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg.play(0, base_config()).unwrap();

    // Let the producer completely fill the ring so `ring.buffered >= ctx.lead`.
    wait_for("ring to fill", WAIT, || {
        play.status().buffered_frames >= 2_048
    });

    // Push a format-incompatible edit while the ring is full (and do NOT read or seek).
    bg.update(&stereo);
    wait_for("format error", Duration::from_secs(5), || {
        play.status().last_error.is_some()
    });
    assert!(
        play.status().buffered_frames >= 2_048,
        "ring should still be full when the error occurs"
    );

    // Fix the score without reading or calling `seek()`: recovery must happen automatically.
    bg.update(&plan);
    wait_for(
        "error to clear without seek",
        Duration::from_secs(5),
        || play.status().last_error.is_none(),
    );

    let got = read_to_end(&play, 512);
    assert_eq!(bits(&fresh), bits(&got));
    assert!(play.status().ended);
    assert!(play.status().last_error.is_none());
}

#[test]
fn edit_after_error_recovers_with_edit_debounce_while_ring_is_full() {
    let song = base_song(6);
    let plan = compile(&song).unwrap();
    let stereo = stereo_version(&song);
    let fresh = render_full(&plan);

    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                edit_debounce: Duration::from_millis(40),
                ..base_config()
            },
        )
        .unwrap();

    wait_for("ring to fill", WAIT, || {
        play.status().buffered_frames >= 2_048
    });

    bg.update(&stereo);
    wait_for("debounced format error", Duration::from_secs(5), || {
        play.status().last_error.is_some()
    });

    bg.update(&plan);
    wait_for("debounced error recovery", Duration::from_secs(5), || {
        play.status().last_error.is_none()
    });

    let got = read_exactly(&play, 4_096, 512);
    let channels = play.channels();
    assert_eq!(bits(&fresh[..4_096 * channels]), bits(&got));
}

#[test]
fn edit_after_failed_seek_from_ended_state_recovers_without_another_seek() {
    let song = base_song(1);
    let plan = compile(&song).unwrap();
    let stereo = stereo_version(&song);
    let fresh = render_full(&plan);
    let total = plan.output().total_frames;

    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg.play(total - 512, base_config()).unwrap();

    // Reach clean ended state (`ring.finished == true`, `idle_until_seek(ctx, None)`).
    let _ = read_to_end(&play, 512);
    assert!(play.status().ended);

    // Load a broken plan and seek into it so `take_seek` errors inside `idle_until_seek`.
    bg.update(&stereo);
    play.seek(0);
    wait_for("seek error", Duration::from_secs(5), || {
        play.status().last_error.is_some()
    });

    // Fixing the plan must recover automatically without needing another manual seek.
    bg.update(&plan);
    wait_for("recovery after failed seek", Duration::from_secs(5), || {
        play.status().last_error.is_none()
    });

    let got = read_exactly(&play, 2_048, 512);
    let channels = play.channels();
    assert_eq!(bits(&fresh[..2_048 * channels]), bits(&got));
}

// ---- Bug 2: seek during resync_after_error clears last_error & underruns --

#[test]
fn seek_during_error_resync_clears_last_error_and_preserves_underrun_counting() {
    let song = base_song(6);
    let plan = compile(&song).unwrap();
    let stereo = stereo_version(&song);
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);

    let bg = Arc::new(
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap(),
    );
    let play = bg.play(0, base_config()).unwrap();

    wait_for("initial fill", WAIT, || {
        play.status().buffered_frames >= 2_048
    });

    // Put playback into the error idle loop.
    bg.update(&stereo);
    wait_for("format error", Duration::from_secs(5), || {
        play.status().last_error.is_some()
    });

    // Hold `shared.state` from a helper thread inside `BackgroundSession::render`
    // so `resync_after_error`'s `sync()` deterministically blocks while we call `seek()`.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let bg_holder = Arc::clone(&bg);
    let holder = std::thread::spawn(move || {
        let mut signalled = false;
        bg_holder
            .render(0, 64, |_| {
                if !signalled {
                    signalled = true;
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                }
                Ok(())
            })
            .unwrap();
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("holder thread should acquire session state");

    // Trigger `resync_after_error` with a valid edit; it will block in `sync()`.
    bg.update(&plan);
    std::thread::sleep(Duration::from_millis(30));

    // Seek while `resync_after_error` is blocked inside `sync()`.
    play.seek(0);
    let _ = release_tx.send(());
    holder.join().unwrap();

    // Playback must resume cleanly with `last_error == None` and exact frames.
    let got = read_exactly(&play, 4_096, 512);
    assert_eq!(bits(&fresh[..4_096 * channels]), bits(&got));
    let st = play.status();
    assert!(
        st.last_error.is_none(),
        "stale seek error must not persist in last_error: {st:?}"
    );

    // Underrun counting must still work (a read much larger than `lead_frames` forces a short read).
    let underruns_before = st.underruns;
    let mut big = vec![0.0; 20_000 * channels];
    let got_big = play.read(&mut big);
    assert!(got_big < 20_000, "expected short read to trigger underrun");
    let st_after = play.status();
    assert!(
        st_after.last_error.is_none(),
        "last_error should remain None: {st_after:?}"
    );
    assert!(
        st_after.underruns > underruns_before,
        "underrun counting must remain active after seek recovery: before={underruns_before}, after={}",
        st_after.underruns
    );
}

#[test]
fn seek_while_resync_fails_on_broken_plan_still_clears_last_error() {
    let song = base_song(6);
    let plan = compile(&song).unwrap();
    let stereo = stereo_version(&song);
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);

    let bg = Arc::new(
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap(),
    );
    let play = bg.play(0, base_config()).unwrap();

    wait_for("initial fill", WAIT, || {
        play.status().buffered_frames >= 2_048
    });

    bg.update(&stereo);
    wait_for("initial format error", Duration::from_secs(5), || {
        play.status().last_error.is_some()
    });

    // Hold `shared.state` while submitting a second broken plan (`stereo`) so
    // `resync_after_error` blocks inside `sync()` on a plan that will fail `check_format`.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let bg_holder = Arc::clone(&bg);
    let holder = std::thread::spawn(move || {
        let mut signalled = false;
        bg_holder
            .render(0, 64, |_| {
                if !signalled {
                    signalled = true;
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                }
                Ok(())
            })
            .unwrap();
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("holder thread should acquire session state");

    bg.update(&stereo);
    std::thread::sleep(Duration::from_millis(30));

    // Now fix the plan and seek while the stale `resync_after_error` is about to fail.
    bg.update(&plan);
    play.seek(0);
    let _ = release_tx.send(());
    holder.join().unwrap();

    let got = read_exactly(&play, 4_096, 512);
    assert_eq!(bits(&fresh[..4_096 * channels]), bits(&got));
    let st = play.status();
    assert!(
        st.last_error.is_none(),
        "stale error from pre-seek resync must not persist: {st:?}"
    );
}

// ---- Bug 3: drop / seek / edit during `hold == true` catch-up -------------

fn compile_long_pair() -> (PlanArtifact, PlanArtifact) {
    let song = base_song(4);
    // `short_plan` is 120q (~60s = 2,928,000 frames) with notes only in the opening 8q
    // so prerendering its checkpoints is very fast.
    let short_src = source(&song).replace("score = [0q, 8q];", "score = [0q, 120q];");

    // `long_plan` is 122q (`new_total > old total`), edits frame 0 (`-12dB -> -10dB`),
    // and places bowed strings + winds continuously across all 120q so an un-cancelled
    // `chase()` from frame 0 to `short_total` takes seconds on one thread.
    let mut repeats = String::new();
    for bar in 1..15 {
        let at_q = bar * 8;
        repeats.push_str(&format!(
            "place line_rep_{bar} {{ pattern = &line; track = &strings_line; at = {at_q}q; }}\n\
             place chords_rep_{bar} {{ pattern = &chords; track = &winds_line; at = {at_q}q; }}\n"
        ));
    }
    let long_src = source(&song)
        .replace("score = [0q, 8q];", "score = [0q, 122q];")
        .replace("(0/2q, -12dB, linear)", "(0/2q, -10dB, linear)")
        .replace(
            "instrument bowed {",
            &format!("{repeats}instrument bowed {{"),
        );

    let short_plan = compile_text(short_src);
    let long_plan = compile_text(long_src);
    assert!(
        long_plan.output().total_frames > short_plan.output().total_frames,
        "new_total must exceed old total"
    );
    let reference = CheckpointSet::without_checkpoints(&short_plan, &limits()).unwrap();
    assert!(
        matches!(
            reference.reuse_for(&long_plan).unwrap(),
            Reuse::Full(_) | Reuse::From(0)
        ),
        "expected edit at frame 0 so catch-up chases from frame 0"
    );
    (short_plan, long_plan)
}

fn enter_hold_catch_up(
    short_plan: &PlanArtifact,
    long_plan: &PlanArtifact,
) -> (BackgroundSession, Playback) {
    let total = short_plan.output().total_frames;
    // Pre-populate checkpoints on `short_plan` so starting near its end is fast.
    let policy = SessionPolicy::new(240_000).with_prerender_threads(4);
    let bg = BackgroundSession::new_with(short_plan, &limits(), policy, true).unwrap();
    assert!(bg.wait_idle(WAIT));
    // Disable background prerender so the worker does not compete with or finish
    // checkpoints for `long_plan` during the test.
    bg.set_auto_prerender(false);

    // Start `2 * lead_frames` before `short_plan`'s end so the initial ring fill stops
    // strictly before `total` (leaving the producer in `play_engine`, not `idle_until_seek`),
    // with `preview_preroll_frames = 0` (`live == false`) and 1 render thread.
    let play = bg
        .play(
            total - 4_096,
            PlaybackConfig {
                lead_frames: 2_048,
                chunk_frames: 512,
                pause_prerender: true,
                preview_preroll_frames: 0,
                approximate_start: false,
                render_threads: Some(1),
                ..PlaybackConfig::default()
            },
        )
        .unwrap();

    // Wait for initial lead to fill (`pos = total - 2_048 < total`), then submit the
    // longer edit so `play_engine` enters `catch_up` (`stale == true`).
    wait_for("initial lead before end", WAIT, || {
        play.status().buffered_frames >= 2_048
    });
    bg.update(long_plan);
    wait_for("catch_up to start", Duration::from_secs(5), || {
        play.status().stale
    });

    // Drain 2,048 frames so `old` renders its final 2,048 frames to `total`, hitting
    // `old.is_some() && !live && *pos >= total && new_total > total` -> `hold = true`.
    let _ = read_exactly(&play, 2_048, 512);
    wait_for("stale hold catch-up", Duration::from_secs(5), || {
        let st = play.status();
        st.stale && st.position + st.buffered_frames >= total
    });
    (bg, play)
}

#[test]
fn drop_during_hold_catch_up_returns_promptly() {
    let (short_plan, long_plan) = compile_long_pair();
    let (_bg, play) = enter_hold_catch_up(&short_plan, &long_plan);

    let drop_started = Instant::now();
    drop(play);
    let elapsed = drop_started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "Playback::drop() hung during hold=true catch-up: took {elapsed:?}"
    );
}

#[test]
fn seek_and_superseded_edit_during_hold_catch_up_return_promptly() {
    let (short_plan, long_plan) = compile_long_pair();
    let channels = usize::from(long_plan.output().channels);
    let mut head_long = Vec::new();
    DspEngine::new_artifact_with_limits(&long_plan, &limits())
        .unwrap()
        .render_span(
            RenderSpan {
                start: 0,
                end: 2_048,
            },
            |frame| {
                head_long.extend_from_slice(frame);
                Ok(())
            },
        )
        .unwrap();

    // 1. Seek during `hold == true` must abort `chase()` promptly and resume at frame 0.
    {
        let (_bg, play) = enter_hold_catch_up(&short_plan, &long_plan);
        let seek_started = Instant::now();
        play.seek(0);
        wait_for(
            "seek from hold catch-up to produce frames",
            Duration::from_millis(750),
            || play.status().buffered_frames >= 512,
        );
        let elapsed = seek_started.elapsed();
        assert!(
            elapsed < Duration::from_millis(750),
            "Playback::seek() hung during hold=true catch-up: took {elapsed:?}"
        );
        let got = read_exactly(&play, 2_048, 512);
        assert_eq!(bits(&head_long[..2_048 * channels]), bits(&got));
        assert!(play.status().last_error.is_none());
    }

    // 2. A superseding edit during `hold == true` (when `old` is already exhausted)
    //    must abort `chase()` promptly and adopt the newer plan cleanly without hanging.
    {
        let (bg, play) = enter_hold_catch_up(&short_plan, &long_plan);
        let edit_started = Instant::now();
        // Revert to `short_plan`, whose length is already `<= pos` (`old_total`).
        bg.update(&short_plan);
        let _ = read_to_end(&play, 512);
        let elapsed = edit_started.elapsed();
        assert!(
            elapsed < Duration::from_millis(750),
            "superseding edit hung during hold=true catch-up: took {elapsed:?}"
        );
        let st = play.status();
        assert!(st.ended && st.last_error.is_none(), "{st:?}");
    }
}

// ---- Bug 4: sticky taint tracking preserves strict f64 bit-identity -------

struct ToggleHost {
    active: bool,
    override_node: String,
    resets: usize,
}

impl HostProcessor for ToggleHost {
    fn has_any_active(&self) -> bool {
        self.active
    }
    fn has_instrument_override(&self, node_id: &str) -> bool {
        self.active && node_id == self.override_node
    }
    fn has_node_insert(&self, _node_id: &str) -> bool {
        false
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
        for frame in 0..ctx.frames {
            let sample = 0.25 * ((ctx.start_frame + frame as u64) as f64 * 0.07).sin();
            for ch in 0..channels {
                out[frame * channels + ch] = sample;
            }
        }
    }
    fn process_node_insert(
        &mut self,
        _node_id: &str,
        _ctx: HostBlockContext,
        _channels: usize,
        _io: &mut [f64],
    ) {
    }
    fn process_master_insert(&mut self, _ctx: HostBlockContext, _channels: usize, _io: &mut [f64]) {
    }
    fn reset(&mut self, _sample_rate_hz: f64, _max_block_frames: usize) {
        self.resets += 1;
    }
}

#[test]
fn dsp_engine_live_taint_is_sticky_until_reset_or_restore() {
    let plan = compile(&base_song(3)).unwrap();
    let mut engine = DspEngine::new_artifact_with_limits(&plan, &limits()).unwrap();
    assert!(!engine.is_live_tainted());

    // Capture a clean checkpoint at frame 512.
    engine
        .render_chunk(RenderSpan { start: 0, end: 512 }, |_| Ok(()))
        .unwrap();
    assert!(!engine.is_live_tainted());
    let clean_cp = engine.chunk_checkpoint().unwrap();

    // Invalid live parameter calls must not taint the engine.
    assert!(!engine.set_live_param("nonexistent", "gain", 0.5));
    assert!(!engine.set_live_param("feedback", "gain", -99.0));
    assert!(!engine.set_live_param("feedback", "gain", f64::NAN));
    assert!(!engine.has_live_params());
    assert!(!engine.is_live_tainted());

    // Valid live param sets sticky taint that persists even after `clear_live_params()`.
    assert!(engine.set_live_param("feedback", "gain", 0.0));
    assert!(engine.has_live_params());
    assert!(engine.is_live_tainted());
    engine.clear_live_params();
    assert!(!engine.has_live_params());
    assert!(engine.is_live_tainted());

    // `reset()` clears taint when no live controls remain active.
    engine.reset();
    assert!(!engine.is_live_tainted());

    // Live mute sets sticky taint that persists after unmuting and completing the fade.
    engine.set_muted_nodes(&HashSet::from(["strings".to_string()]));
    assert!(engine.has_live_mutes());
    assert!(engine.is_live_tainted());
    engine
        .render_chunk(RenderSpan { start: 0, end: 512 }, |_| Ok(()))
        .unwrap();
    engine.set_muted_nodes(&HashSet::new());
    engine
        .render_chunk(
            RenderSpan {
                start: 512,
                end: 1_536,
            },
            |_| Ok(()),
        )
        .unwrap();
    assert!(!engine.has_live_mutes());
    assert!(engine.is_live_tainted());

    // Restoring a clean checkpoint clears taint.
    engine.restore_from(&clean_cp).unwrap();
    assert!(!engine.is_live_tainted());

    // Inactive host does not taint; active host sets sticky taint.
    let mut host = ToggleHost {
        active: false,
        override_node: "strings".into(),
        resets: 0,
    };
    engine
        .render_chunk_with_host(
            RenderSpan {
                start: 512,
                end: 1_024,
            },
            &mut host,
            |_| Ok(()),
        )
        .unwrap();
    assert!(!engine.is_live_tainted());

    host.active = true;
    engine
        .render_chunk_with_host(
            RenderSpan {
                start: 1_024,
                end: 1_536,
            },
            &mut host,
            |_| Ok(()),
        )
        .unwrap();
    assert!(engine.is_live_tainted());

    host.active = false;
    engine
        .render_chunk_with_host(
            RenderSpan {
                start: 1_536,
                end: 2_048,
            },
            &mut host,
            |_| Ok(()),
        )
        .unwrap();
    assert!(engine.is_live_tainted());
}

#[test]
fn live_mute_toggle_off_does_not_taint_loop_cache() {
    let plan = compile(&base_song(3)).unwrap();
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);
    let loop_span = RenderSpan {
        start: 8_192,
        end: 14_336,
    };
    let pass_len = (loop_span.end - loop_span.start) as usize;

    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                loop_range: Some(loop_span),
                ..base_config()
            },
        )
        .unwrap();

    // Mute both instruments early, render past lead so the reverb/delay state diverges,
    // then unmute well before `loop_span.start` so the 5 ms unmute ramp completes before 8,192.
    play.set_muted_nodes(HashSet::from(["strings".into(), "winds".into()]));
    let _muted_intro = read_exactly(&play, 3_072, 512);
    play.set_muted_nodes(HashSet::new());
    let _rest_of_intro = read_exactly(&play, (loop_span.start as usize) - 3_072, 512);

    // Pass 1 still carries tainted reverb/delay tails from the muted intro.
    let pass1 = read_exactly(&play, pass_len, 512);
    let exact_loop = &fresh[loop_span.start as usize * channels..loop_span.end as usize * channels];
    assert_ne!(
        bits(exact_loop),
        bits(&pass1),
        "test setup sanity check: pass 1 should carry divergent tails from earlier live mute"
    );

    // Pass 2 and Pass 3 must NOT reuse a tainted `loop_cache` snapshot: they must be
    // 100% f64 bit-identical to a clean offline render!
    let pass2 = read_exactly(&play, pass_len, 512);
    let pass3 = read_exactly(&play, pass_len, 512);
    assert_eq!(
        bits(exact_loop),
        bits(&pass2),
        "loop pass 2 after live mute toggle-off must be bit-identical"
    );
    assert_eq!(
        bits(exact_loop),
        bits(&pass3),
        "loop pass 3 after live mute toggle-off must be bit-identical"
    );
}

#[test]
fn live_param_clear_does_not_taint_history_or_fast_switch_or_wake_loop() {
    let song = base_song(3);
    let plan = compile(&song).unwrap();
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);
    let reference = CheckpointSet::without_checkpoints(&plan, &limits()).unwrap();

    // Build an edited plan that only changes the final fader knot at 12/2q = 144,000 frames
    // (well past playhead ~28,000), so `Reuse::From(bound)` has `bound >= pos`.
    let future_plan =
        compile_text(source(&song).replace("(12/2q, -9dB, step)", "(12/2q, -3dB, step)"));
    assert!(
        matches!(
            reference.reuse_for(&future_plan).unwrap(),
            Reuse::From(bound) if bound >= 40_000
        ),
        "expected future-only edit reuse bound >= 40_000, got {:?}",
        reference.reuse_for(&future_plan).unwrap()
    );
    let fresh_future = render_full(&future_plan);

    // 1. Future-only edit after clearing a live param must NOT fast-switch on tainted state.
    {
        let bg = BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false)
            .unwrap();
        let play = bg.play(0, base_config()).unwrap();

        // Perturb `feedback.gain` early, then clear well before `HISTORY_EVERY` (24,000).
        play.set_live_param("feedback", "gain", 0.0);
        let _ = read_exactly(&play, 6_144, 512);
        play.clear_live_params();
        // Advance past `HISTORY_EVERY` (24,000) so untamed code would snapshot tainted `history`.
        let _ = read_exactly(&play, 22_528, 512);

        bg.update(&future_plan);
        wait_for("switch to future edit", WAIT, || {
            let st = play.status();
            !st.stale && st.switches.last().is_some_and(|s| s.generation == 1)
        });
        let switch_frame = play.status().switches.last().unwrap().frame;
        assert!(
            switch_frame < 60_000,
            "switch happened too late: {switch_frame}"
        );

        // Skip any remaining buffered frames from before the switch.
        let pos = play.status().position;
        if pos < switch_frame {
            let _ = read_exactly(&play, (switch_frame - pos) as usize, 512);
        }
        let after_switch = read_exactly(&play, 8_192, 512);
        assert_eq!(
            bits(
                &fresh_future[switch_frame as usize * channels
                    ..(switch_frame as usize + 8_192) * channels]
            ),
            bits(&after_switch),
            "frames after future-only edit switch must be 100% bit-identical after live param clear"
        );
    }

    // 2. Dynamic `set_loop` (`Wake::Loop` with `tail == pos == span.start`) after clearing
    //    live controls must NOT snapshot tainted state into `loop_cache`.
    {
        let bg = BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false)
            .unwrap();
        let play = bg.play(0, base_config()).unwrap();

        play.set_live_param("feedback", "gain", 0.0);
        let _ = read_exactly(&play, 4_096, 512);
        play.clear_live_params();
        // Drain a bit after clearing, then wait for ring to fill to an exact tail frame.
        let _ = read_exactly(&play, 4_096, 512);
        wait_for("ring fill", WAIT, || play.status().buffered_frames >= 2_048);
        let st = play.status();
        let tail = st.position + st.buffered_frames;
        let span = RenderSpan {
            start: tail,
            end: tail + 6_144,
        };
        // `tail == pos == span.start` hits the `Wake::Loop` fast-path!
        play.set_loop(Some(span)).unwrap();

        // Drain up to `span.start`, read tainted Pass 1, then verify Pass 2 is bit-identical.
        let to_start = (span.start - play.status().position) as usize;
        if to_start > 0 {
            let _ = read_exactly(&play, to_start, 512);
        }
        let pass_len = (span.end - span.start) as usize;
        let _pass1 = read_exactly(&play, pass_len, 512);
        let pass2 = read_exactly(&play, pass_len, 512);
        assert_eq!(
            bits(&fresh[span.start as usize * channels..span.end as usize * channels]),
            bits(&pass2),
            "loop pass 2 after Wake::Loop on tainted engine must be bit-identical"
        );
    }

    // 3. Past-playhead edit after `HISTORY_EVERY` (24,000) must NOT restore a tainted
    //    `history` snapshot into `catch_up`.
    {
        let mut mid_song = song.clone();
        mid_song.next_name += 1;
        mid_song.notes.push(Note {
            name: format!("extra_{}", mid_song.next_name),
            strings: false,
            at: 6, // 6/2q = 72,000 frames (past 24,000 and 48,000 HISTORY_EVERY ticks)
            dur: 2,
            pitch: 4,
            velocity: 7,
            slide_ms: 0,
            slur: false,
        });
        let mid_plan = compile(&mid_song).unwrap();
        let reuse = reference.reuse_for(&mid_plan).unwrap();
        assert!(
            matches!(reuse, Reuse::From(bound) if (48_000..=72_000).contains(&bound)),
            "expected mid-song reuse bound in 48_000..=72_000, got {reuse:?}"
        );
        let fresh_mid = render_full(&mid_plan);

        let bg = BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false)
            .unwrap();
        let play = bg.play(0, base_config()).unwrap();

        // Taint early via live param, clear well before 24,000, then advance past 76,000
        // (past both `HISTORY_EVERY` multiples and the edit's 72,000 reuse bound).
        play.set_live_param("feedback", "gain", 0.0);
        let _ = read_exactly(&play, 6_144, 512);
        play.clear_live_params();
        let _ = read_exactly(&play, 71_680, 512);

        bg.update(&mid_plan);
        wait_for("catch-up switch to mid-song edit", WAIT, || {
            let st = play.status();
            !st.stale && st.switches.last().is_some_and(|s| s.generation == 1)
        });
        let switch_frame = play.status().switches.last().unwrap().frame;
        let pos = play.status().position;
        if pos < switch_frame {
            let _ = read_exactly(&play, (switch_frame - pos) as usize, 512);
        }
        let after_switch = read_exactly(&play, 8_192, 512);
        assert_eq!(
            bits(
                &fresh_mid
                    [switch_frame as usize * channels..(switch_frame as usize + 8_192) * channels]
            ),
            bits(&after_switch),
            "frames after mid-song catch-up must not reuse tainted history snapshots"
        );
    }
}

#[test]
fn active_host_processor_detaching_does_not_taint_loop_cache_or_fast_switch() {
    let song = base_song(3);
    let plan = compile(&song).unwrap();
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);

    // 1. Detaching an active host before `loop.start` must not poison `loop_cache`.
    {
        let loop_span = RenderSpan {
            start: 8_192,
            end: 14_336,
        };
        let pass_len = (loop_span.end - loop_span.start) as usize;
        let bg = BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false)
            .unwrap();
        let play = bg
            .play(
                0,
                PlaybackConfig {
                    loop_range: Some(loop_span),
                    ..base_config()
                },
            )
            .unwrap();

        let host = Arc::new(Mutex::new(ToggleHost {
            active: true,
            override_node: "strings".into(),
            resets: 0,
        }));
        play.set_host_processor(Some(host));
        play.seek(0);

        let _host_intro = read_exactly(&play, 3_072, 512);
        // Detach host well before `loop_span.start`.
        play.set_host_processor(None);
        let _rest_of_intro = read_exactly(&play, (loop_span.start as usize) - 3_072, 512);

        let exact_loop =
            &fresh[loop_span.start as usize * channels..loop_span.end as usize * channels];
        let pass1 = read_exactly(&play, pass_len, 512);
        assert_ne!(
            bits(exact_loop),
            bits(&pass1),
            "test setup sanity check: pass 1 should carry host-perturbed reverb/delay tails"
        );

        let pass2 = read_exactly(&play, pass_len, 512);
        assert_eq!(
            bits(exact_loop),
            bits(&pass2),
            "loop pass 2 after detaching active host must be bit-identical"
        );
    }

    // 2. Detaching an active host before a future-only edit must not fast-switch tainted state.
    {
        let future_plan =
            compile_text(source(&song).replace("(12/2q, -9dB, step)", "(12/2q, -3dB, step)"));
        let fresh_future = render_full(&future_plan);
        let bg = BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false)
            .unwrap();
        let play = bg.play(0, base_config()).unwrap();

        let host = Arc::new(Mutex::new(ToggleHost {
            active: true,
            override_node: "strings".into(),
            resets: 0,
        }));
        play.set_host_processor(Some(host));
        play.seek(0);

        let _ = read_exactly(&play, 4_096, 512);
        play.set_host_processor(None);
        let _ = read_exactly(&play, 4_096, 512);

        bg.update(&future_plan);
        wait_for("switch to future edit after host detach", WAIT, || {
            let st = play.status();
            !st.stale && st.switches.last().is_some_and(|s| s.generation == 1)
        });
        let switch_frame = play.status().switches.last().unwrap().frame;
        let pos = play.status().position;
        if pos < switch_frame {
            let _ = read_exactly(&play, (switch_frame - pos) as usize, 512);
        }
        let after_switch = read_exactly(&play, 6_144, 512);
        assert_eq!(
            bits(
                &fresh_future
                    [switch_frame as usize * channels..(switch_frame as usize + 6_144) * channels]
            ),
            bits(&after_switch),
            "frames after future-only edit following active host must be bit-identical"
        );
    }
}
