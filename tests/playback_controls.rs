//! Thread-count configuration, seamless exact looping (`loop_range` / `set_loop`),
//! and rapid-edit debouncing (`edit_debounce`) on sessions and playbacks.

use std::time::{Duration, Instant};

use maac::dsp::{
    BackgroundSession, DspEngine, Playback, PlaybackConfig, RenderSession, RenderSpan,
    SessionPolicy,
};
use maac::plan::PlanLimits;
use maac::PlanArtifact;

#[path = "common/song_edits.rs"]
mod song_edits;
use song_edits::*;

const SPACING: u64 = 4_801;
const WAIT: Duration = Duration::from_secs(120);

fn limits() -> PlanLimits {
    PlanLimits::song()
}

fn bits(frames: &[f64]) -> Vec<u64> {
    frames.iter().map(|sample| sample.to_bits()).collect()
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
            assert!(started.elapsed() < WAIT, "the playback stalled");
            assert!(play.status().last_error.is_none(), "{:?}", play.status());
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
            assert!(started.elapsed() < WAIT, "the playback stalled: {status:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn base_config() -> PlaybackConfig {
    PlaybackConfig {
        lead_frames: 4_096,
        chunk_frames: 1_000,
        pause_prerender: false,
        preview_preroll_frames: 0,
        approximate_start: false,
        ..PlaybackConfig::default()
    }
}

// ---- render_threads / prerender_threads ----------------------------------

#[test]
fn session_and_playback_thread_configs_are_bit_identical() {
    let plan = compile(&base_song(3)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);

    for (fg, bg_threads, play_threads) in [
        (Some(1), Some(1), Some(1)),
        (Some(4), Some(1), Some(2)),
        (Some(0), Some(0), Some(0)), // 0 clamps to 1
        (Some(2), None, None),
    ] {
        let mut policy = SessionPolicy::new(SPACING);
        if let Some(n) = fg {
            policy = policy.with_render_threads(n);
        }
        if let Some(n) = bg_threads {
            policy = policy.with_prerender_threads(n);
        }
        assert_eq!(policy.render_threads, fg);
        assert_eq!(policy.prerender_threads, bg_threads);

        let mut session = RenderSession::new(&plan, &limits(), policy).unwrap();
        let mut rendered = Vec::new();
        session
            .render(0, total.min(20_000), |frame| {
                rendered.extend_from_slice(frame);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            bits(&fresh[..rendered.len()]),
            bits(&rendered),
            "RenderSession threads fg={fg:?}"
        );

        let bg = BackgroundSession::new_with(&plan, &limits(), policy, true).unwrap();
        assert!(bg.wait_idle(WAIT));
        assert!(bg.status().checkpoints > 0);
        let play = bg
            .play(
                0,
                PlaybackConfig {
                    render_threads: play_threads,
                    ..base_config()
                },
            )
            .unwrap();
        let got = read_exactly(&play, 12_000, 500);
        assert_eq!(
            bits(&fresh[..12_000 * channels]),
            bits(&got),
            "Playback threads play={play_threads:?}"
        );
    }
}

// ---- seamless exact looping ----------------------------------------------

#[test]
fn invalid_loop_ranges_are_refused() {
    let plan = compile(&base_song(1)).unwrap();
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    for bad in [
        RenderSpan {
            start: 100,
            end: 100,
        },
        RenderSpan {
            start: 500,
            end: 200,
        },
    ] {
        assert!(bg
            .play(
                0,
                PlaybackConfig {
                    loop_range: Some(bad),
                    ..base_config()
                }
            )
            .is_err());
    }
    let play = bg.play(0, base_config()).unwrap();
    assert!(play
        .set_loop(Some(RenderSpan {
            start: 100,
            end: 100
        }))
        .is_err());
    assert!(play
        .set_loop(Some(RenderSpan {
            start: 500,
            end: 200
        }))
        .is_err());
    assert_eq!(play.status().loop_range, None);
}

#[test]
fn loop_passes_are_bit_identical_from_any_start_position() {
    let plan = compile(&base_song(7)).unwrap();
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();

    // Cases: loop from 0, start before loop, start at loop.start, start inside loop.
    let cases = [
        (
            0u64,
            RenderSpan {
                start: 0,
                end: 5_333,
            },
            3usize,
        ),
        (
            1_200,
            RenderSpan {
                start: 4_000,
                end: 9_123,
            },
            3,
        ),
        (
            4_000,
            RenderSpan {
                start: 4_000,
                end: 9_123,
            },
            4,
        ),
        (
            6_500,
            RenderSpan {
                start: 4_000,
                end: 9_123,
            },
            3,
        ),
    ];

    for (start, span, passes) in cases {
        let play = bg
            .play(
                start,
                PlaybackConfig {
                    loop_range: Some(span),
                    ..base_config()
                },
            )
            .unwrap();
        assert_eq!(play.status().loop_range, Some(span));

        // Build exact expected sequence: initial stretch [start..span.end),
        // then (passes - 1) full passes of [span.start..span.end).
        let mut expected = Vec::new();
        expected.extend_from_slice(&fresh[start as usize * channels..span.end as usize * channels]);
        for _ in 1..passes {
            expected.extend_from_slice(
                &fresh[span.start as usize * channels..span.end as usize * channels],
            );
        }
        let total_frames = expected.len() / channels;
        let got = read_exactly(&play, total_frames, 333);
        let status = play.status();
        assert!(!status.ended, "{status:?}");
        assert!(status.last_error.is_none(), "{status:?}");
        assert_eq!(
            bits(&expected),
            bits(&got),
            "start={start}, span={span:?}, passes={passes}"
        );
        // After reading exactly to `span.end`, the next frame is `span.start`
        // (once the next chunk is queued) or `span.end` (if momentarily empty).
        assert!(
            status.position == span.start || status.position == span.end,
            "unexpected position after wrap: {status:?}"
        );
    }
}

#[test]
fn position_wraps_accurately_when_a_single_read_crosses_the_loop_boundary() {
    let plan = compile(&base_song(7)).unwrap();
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let span = RenderSpan {
        start: 2_000,
        end: 5_000,
    };
    let play = bg
        .play(
            span.start,
            PlaybackConfig {
                loop_range: Some(span),
                ..base_config()
            },
        )
        .unwrap();
    // Wait until more than one loop pass is buffered.
    wait_for("loop buffered", || play.status().buffered_frames >= 3_500);
    // Read 3500 frames in one shot: crosses 5000 -> 2000 and lands at 2500.
    let mut buf = vec![0.0; 3_500 * channels];
    let got = play.read(&mut buf);
    assert_eq!(got, 3_500);
    assert_eq!(play.status().position, 2_500);
    let mut expected = Vec::new();
    expected.extend_from_slice(&fresh[2_000 * channels..5_000 * channels]);
    expected.extend_from_slice(&fresh[2_000 * channels..2_500 * channels]);
    assert_eq!(bits(&expected), bits(&buf));
}

#[test]
fn starting_past_loop_end_plays_linearly_to_end() {
    let plan = compile(&base_song(1)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let start = total - 8_000;
    let play = bg
        .play(
            start,
            PlaybackConfig {
                loop_range: Some(RenderSpan {
                    start: 1_000,
                    end: 4_000,
                }),
                ..base_config()
            },
        )
        .unwrap();
    let got = read_to_end(&play, 500);
    assert!(play.status().ended);
    assert_eq!(bits(&fresh[start as usize * channels..]), bits(&got));
}

#[test]
fn set_loop_dynamically_enables_and_disables_looping_seamlessly() {
    let plan = compile(&base_song(7)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg.play(0, base_config()).unwrap();

    // Let the producer fill well past frame 6000 while reader is still at 1000.
    let mut got = read_exactly(&play, 1_000, 500);
    wait_for("lead filled past 4500", || {
        play.status().position + play.status().buffered_frames > 4_500
    });

    // Enable loop [2000..4000) while reader is at 1000 and buffer already went past 4000.
    let span = RenderSpan {
        start: 2_000,
        end: 4_000,
    };
    play.set_loop(Some(span)).unwrap();
    assert_eq!(play.status().loop_range, Some(span));

    // Read 3000 (1000..4000) + 2 full passes of 2000 (2000..4000 x2) = 7000 frames.
    got.extend(read_exactly(&play, 7_000, 250));
    let mut expected = Vec::new();
    expected.extend_from_slice(&fresh[0..4_000 * channels]);
    expected.extend_from_slice(&fresh[2_000 * channels..4_000 * channels]);
    expected.extend_from_slice(&fresh[2_000 * channels..4_000 * channels]);
    assert_eq!(bits(&expected), bits(&got), "after enabling loop");

    // Now disable looping and read until the end of the song.
    // Wait briefly so the ring has already queued the next pass starting at 2000,
    // exercising the discontinuity-trimming path too.
    wait_for("next pass buffered", || {
        play.status().buffered_frames >= 2_500
    });
    let resume_from = play.status().position;
    assert_eq!(resume_from, 2_000);
    play.set_loop(None).unwrap();
    assert_eq!(play.status().loop_range, None);

    let rest = read_to_end(&play, 700);
    let status = play.status();
    assert!(status.ended && status.last_error.is_none(), "{status:?}");
    assert_eq!(
        bits(&fresh[resume_from as usize * channels..total as usize * channels]),
        bits(&rest),
        "after disabling loop"
    );
}

#[test]
fn editing_while_looping_switches_cleanly_to_exact_new_plan() {
    let song = base_song(4);
    let plan = compile(&song).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let reference = maac::dsp::CheckpointSet::without_checkpoints(&plan, &limits()).unwrap();
    let mut rng = Rng(17);
    let edited = (0..300)
        .find_map(|index| {
            let candidate = compile(&edit(&song, &mut rng, index).0).ok()?;
            (candidate.output().total_frames == total
                && matches!(
                    reference.reuse_for(&candidate).ok()?,
                    maac::dsp::Reuse::From(bound) if bound < 12_000
                ))
            .then_some(candidate)
        })
        .expect("an edit early in the song");
    let fresh_edited = render_full(&edited);

    let span = RenderSpan {
        start: 10_000,
        end: 18_000,
    };
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            span.start,
            PlaybackConfig {
                preview_preroll_frames: 4_000,
                approximate_start: true,
                loop_range: Some(span),
                ..base_config()
            },
        )
        .unwrap();

    // Read one full pass of the original plan, then apply an edit behind the playhead.
    let _ = read_exactly(&play, 8_000, 400);
    bg.update(&edited);

    // Keep reading until the producer switches to the exact edited plan, then
    // drain whatever remained in the ring before the switch took effect.
    let mut buf = vec![0.0; 400 * channels];
    wait_for("exact edited plan on loop", || {
        let _ = play.read(&mut buf);
        let status = play.status();
        assert!(status.last_error.is_none(), "{status:?}");
        !status.stale
            && !status.approximate
            && status
                .switches
                .last()
                .is_some_and(|sw| sw.generation == 1 && sw.approximate_from.is_none())
    });
    let _ = read_exactly(&play, 5_000, 400);

    // Align to the next `span.start` and verify a full pass matches `fresh_edited` bit-for-bit.
    while play.status().position != span.start {
        let pos = play.status().position;
        let step = if pos < span.end {
            (span.end - pos).min(400) as usize
        } else {
            1
        };
        let _ = read_exactly(&play, step, step);
    }
    let pass = read_exactly(&play, (span.end - span.start) as usize, 500);
    assert_eq!(
        bits(&fresh_edited[span.start as usize * channels..span.end as usize * channels]),
        bits(&pass),
        "edited loop pass must be bit-identical"
    );
}

// ---- edit_debounce -------------------------------------------------------

#[test]
fn edit_debounce_coalesces_rapid_edits_and_keeps_ring_fed() {
    let song = base_song(2);
    let plan = compile(&song).unwrap();
    let total = plan.output().total_frames;
    let mut rng = Rng(99);
    let mut edits = Vec::new();
    for index in 0..400 {
        if let Ok(candidate) = compile(&edit(&song, &mut rng, index).0) {
            if candidate.output().total_frames == total {
                edits.push(candidate);
            }
        }
        if edits.len() == 5 {
            break;
        }
    }
    assert_eq!(edits.len(), 5);

    let bg = BackgroundSession::new_with(
        &plan,
        &limits(),
        SessionPolicy::new(SPACING)
            .with_render_threads(1)
            .with_prerender_threads(1),
        false,
    )
    .unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                edit_debounce: Duration::from_millis(500),
                render_threads: Some(1),
                ..base_config()
            },
        )
        .unwrap();

    // Warm up the ring before starting the burst.
    wait_for("ring warm", || play.status().buffered_frames >= 2_000);
    let underruns_before = play.status().underruns;

    // Rapidly push 5 edits 5 ms apart (well inside the 500 ms debounce window)
    // while reading gently so the ring stays alive.
    let channels = play.channels();
    let mut scratch = vec![0.0; 128 * channels];
    for (idx, edited) in edits.iter().enumerate() {
        bg.update(edited);
        let _ = play.read(&mut scratch);
        if idx + 1 < edits.len() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // Right after the last update (well before 500 ms elapsed), none of the
    // edits should have caused a switch yet.
    assert_eq!(
        play.status().switches.len(),
        1,
        "debounce should hold rapid edits until quiet: {:?}",
        play.status()
    );
    assert_eq!(
        play.status().underruns,
        underruns_before,
        "ring should stay fed during debounce"
    );

    // Once quiet past 120 ms, the playback adopts generation 5 directly (skipping 1..=4).
    wait_for("debounced switch to latest generation", || {
        let _ = play.read(&mut scratch);
        let status = play.status();
        assert!(status.last_error.is_none(), "{status:?}");
        status.switches.last().is_some_and(|sw| sw.generation == 5)
    });
    let status = play.status();
    let gens: Vec<u64> = status.switches.iter().map(|sw| sw.generation).collect();
    assert_eq!(
        gens,
        vec![0, 5],
        "intermediate edits should have been coalesced: {status:?}"
    );
}

#[test]
fn seek_bypasses_edit_debounce() {
    let song = base_song(2);
    let plan = compile(&song).unwrap();
    let total = plan.output().total_frames;
    let mut rng = Rng(55);
    let edited = (0..200)
        .find_map(|index| {
            let candidate = compile(&edit(&song, &mut rng, index).0).ok()?;
            (candidate.output().total_frames == total).then_some(candidate)
        })
        .expect("one edit");
    let fresh_edited = render_full(&edited);
    let channels = usize::from(plan.output().channels);

    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    // Huge debounce (10 s) so any debounce wait would fail the timing check.
    let play = bg
        .play(
            0,
            PlaybackConfig {
                edit_debounce: Duration::from_secs(10),
                ..base_config()
            },
        )
        .unwrap();
    let _ = read_exactly(&play, 1_000, 500);

    let started = Instant::now();
    bg.update(&edited);
    play.seek(4_000);
    let got = read_exactly(&play, 2_000, 500);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "seek waited on edit_debounce"
    );
    let status = play.status();
    assert_eq!(status.switches.len(), 1, "{status:?}");
    assert_eq!(status.switches[0].generation, 1, "{status:?}");
    assert_eq!(
        bits(&fresh_edited[4_000 * channels..6_000 * channels]),
        bits(&got)
    );
}

#[test]
fn loop_end_beyond_plan_length_clamps_to_total() {
    let plan = compile(&base_song(1)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let loop_start = total - 3_500;
    let span = RenderSpan {
        start: loop_start,
        end: total + 50_000,
    };
    let play = bg
        .play(
            loop_start,
            PlaybackConfig {
                loop_range: Some(span),
                ..base_config()
            },
        )
        .unwrap();
    // Read 2.5 passes of [loop_start..total).
    let pass_len = (total - loop_start) as usize;
    let got = read_exactly(&play, pass_len * 2 + 1_000, 333);
    assert!(!play.status().ended);
    let mut expected = Vec::new();
    expected.extend_from_slice(&fresh[loop_start as usize * channels..total as usize * channels]);
    expected.extend_from_slice(&fresh[loop_start as usize * channels..total as usize * channels]);
    expected.extend_from_slice(
        &fresh[loop_start as usize * channels..(loop_start as usize + 1_000) * channels],
    );
    assert_eq!(bits(&expected), bits(&got));
}

#[test]
fn set_loop_shrinking_an_active_loop_stays_bit_identical() {
    let plan = compile(&base_song(7)).unwrap();
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let wide = RenderSpan {
        start: 2_000,
        end: 7_000,
    };
    let play = bg
        .play(
            wide.start,
            PlaybackConfig {
                loop_range: Some(wide),
                ..base_config()
            },
        )
        .unwrap();
    // Read 1000 frames into the wide loop (position = 3000) while buffer is ahead past 5000.
    let _ = read_exactly(&play, 1_000, 500);
    wait_for("wide loop buffered past 5500", || {
        play.status().buffered_frames >= 2_600
    });
    assert_eq!(play.status().position, 3_000);

    // Shrink the loop to [2_500..5_000) while playhead is at 3_000.
    let tight = RenderSpan {
        start: 2_500,
        end: 5_000,
    };
    play.set_loop(Some(tight)).unwrap();

    // Next frames must be [3000..5000) followed by two full passes of [2500..5000).
    let got = read_exactly(&play, 2_000 + 2_500 * 2, 300);
    let mut expected = Vec::new();
    expected.extend_from_slice(&fresh[3_000 * channels..5_000 * channels]);
    expected.extend_from_slice(&fresh[2_500 * channels..5_000 * channels]);
    expected.extend_from_slice(&fresh[2_500 * channels..5_000 * channels]);
    assert_eq!(bits(&expected), bits(&got));
}

#[test]
fn approximate_start_inside_short_loop_converges_to_exact() {
    let plan = compile(&base_song(5)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let loop_start = total * 2 / 3;
    let span = RenderSpan {
        start: loop_start,
        end: loop_start + 6_000,
    };
    let play = bg
        .play(
            loop_start,
            PlaybackConfig {
                preview_preroll_frames: 8_000,
                approximate_start: true,
                loop_range: Some(span),
                ..base_config()
            },
        )
        .unwrap();
    // Pace reads until the approximate start appears and then the exact render
    // takes over cleanly, then drain any approximate frames still in the ring.
    let mut buf = vec![0.0; 480 * channels];
    wait_for("approximate then exact loop", || {
        let _ = play.read(&mut buf);
        let status = play.status();
        assert!(status.last_error.is_none(), "{status:?}");
        let saw_approx = status
            .switches
            .iter()
            .any(|sw| sw.approximate_from.is_some());
        saw_approx
            && !status.approximate
            && !status.stale
            && status
                .switches
                .last()
                .is_some_and(|sw| sw.approximate_from.is_none())
    });
    // Drain at least one lead so every remaining approximate chunk has left the ring.
    let _ = read_exactly(&play, 5_000, 480);
    // Align to `loop_start` and confirm a full exact pass.
    while play.status().position != loop_start {
        let pos = play.status().position;
        let step = if pos < span.end {
            (span.end - pos).min(480) as usize
        } else {
            1
        };
        let _ = read_exactly(&play, step, step);
    }
    let pass = read_exactly(&play, 6_000, 480);
    assert_eq!(
        bits(&fresh[loop_start as usize * channels..span.end as usize * channels]),
        bits(&pass)
    );
}

#[test]
fn approximate_start_mid_loop_swap_caches_loop_checkpoint() {
    let plan = compile(&base_song(5)).unwrap();
    let total = plan.output().total_frames;
    let channels = usize::from(plan.output().channels);
    let fresh = render_full(&plan);
    // Keep background prerendering off so the only checkpoint at `loop_start`
    // can come from the chase thread preserving `loop_checkpoint` on Swap.
    let bg = BackgroundSession::new_with(
        &plan,
        &limits(),
        SessionPolicy::new(SPACING).with_render_threads(1),
        false,
    )
    .unwrap();
    let loop_start = total * 2 / 3;
    let span = RenderSpan {
        start: loop_start,
        end: loop_start + 8_000,
    };
    let play = bg
        .play(
            loop_start,
            PlaybackConfig {
                preview_preroll_frames: 8_000,
                approximate_start: true,
                loop_range: Some(span),
                render_threads: Some(1),
                ..base_config()
            },
        )
        .unwrap();
    // Let the preview fill the ring without reading so the chase thread
    // catches up and swaps mid-loop (before `span.end`).
    wait_for("mid-loop exact swap", || {
        let status = play.status();
        assert!(status.last_error.is_none(), "{status:?}");
        !status.approximate
            && !status.stale
            && status.switches.len() >= 2
            && status
                .switches
                .iter()
                .any(|sw| sw.approximate_from.is_some())
            && status
                .switches
                .last()
                .is_some_and(|sw| sw.approximate_from.is_none())
    });
    let approx_switches_before_wrap = play
        .status()
        .switches
        .iter()
        .filter(|sw| sw.approximate_from.is_some())
        .count();

    // Drain any remaining approximate frames, align to `loop_start`, and verify
    // two full passes stay exact with no second approximate start.
    let _ = read_exactly(&play, 5_200, 480);
    while play.status().position != loop_start {
        let pos = play.status().position;
        let step = if pos < span.end {
            (span.end - pos).min(480) as usize
        } else {
            1
        };
        let _ = read_exactly(&play, step, step);
    }
    let expected = &fresh[loop_start as usize * channels..span.end as usize * channels];
    let pass1 = read_exactly(&play, 8_000, 480);
    let pass2 = read_exactly(&play, 8_000, 480);
    assert_eq!(bits(expected), bits(&pass1));
    assert_eq!(bits(expected), bits(&pass2));
    let approx_switches_after_wrap = play
        .status()
        .switches
        .iter()
        .filter(|sw| sw.approximate_from.is_some())
        .count();
    assert_eq!(
        approx_switches_before_wrap,
        approx_switches_after_wrap,
        "loop wrap after mid-loop swap must not re-enter approximate start: {:?}",
        play.status().switches
    );
}

// ---- live in-place mute & parameter overrides ----------------------------

#[test]
fn live_mute_silences_all_sources_in_place_without_plan_switch() {
    use std::collections::HashSet;

    let plan = compile(&base_song(3)).unwrap();
    let channels = usize::from(plan.output().channels);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                lead_frames: 2_048,
                chunk_frames: 512,
                pause_prerender: false,
                preview_preroll_frames: 0,
                approximate_start: false,
                ..PlaybackConfig::default()
            },
        )
        .unwrap();

    // Read a short initial stretch to confirm normal audible signal.
    let initial = read_exactly(&play, 4_096, 512);
    let peak_initial = initial.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
    assert!(peak_initial > 1e-4, "expected audible signal before mute");

    // Mute the final output node (`fader`) in place: must NOT trigger a plan switch or stale catch-up.
    let switches_before = play.status().switches.len();
    play.set_muted_nodes(HashSet::from(["fader".to_string()]));

    // Drain at most lead + one chunk + 5ms ramp (~240 frames) => silence must arrive promptly.
    let _transition = read_exactly(&play, 3_584, 512);
    let muted_slice = read_exactly(&play, 2_048, 512);
    let peak_muted = muted_slice.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
    assert!(
        peak_muted < 1e-12,
        "expected silence after live mute, got peak {peak_muted}"
    );
    let st = play.status();
    assert_eq!(
        st.switches.len(),
        switches_before,
        "live mute must not cause a plan switch"
    );
    assert!(!st.stale, "live mute must not mark playback stale");
    assert!(st.last_error.is_none(), "{st:?}");

    // Unmute in place: audio must return cleanly within lead + ramp.
    play.set_muted_nodes(HashSet::new());
    let _unmute_transition = read_exactly(&play, 3_584, 512);
    let unmuted_slice = read_exactly(&play, 4_096, 512);
    let peak_unmuted = unmuted_slice
        .iter()
        .map(|s| s.abs())
        .fold(0.0_f64, f64::max);
    assert!(
        peak_unmuted > 1e-4,
        "expected audio to return after unmute, got peak {peak_unmuted} (ch={channels})"
    );
}

#[test]
fn live_param_override_changes_audio_in_place_and_hands_off_cleanly() {
    let song = base_song(3);
    let plan = compile(&song).unwrap();
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                lead_frames: 2_048,
                chunk_frames: 512,
                pause_prerender: false,
                preview_preroll_frames: 0,
                approximate_start: false,
                ..PlaybackConfig::default()
            },
        )
        .unwrap();

    // First verify normal frames match offline render bit-for-bit.
    let head = read_exactly(&play, 2_048, 512);
    assert_eq!(bits(&fresh[..2_048 * channels]), bits(&head));

    // Invalid live overrides must be safely ignored without breaking playback.
    play.set_live_param("nonexistent", "gain", 0.5);
    play.set_live_param("feedback", "gain", -99.0);
    play.set_live_param("feedback", "gain", f64::NAN);

    // Override `feedback.gain` from 0.4 -> 0.0 (live mixer drag) and verify output diverges
    // immediately without any plan switch or error.
    let switches_before = play.status().switches.len();
    play.set_live_param("feedback", "gain", 0.0);
    let _drain = read_exactly(&play, 3_072, 512);
    let pos_before = play.status().position as usize;
    let overridden = read_exactly(&play, 4_096, 512);
    let expected_unmodified = &fresh[pos_before * channels..(pos_before + 4_096) * channels];
    let max_diff = overridden
        .iter()
        .zip(expected_unmodified)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff > 1e-4,
        "expected live param override to audibly alter output, max_diff={max_diff}"
    );
    let st = play.status();
    assert_eq!(st.switches.len(), switches_before);
    assert!(st.last_error.is_none(), "{st:?}");

    // Clearing live params immediately must succeed without error.
    play.clear_live_params();
    let _ = read_exactly(&play, 2_048, 512);
    assert!(play.status().last_error.is_none());

    // Schedule clear on next generation handoff and update plan cleanly.
    play.set_live_param("feedback", "gain", 0.0);
    let _ = read_exactly(&play, 1_024, 512);
    bg.update(&plan);
    let target_gen = bg.status().generation;
    play.clear_live_params_from_generation(target_gen);
    let _ = read_exactly(&play, 4_096, 512);
    assert!(play.status().last_error.is_none());
}

// ---- external HostProcessor hook -----------------------------------------

#[test]
fn host_processor_instrument_override_and_master_insert_run_inline() {
    use maac::dsp::{HostBlockContext, HostNoteEvent, HostProcessor};
    use std::sync::{Arc, Mutex};

    struct TestHost {
        override_node: Option<String>,
        insert_node: Option<String>,
        master_gain: Option<f64>,
        note_events_seen: usize,
        resets: usize,
    }

    impl HostProcessor for TestHost {
        fn has_any_active(&self) -> bool {
            self.override_node.is_some() || self.insert_node.is_some() || self.master_gain.is_some()
        }
        fn has_instrument_override(&self, node_id: &str) -> bool {
            self.override_node.as_deref() == Some(node_id)
        }
        fn has_node_insert(&self, node_id: &str) -> bool {
            self.insert_node.as_deref() == Some(node_id)
        }
        fn has_master_insert(&self) -> bool {
            self.master_gain.is_some()
        }
        fn process_instrument(
            &mut self,
            _node_id: &str,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            channels: usize,
            out: &mut [f64],
        ) {
            self.note_events_seen += events.len();
            // Emit a clean constant DC/tone signature (0.25) so downstream effects receive it.
            for frame in 0..ctx.frames {
                let sample = 0.25 * ((ctx.start_frame + frame as u64) as f64 * 0.05).sin();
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
            io: &mut [f64],
        ) {
            for sample in io {
                *sample = -*sample;
            }
        }
        fn process_master_insert(
            &mut self,
            _ctx: HostBlockContext,
            _channels: usize,
            io: &mut [f64],
        ) {
            if let Some(gain) = self.master_gain {
                for sample in io {
                    *sample *= gain;
                }
            }
        }
        fn reset(&mut self, _sample_rate_hz: f64, _max_block_frames: usize) {
            self.resets += 1;
        }
    }

    // 1. Test instrument override + master insert on base_song (which has a delay loop).
    let plan = compile(&base_song(3)).unwrap();
    let fresh = render_full(&plan);
    let channels = usize::from(plan.output().channels);

    // Inactive host must be 100% bit-identical to offline render.
    let inactive_host = Arc::new(Mutex::new(TestHost {
        override_node: None,
        insert_node: None,
        master_gain: None,
        note_events_seen: 0,
        resets: 0,
    }));
    let bg =
        BackgroundSession::new_with(&plan, &limits(), SessionPolicy::new(SPACING), false).unwrap();
    let play = bg
        .play(
            0,
            PlaybackConfig {
                lead_frames: 2_048,
                chunk_frames: 512,
                pause_prerender: false,
                preview_preroll_frames: 0,
                approximate_start: false,
                ..PlaybackConfig::default()
            },
        )
        .unwrap();
    play.set_host_processor(Some(inactive_host));
    let untouched = read_exactly(&play, 2_048, 512);
    assert_eq!(bits(&fresh[..2_048 * channels]), bits(&untouched));

    // Active instrument override + master insert (gain = 0.5).
    let active_host = Arc::new(Mutex::new(TestHost {
        override_node: Some("strings".into()),
        insert_node: None,
        master_gain: Some(0.5),
        note_events_seen: 0,
        resets: 0,
    }));
    play.set_host_processor(Some(active_host.clone()));
    play.seek(0);
    let rendered = read_exactly(&play, 4_096, 512);
    let max_diff = rendered
        .iter()
        .zip(&fresh[..4_096 * channels])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff > 1e-4,
        "expected host instrument override + master insert to alter output"
    );
    let guard = active_host.lock().unwrap();
    assert!(
        guard.note_events_seen > 0,
        "expected host instrument to receive sample-accurate note events"
    );
    assert!(guard.resets >= 1, "expected seek to call host.reset()");
    drop(guard);

    // 2. Test per-node insert on a delay-free composition (examples/hello.maac).
    let hello_entry = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hello.maac");
    let hello_bundle =
        maac::bundle_fs::load_bundle(&hello_entry, hello_entry.parent().unwrap()).unwrap();
    let hello_plan =
        maac::compiler::compile_bundle_artifact_with_limits(&hello_bundle, &limits()).unwrap();
    let hello_fresh = render_full(&hello_plan);
    let hello_ch = usize::from(hello_plan.output().channels);

    let mut engine = DspEngine::new_artifact_with_limits(&hello_plan, &limits()).unwrap();
    let mut invert_host = TestHost {
        override_node: None,
        insert_node: Some("mix".into()),
        master_gain: None,
        note_events_seen: 0,
        resets: 0,
    };
    let mut inverted = Vec::new();
    for start in (0..2_048u64).step_by(512) {
        engine
            .render_chunk_with_host(
                RenderSpan {
                    start,
                    end: start + 512,
                },
                &mut invert_host,
                |frame| {
                    inverted.extend_from_slice(frame);
                    Ok(())
                },
            )
            .unwrap();
    }
    // Polarity-inverting master node insert must exactly negate every sample!
    let max_inv_err = inverted
        .iter()
        .zip(&hello_fresh[..2_048 * hello_ch])
        .map(|(a, b)| (a + b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_inv_err < 1e-12,
        "expected polarity-inverted node insert, max_err={max_inv_err}"
    );
}
