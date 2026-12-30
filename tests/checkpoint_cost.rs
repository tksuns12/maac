//! How big a checkpoint is and how long it takes to take. Not a pass/fail
//! test: run with `--ignored --nocapture --release` and read the numbers.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use maac::bundle::sha256_digest;
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::dsp::{DspEngine, ESTIMATED_CHECKPOINT_BYTES};
use maac::plan::PlanLimits;
use maac::SourceBundle;

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

#[test]
#[ignore]
fn checkpoint_bytes_and_clone_time() {
    for song in ["homeward", "afterlight", "lantern", "ferry", "lofi"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join(song)
            .join(format!("{song}.maac"));
        let source = std::fs::read_to_string(path).unwrap();
        let plan = compile_bundle_artifact_with_limits(
            &SourceBundle::new("standalone.maac", source),
            &PlanLimits::song(),
        )
        .unwrap();

        let before = live();
        let fresh = DspEngine::new_artifact_with_limits(&plan, &PlanLimits::song()).unwrap();
        let fresh_bytes = live() - before;
        drop(fresh);

        let every = 48_000 * 4;
        let mut engine = DspEngine::new_artifact_with_limits(&plan, &PlanLimits::song()).unwrap();
        let started = Instant::now();
        let checkpoints = engine.render_with_checkpoints(every, |_| Ok(())).unwrap();
        let render_secs = started.elapsed().as_secs_f64();

        let mut sizes = Vec::new();
        let mut clone_micros = Vec::new();
        for checkpoint in &checkpoints {
            let before = live();
            let started = Instant::now();
            let copy = checkpoint.clone();
            clone_micros.push(started.elapsed().as_secs_f64() * 1e6);
            sizes.push(live() - before);
            drop(copy);
        }
        let max = sizes.iter().max().copied().unwrap_or(0);
        let mean = sizes.iter().sum::<usize>() / sizes.len().max(1);
        let slowest = clone_micros.iter().cloned().fold(0.0, f64::max);
        println!(
            "COST {song}: {} checkpoints @4s, render {render_secs:.1}s; fresh engine {fresh_bytes} B; checkpoint mean {mean} B max {max} B (total {} MB); clone slowest {slowest:.0} us",
            checkpoints.len(),
            sizes.iter().sum::<usize>() / 1_000_000,
        );
    }
}

/// Phase 3 acceptance gate: cloning checkpoints of a 4 s true-stereo
/// `fx.convolve/1` must copy `< 1 MiB` per checkpoint (CoW `Arc` FDL slots +
/// zero-copy `PreparedIr` + empty-clone scratch) and stay far below
/// `ESTIMATED_CHECKPOINT_BYTES`.
#[test]
fn convolve_true_stereo_checkpoint_stays_under_1_mib() {
    let ir_frames = 4 * 48_000usize;
    let mut pcm_l = Vec::with_capacity(ir_frames * 2 * 4);
    let mut pcm_r = Vec::with_capacity(ir_frames * 2 * 4);
    for k in 0..ir_frames {
        let e = (-0.00005 * k as f64).exp() * 0.05;
        let l0 = (e * (0.01 * k as f64).cos()) as f32;
        let l1 = (e * (0.013 * k as f64).sin()) as f32;
        pcm_l.extend_from_slice(&l0.to_le_bytes());
        pcm_l.extend_from_slice(&l1.to_le_bytes());
        pcm_r.extend_from_slice(&l1.to_le_bytes());
        pcm_r.extend_from_slice(&l0.to_le_bytes());
    }
    let hash_l = sha256_digest(&pcm_l);
    let hash_r = sha256_digest(&pcm_r);
    let source = format!(
        r#"maac 1;
project p {{
  score = [0q, 10q];
  rate = 48000Hz;
  tail = 0s;
  tempo = &t;
  meter = &m;
  output = &hall:out;
  requires = ["maac.production/1"];
}}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset ir_l {{
  kind = audio; path = "ir_l.pcm"; hash = "{hash_l}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = {ir_frames};
}}
asset ir_r {{
  kind = audio; path = "ir_r.pcm"; hash = "{hash_r}";
  format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 2; frames = {ir_frames};
}}
node src {{ type = "core.sine/1"; }}
node pan {{ type = "core.pan/1"; }}
node hall {{
  type = "fx.convolve/1";
  config = {{ channels = 2; ir_left = &ir_l; ir_right = &ir_r; predelay = 20ms; }};
  params = {{ mix = 1/2; gain = 0dB; }};
}}
connect c0 {{ from = &src:out; to = &pan:in; }}
connect c1 {{ from = &pan:out; to = &hall:in; }}
track tr {{ target = &src:events; }}
pattern pat {{ length = 10q; note n {{ at = 0q; dur = 2q; pitch = A4; }} }}
place pl {{ pattern = &pat; track = &tr; at = 0q; }}
"#
    );
    let bundle = SourceBundle {
        entry: "main.maac".into(),
        sources: BTreeMap::from([("main.maac".into(), source)]),
        assets: BTreeMap::from([("ir_l.pcm".into(), pcm_l), ("ir_r.pcm".into(), pcm_r)]),
    };
    let limits = PlanLimits::song();
    let plan = compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
    let mut engine = DspEngine::new_artifact_with_limits(&plan, &limits).unwrap();
    // 20+ checkpoints across 5 seconds (every 11,000 frames).
    let checkpoints = engine.render_with_checkpoints(11_000, |_| Ok(())).unwrap();
    assert!(
        checkpoints.len() >= 20,
        "expected >= 20 checkpoints, got {}",
        checkpoints.len()
    );

    let mut max_clone_bytes = 0usize;
    for cp in &checkpoints {
        let before = live();
        let copy = cp.clone();
        let delta = live().saturating_sub(before);
        max_clone_bytes = max_clone_bytes.max(delta);
        drop(copy);
    }
    assert!(
        max_clone_bytes < 1_048_576,
        "4s true-stereo fx.convolve/1 checkpoint clone allocated {max_clone_bytes} B (>= 1 MiB)"
    );
    assert!(
        max_clone_bytes < ESTIMATED_CHECKPOINT_BYTES as usize,
        "checkpoint clone {max_clone_bytes} B exceeds ESTIMATED_CHECKPOINT_BYTES ({ESTIMATED_CHECKPOINT_BYTES} B)"
    );
    eprintln!(
        "CONVOLVE CHECKPOINT COST: {} checkpoints (4s true-stereo + 20ms predelay), max clone delta = {} B ({:.1} KiB)",
        checkpoints.len(),
        max_clone_bytes,
        max_clone_bytes as f64 / 1024.0
    );
}
