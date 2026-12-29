//! Per-node incremental `f64` stem cache verification:
//! - exact `f64::to_bits()` bit-identity across uncached, cold, warm, single-track
//!   edited, line-shifted, downstream-FX edited, and automated renders
//! - self-healing on payload bit-flip, truncation, and header corruption
//! - `--window` safety (no truncated stem writes, full-stem read reuse)
//! - LRU cache eviction with active-render protection
//! - CLI flags (`--cache-dir`, `--no-cache`) and env vars (`MAAC_CACHE_DIR`, `MAAC_NO_CACHE`)

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use maac::compiler::compile_bundle_artifact;
use maac::dsp::DspEngine;
use maac::stem_cache::{with_active_cache, StemCacheConfig, StemCacheStats};
use maac::{PlanArtifact, SourceBundle};
use serde_json::Value;
use tempfile::tempdir;

fn multi_instrument_score(
    prefix_comments: &str,
    lead_pitch: &str,
    reverb_mix: &str,
    master_gain: &str,
    piano_auto: &str,
) -> String {
    format!(
        r#"maac 1;
{prefix_comments}
import basic {{ builtin = "std/basic/1.0.0"; }}
import studio {{ builtin = "std/studio/1.2.0"; }}
import orchestra {{ builtin = "std/orchestra/1.0.0"; }}

project p {{
    score = [0q, 8q];
    rate = 48000Hz;
    tempo = &clock;
    meter = &metre;
    output = &master:out;
    tail = 1/4s;
    requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 180bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

node strings {{
    instrument = &orchestra.violins;
    params = {{ level = 0.7; }};
}}
node piano {{
    instrument = &studio.piano;
    params = {{ level = 2.0; }};
}}
node lead {{
    instrument = &basic.synth_lead;
    params = {{ level = 1.2; }};
}}
node drums {{
    instrument = &studio.drums;
}}

node mix {{
    type = "core.sum/1";
    config = {{ channels = 2; }};
}}
node eq {{
    type = "fx.eq/1";
    config = {{ channels = 2; mode = high_shelf; }};
    params = {{ frequency = 4000Hz; gain = 1.5dB; }};
}}
node rev {{
    type = "fx.reverb/1";
    config = {{ channels = 2; }};
    params = {{ decay = 0.8s; mix = {reverb_mix}; }};
}}
node master {{
    type = "core.gain/1";
    config = {{ channels = 2; }};
    params = {{ gain = {master_gain}; }};
}}

connect c1 {{ from = &strings:out; to = &mix:in; }}
connect c2 {{ from = &piano:out; to = &mix:in; }}
connect c3 {{ from = &lead:out; to = &mix:in; }}
connect c4 {{ from = &drums:out; to = &mix:in; }}
connect c5 {{ from = &mix:out; to = &eq:in; }}
connect c6 {{ from = &eq:out; to = &rev:in; }}
connect c7 {{ from = &rev:out; to = &master:in; }}

pattern p_strings {{
    length = 8q;
    note s1 {{ at = 0q; dur = 4q; pitch = A4; velocity = 0.8; }}
    note s2 {{ at = 4q; dur = 4q; pitch = C5; velocity = 0.85; slur = true; }}
}}
pattern p_piano {{
    length = 8q;
    note p1 {{ at = 0q; dur = 4q; pitch = A3; velocity = 0.75; }}
    note p2 {{ at = 0q; dur = 4q; pitch = E4; velocity = 0.7; }}
    note p3 {{ at = 4q; dur = 4q; pitch = F3; velocity = 0.75; }}
}}
pattern p_lead {{
    length = 8q;
    note l1 {{ at = 0q; dur = 2q; pitch = {lead_pitch}; velocity = 0.9; }}
    note l2 {{ at = 2q; dur = 2q; pitch = G4; velocity = 0.85; }}
    note l3 {{ at = 4q; dur = 4q; pitch = E5; velocity = 0.9; }}
}}
pattern p_drums {{
    length = 8q;
    hit k1 {{ at = 0q; key = "kick"; velocity = 0.9; }}
    hit sn {{ at = 2q; key = "snare"; velocity = 0.85; }}
    hit k2 {{ at = 4q; key = "kick"; velocity = 0.9; }}
}}

track t_strings {{ target = &strings:events; }}
track t_piano {{ target = &piano:events; }}
track t_lead {{ target = &lead:events; }}
track t_drums {{ target = &drums:events; }}

place pl_strings {{ pattern = &p_strings; track = &t_strings; at = 0q; }}
place pl_piano {{ pattern = &p_piano; track = &t_piano; at = 0q; }}
place pl_lead {{ pattern = &p_lead; track = &t_lead; at = 0q; }}
place pl_drums {{ pattern = &p_drums; track = &t_drums; at = 0q; }}

{piano_auto}
"#
    )
}

fn compile_source(source: &str) -> PlanArtifact {
    compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .unwrap_or_else(|e| panic!("test fixture failed to compile: {e}"))
}

fn render_f64(plan: &PlanArtifact, cache: Option<StemCacheConfig>) -> (Vec<f64>, StemCacheStats) {
    with_active_cache(cache, || {
        let mut engine = DspEngine::new_artifact(plan).expect("build DspEngine");
        let mut out = Vec::new();
        engine
            .render(|frame| {
                out.extend_from_slice(frame);
                Ok(())
            })
            .expect("render");
        out
    })
}

fn assert_f64_bit_identical(expected: &[f64], actual: &[f64], context: &str) {
    assert_eq!(
        expected.len(),
        actual.len(),
        "{context}: sample count mismatch"
    );
    for (i, (a, b)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "{context}: f64 bit mismatch at sample {i} (expected {a:?} [{:#018x}], got {b:?} [{:#018x}])",
            a.to_bits(),
            b.to_bits()
        );
    }
}

fn stem_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("maac-stem"))
        .collect();
    out.sort();
    out
}

#[test]
fn f64_bit_identity_across_cold_warm_track_edit_line_shift_fx_and_automation() {
    let dir = tempdir().unwrap();
    let cfg = StemCacheConfig::new(dir.path().to_path_buf());

    // 1. Baseline uncached render vs cold cache vs warm cache.
    let base_src = multi_instrument_score("", "A4", "0.2", "0.9", "");
    let base_plan = compile_source(&base_src);
    let (uncached_base, uncached_stats) = render_f64(&base_plan, None);
    assert_eq!(uncached_stats, StemCacheStats { hits: 0, misses: 0 });
    assert!(
        uncached_base.iter().any(|&s| s.abs() > 1e-4),
        "fixture must emit audible signal"
    );

    let (cold, cold_stats) = render_f64(&base_plan, Some(cfg.clone()));
    assert_eq!(cold_stats, StemCacheStats { hits: 0, misses: 4 });
    assert_f64_bit_identical(&uncached_base, &cold, "cold cache vs uncached");
    assert_eq!(stem_files(dir.path()).len(), 4);

    let (warm, warm_stats) = render_f64(&base_plan, Some(cfg.clone()));
    assert_eq!(warm_stats, StemCacheStats { hits: 4, misses: 0 });
    assert_f64_bit_identical(&uncached_base, &warm, "warm cache vs uncached");

    // 2. Edit ONE track (`lead`) AND insert blank/comment lines at top of file.
    //    `strings`, `piano`, and `drums` MUST still hit despite shifted line/byte spans.
    let edited_src = multi_instrument_score(
        "// shifted lines\n// extra comment\n\n\n",
        "B4",
        "0.2",
        "0.9",
        "",
    );
    let edited_plan = compile_source(&edited_src);
    let (uncached_edited, _) = render_f64(&edited_plan, None);
    assert_ne!(
        uncached_base
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        uncached_edited
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        "editing lead pitch must change rendered output"
    );

    let (cached_edited, edited_stats) = render_f64(&edited_plan, Some(cfg.clone()));
    assert_eq!(
        edited_stats,
        StemCacheStats { hits: 3, misses: 1 },
        "strings, piano, and drums should hit even after line shift; only lead should miss"
    );
    assert_f64_bit_identical(
        &uncached_edited,
        &cached_edited,
        "1-track edit + line shift cached vs uncached",
    );

    // 3. Downstream FX/mix edit (reverb wet & master gain): ALL 4 stems hit!
    let fx_src = multi_instrument_score("", "B4", "0.45", "0.75", "");
    let fx_plan = compile_source(&fx_src);
    let (uncached_fx, _) = render_f64(&fx_plan, None);
    let (cached_fx, fx_stats) = render_f64(&fx_plan, Some(cfg.clone()));
    assert_eq!(
        fx_stats,
        StemCacheStats { hits: 4, misses: 0 },
        "downstream FX/mix edit should reuse all 4 stems"
    );
    assert_f64_bit_identical(&uncached_fx, &cached_fx, "downstream FX edit");

    // 4. Add automation targeting `piano` only: `strings`, `lead`, and `drums` hit; `piano` misses.
    let auto_src = multi_instrument_score(
        "",
        "B4",
        "0.45",
        "0.75",
        r#"curve piano_curve {
            clock = score;
            points = [(0q, 0.8, linear), (8q, 2.5, step)];
        }
        automation piano_swell {
            target = &piano.params.level;
            curve = &piano_curve;
            at = 0q;
        }"#,
    );
    let auto_plan = compile_source(&auto_src);
    let (uncached_auto, _) = render_f64(&auto_plan, None);
    let (cached_auto, auto_stats) = render_f64(&auto_plan, Some(cfg.clone()));
    assert_eq!(
        auto_stats,
        StemCacheStats { hits: 3, misses: 1 },
        "piano automation should invalidate only piano"
    );
    assert_f64_bit_identical(&uncached_auto, &cached_auto, "piano automation edit");
}

#[test]
fn corrupt_stem_files_self_heal_and_preserve_bit_identity() {
    let dir = tempdir().unwrap();
    let cfg = StemCacheConfig::new(dir.path().to_path_buf());
    let src = multi_instrument_score("", "A4", "0.2", "0.9", "");
    let plan = compile_source(&src);
    let (expected, _) = render_f64(&plan, None);

    // Populate 4 stems (strings, piano, lead, drums).
    let (_, cold) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(cold, StemCacheStats { hits: 0, misses: 4 });
    let stems = stem_files(dir.path());
    assert_eq!(stems.len(), 4);

    // Case A: Flip a single bit deep inside the payload of stem[0].
    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&stems[0])
            .unwrap();
        let len = file.metadata().unwrap().len();
        let mid = len / 2;
        file.seek(SeekFrom::Start(mid)).unwrap();
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).unwrap();
        byte[0] ^= 0x01;
        file.seek(SeekFrom::Start(mid)).unwrap();
        file.write_all(&byte).unwrap();
    }
    let (healed_a, stats_a) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(stats_a, StemCacheStats { hits: 3, misses: 1 });
    assert_f64_bit_identical(&expected, &healed_a, "payload bit-flip self-heal");

    // Next render should be 4/4 hits again because the corrupted file was overwritten.
    let (_, after_a) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(after_a, StemCacheStats { hits: 4, misses: 0 });

    // Case B: Truncate stem[1] by 20 bytes.
    {
        let meta = fs::metadata(&stems[1]).unwrap();
        let file = OpenOptions::new().write(true).open(&stems[1]).unwrap();
        file.set_len(meta.len().saturating_sub(20)).unwrap();
    }
    let (healed_b, stats_b) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(stats_b, StemCacheStats { hits: 3, misses: 1 });
    assert_f64_bit_identical(&expected, &healed_b, "truncated stem self-heal");

    // Case C: Corrupt header magic on stem[2].
    {
        let mut file = OpenOptions::new().write(true).open(&stems[2]).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"BADMAGIC").unwrap();
    }
    let (healed_c, stats_c) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(stats_c, StemCacheStats { hits: 3, misses: 1 });
    assert_f64_bit_identical(&expected, &healed_c, "header corruption self-heal");
    let (_, after_c) = render_f64(&plan, Some(cfg.clone()));
    assert_eq!(after_c, StemCacheStats { hits: 4, misses: 0 });
}

#[test]
fn lru_eviction_trims_oldest_stems_while_protecting_active_render() {
    let dir = tempdir().unwrap();

    // First score writes 4 stems (A).
    let plan_a = compile_source(&multi_instrument_score("", "A4", "0.2", "0.9", ""));
    let (_, stats_a) = render_f64(
        &plan_a,
        Some(StemCacheConfig::new(dir.path().to_path_buf())),
    );
    assert_eq!(stats_a, StemCacheStats { hits: 0, misses: 4 });
    let stems_a = stem_files(dir.path());
    assert_eq!(stems_a.len(), 4);
    let total_a: u64 = stems_a.iter().map(|p| fs::metadata(p).unwrap().len()).sum();

    // Backdate stems_a so they are unambiguously older than stems_b.
    let old_time = SystemTime::now() - Duration::from_secs(3600);
    for path in &stems_a {
        let f = OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(old_time).unwrap();
    }

    // Second score modifies lead only (1 new stem), with a tiny budget equal to
    // slightly more than half of A. Active stems (the 3 reused + 1 new) are protected,
    // while the 1 untouched old lead stem must be evicted!
    let plan_b = compile_source(&multi_instrument_score("", "D5", "0.2", "0.9", ""));
    let budget = (total_a / 2).max(1);
    let (_, stats_b) = render_f64(
        &plan_b,
        Some(StemCacheConfig::new(dir.path().to_path_buf()).with_max_bytes(budget)),
    );
    assert_eq!(stats_b, StemCacheStats { hits: 3, misses: 1 });

    // Exactly the 4 stems belonging to plan_b should remain (the stale old lead stem was evicted).
    let remaining = stem_files(dir.path());
    assert_eq!(
        remaining.len(),
        4,
        "stale stem should be evicted while active 4 stems remain protected"
    );

    // Re-rendering plan_b immediately must still hit 4/4.
    let (_, stats_b2) = render_f64(
        &plan_b,
        Some(StemCacheConfig::new(dir.path().to_path_buf()).with_max_bytes(budget)),
    );
    assert_eq!(stats_b2, StemCacheStats { hits: 4, misses: 0 });
}

#[test]
fn cli_build_analyze_window_and_opt_out_flags_work_end_to_end() {
    let workspace = tempdir().unwrap();
    let cache_dir = workspace.path().join("stem-cache");
    let score_path = workspace.path().join("song.maac");
    fs::write(
        &score_path,
        multi_instrument_score("", "A4", "0.2", "0.9", ""),
    )
    .unwrap();

    let run = |args: &[&str], envs: &[(&str, &str)]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_maac"));
        cmd.current_dir(workspace.path())
            .env_remove("MAAC_NO_CACHE")
            .env_remove("MAAC_CACHE_DIR")
            .env_remove("MAAC_CACHE_MAX_BYTES")
            .args(args);
        for &(k, v) in envs {
            cmd.env(k, v);
        }
        let output = cmd.output().expect("spawn maac");
        assert!(
            output.status.success(),
            "maac {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    };

    // 1. Uncached baseline via --no-cache (leaves cache_dir absent/empty).
    let no_cache_out = run(
        &[
            "--json",
            "--no-cache",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "build",
            "song.maac",
            "-o",
            "baseline.wav",
        ],
        &[],
    );
    let no_cache_json: Value = serde_json::from_slice(&no_cache_out.stdout).unwrap();
    assert!(no_cache_json.get("stem_cache").is_none());
    assert!(stem_files(&cache_dir).is_empty());

    // 2. MAAC_NO_CACHE=1 also disables cache completely.
    let env_off_out = run(
        &["--json", "build", "song.maac", "-o", "env_off.wav"],
        &[
            ("MAAC_NO_CACHE", "1"),
            ("MAAC_CACHE_DIR", cache_dir.to_str().unwrap()),
        ],
    );
    let env_off_json: Value = serde_json::from_slice(&env_off_out.stdout).unwrap();
    assert!(env_off_json.get("stem_cache").is_none());
    assert!(stem_files(&cache_dir).is_empty());

    // 3. Partial --window with --preroll (span 0..end < total) on cold cache must NOT write
    //    truncated stem files.
    let _win_cold = run(
        &[
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "build",
            "song.maac",
            "--window",
            "bars:1-1",
            "--preroll",
            "0.1",
            "-o",
            "win_cold.wav",
        ],
        &[],
    );
    assert!(
        stem_files(&cache_dir).is_empty(),
        "partial --window --preroll cold build must never write truncated .maac-stem files"
    );

    // 4. Cold full build populates cache via --cache-dir.
    let cold_out = run(
        &[
            "--json",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "build",
            "song.maac",
            "-o",
            "cold.wav",
        ],
        &[],
    );
    let cold_json: Value = serde_json::from_slice(&cold_out.stdout).unwrap();
    assert_eq!(cold_json["stem_cache"]["hits"], 0);
    assert_eq!(cold_json["stem_cache"]["misses"], 4);
    assert_eq!(stem_files(&cache_dir).len(), 4);
    assert_eq!(
        fs::read(workspace.path().join("baseline.wav")).unwrap(),
        fs::read(workspace.path().join("cold.wav")).unwrap(),
        "cold cached WAV must be byte-identical to --no-cache"
    );

    // 5. Warm build via MAAC_CACHE_DIR hits 4/4 and prints human summary suffix.
    let warm_human = run(
        &["build", "song.maac", "-o", "warm.wav"],
        &[("MAAC_CACHE_DIR", cache_dir.to_str().unwrap())],
    );
    let warm_stdout = String::from_utf8(warm_human.stdout).unwrap();
    assert!(
        warm_stdout.contains("[cache: 4/4 stems]"),
        "expected warm build human suffix, got: {warm_stdout}"
    );
    assert_eq!(
        fs::read(workspace.path().join("baseline.wav")).unwrap(),
        fs::read(workspace.path().join("warm.wav")).unwrap(),
        "warm cached WAV must be byte-identical to --no-cache"
    );

    // 6. Warm --window --preroll build reads cached full stems and matches cold byte-for-byte!
    let win_warm = run(
        &[
            "--json",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "build",
            "song.maac",
            "--window",
            "bars:1-1",
            "--preroll",
            "0.1",
            "-o",
            "win_warm.wav",
        ],
        &[],
    );
    let win_warm_json: Value = serde_json::from_slice(&win_warm.stdout).unwrap();
    assert_eq!(win_warm_json["stem_cache"]["hits"], 4);
    assert_eq!(win_warm_json["stem_cache"]["misses"], 0);
    assert_eq!(
        fs::read(workspace.path().join("win_cold.wav")).unwrap(),
        fs::read(workspace.path().join("win_warm.wav")).unwrap(),
        "warm --window WAV must be byte-identical to cold --window WAV"
    );

    // 7. `maac analyze --write-wav` reuses stems from `maac build` and matches `--no-cache`!
    let analyze_nocache = run(
        &[
            "--json",
            "--no-cache",
            "analyze",
            "song.maac",
            "--write-wav",
            "an_nocache.wav",
        ],
        &[],
    );
    let analyze_warm = run(
        &[
            "--json",
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "analyze",
            "song.maac",
            "--write-wav",
            "an_warm.wav",
        ],
        &[],
    );
    let mut an_nc_json: Value = serde_json::from_slice(&analyze_nocache.stdout).unwrap();
    let mut an_w_json: Value = serde_json::from_slice(&analyze_warm.stdout).unwrap();
    assert_eq!(an_w_json["stem_cache"]["hits"], 4);
    assert_eq!(an_w_json["stem_cache"]["misses"], 0);
    // Normalize only the output WAV filename before comparing the full analysis report.
    an_nc_json["analysis"]["wav"]["path"] = Value::String("out.wav".into());
    an_w_json["analysis"]["wav"]["path"] = Value::String("out.wav".into());
    assert_eq!(
        an_nc_json["analysis"], an_w_json["analysis"],
        "cached analyze report must match uncached analyze report identically"
    );
    assert_eq!(
        fs::read(workspace.path().join("an_nocache.wav")).unwrap(),
        fs::read(workspace.path().join("an_warm.wav")).unwrap(),
        "cached analyze --write-wav must match uncached byte-for-byte"
    );

    // Human `maac analyze` output includes cache line on warm hits.
    let analyze_human = run(
        &[
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "analyze",
            "song.maac",
        ],
        &[],
    );
    let an_stdout = String::from_utf8(analyze_human.stdout).unwrap();
    assert!(
        an_stdout.contains("cache: 4/4 instrument stems reused"),
        "expected analyze cache summary line, got:\n{an_stdout}"
    );
}

#[test]
fn kit_instrument_multi_port_piece_stems_bit_identity_and_self_heal() {
    let dir = tempdir().unwrap();
    let cfg = StemCacheConfig::new(dir.path().to_path_buf());

    let make_score = |bass_pitch: &str, snare_vel: &str, extra_connect: &str| {
        format!(
            r#"maac 1;
import studio {{ builtin = "std/studio/1.2.0"; }}

project p {{
    score = [0q, 8q];
    rate = 48000Hz;
    tempo = &clock;
    meter = &metre;
    output = &mix:out;
    tail = 1/4s;
    requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 160bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

node drums {{ instrument = &studio.drums; }}
node bass  {{ instrument = &studio.bass; params = {{ level = 1.4; }}; }}
node piano {{ instrument = &studio.piano; params = {{ level = 1.8; }}; }}

node bass_sc {{
    type = "fx.compressor/1";
    config = {{ channels = 2; detector = external; sidechain_channels = 2; }};
    params = {{ threshold = -14dB; ratio = 3; knee = 4dB; attack = 4ms; release = 40ms; makeup = 0dB; }};
}}
node rev_send {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}
node hall {{
    type = "fx.reverb/1";
    config = {{ channels = 2; }};
    params = {{ decay = 1.0s; mix = 1; }};
}}
node rev_ret {{
    type = "core.gain/1";
    config = {{ channels = 2; }};
    params = {{ gain = 0.3; }};
}}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}

connect c_drums   {{ from = &drums:out;    to = &mix:in; }}
connect c_bass    {{ from = &bass:out;     to = &bass_sc:in; }}
connect c_kick_sc {{ from = &drums:kick;   to = &bass_sc:sidechain; }}
connect c_bass_mx {{ from = &bass_sc:out;  to = &mix:in; }}
connect c_piano   {{ from = &piano:out;    to = &mix:in; }}
connect c_sn_rev  {{ from = &drums:snare;  to = &rev_send:in; }}
{extra_connect}
connect c_rev_in  {{ from = &rev_send:out; to = &hall:in; }}
connect c_rev_out {{ from = &hall:out;     to = &rev_ret:in; }}
connect c_rev_mx  {{ from = &rev_ret:out;  to = &mix:in; }}

pattern p_drums {{
    length = 8q;
    hit k1 {{ at = 0q; key = "kick";  velocity = 0.95; }}
    hit h1 {{ at = 1q; key = "hat";   velocity = 0.65; }}
    hit s1 {{ at = 2q; key = "snare"; velocity = {snare_vel}; }}
    hit k2 {{ at = 4q; key = "kick";  velocity = 0.90; }}
    hit s2 {{ at = 6q; key = "snare"; velocity = {snare_vel}; }}
}}
pattern p_bass {{
    length = 8q;
    note b1 {{ at = 0q; dur = 4q; pitch = {bass_pitch}; velocity = 0.85; }}
    note b2 {{ at = 4q; dur = 4q; pitch = A1; velocity = 0.85; }}
}}
pattern p_piano {{
    length = 8q;
    note p1 {{ at = 0q; dur = 4q; pitch = D4; velocity = 0.7; }}
    note p2 {{ at = 4q; dur = 4q; pitch = A3; velocity = 0.7; }}
}}

track t_drums {{ target = &drums:events; }}
track t_bass  {{ target = &bass:events; }}
track t_piano {{ target = &piano:events; }}

place pl_drums {{ pattern = &p_drums; track = &t_drums; at = 0q; }}
place pl_bass  {{ pattern = &p_bass;  track = &t_bass;  at = 0q; }}
place pl_piano {{ pattern = &p_piano; track = &t_piano; at = 0q; }}
"#
        )
    };

    // 1. Cold render: 3 cached nodes (`drums`, `bass`, `piano`), and `drums` writes ONLY its 3
    //    tapped ports (`out`, `kick`, `snare`) -> 5 `.maac-stem` files total (not 10!).
    let base_plan = compile_source(&make_score("D2", "0.9", ""));
    let (uncached_base, _) = render_f64(&base_plan, None);
    let (cold, cold_stats) = render_f64(&base_plan, Some(cfg.clone()));
    assert_eq!(cold_stats, StemCacheStats { hits: 0, misses: 3 });
    assert_f64_bit_identical(&uncached_base, &cold, "multi-port kit cold vs uncached");
    assert_eq!(
        stem_files(dir.path()).len(),
        5,
        "expected 2 instrument stems + 3 tapped drum ports (out, kick, snare)"
    );

    // 2. Warm render reuses all 3 nodes including kick sidechain & snare reverb send bit-identically.
    let (warm, warm_stats) = render_f64(&base_plan, Some(cfg.clone()));
    assert_eq!(warm_stats, StemCacheStats { hits: 3, misses: 0 });
    assert_f64_bit_identical(&uncached_base, &warm, "multi-port kit warm vs uncached");

    // 3. Edit ONLY `bass`: `drums` (with kick sidechain + snare send) and `piano` both hit!
    let bass_edit_plan = compile_source(&make_score("F2", "0.9", ""));
    let (uncached_bass, _) = render_f64(&bass_edit_plan, None);
    let (cached_bass, bass_stats) = render_f64(&bass_edit_plan, Some(cfg.clone()));
    assert_eq!(bass_stats, StemCacheStats { hits: 2, misses: 1 });
    assert_f64_bit_identical(
        &uncached_bass,
        &cached_bass,
        "bass edit reuses kit piece ports",
    );

    // 4. Edit ONLY `drums` snare velocity: `bass` and `piano` hit, `drums` misses!
    let snare_edit_plan = compile_source(&make_score("F2", "0.5", ""));
    let (uncached_snare, _) = render_f64(&snare_edit_plan, None);
    let (cached_snare, snare_stats) = render_f64(&snare_edit_plan, Some(cfg.clone()));
    assert_eq!(snare_stats, StemCacheStats { hits: 2, misses: 1 });
    assert_f64_bit_identical(
        &uncached_snare,
        &cached_snare,
        "drum hit edit invalidates kit",
    );

    // 5. Connect a brand-new piece port (`&drums:hat -> &rev_send:in`): `drums` misses once to
    //    populate the new `hat` piece stem while `bass` and `piano` still hit; next run hits 3/3!
    let hat_tap_plan = compile_source(&make_score(
        "F2",
        "0.5",
        "connect c_hat_rev { from = &drums:hat; to = &rev_send:in; }",
    ));
    let (uncached_hat, _) = render_f64(&hat_tap_plan, None);
    let (cached_hat, hat_stats) = render_f64(&hat_tap_plan, Some(cfg.clone()));
    assert_eq!(hat_stats, StemCacheStats { hits: 2, misses: 1 });
    assert_f64_bit_identical(&uncached_hat, &cached_hat, "newly tapped kit piece port");
    let (cached_hat2, hat_stats2) = render_f64(&hat_tap_plan, Some(cfg.clone()));
    assert_eq!(hat_stats2, StemCacheStats { hits: 3, misses: 0 });
    assert_f64_bit_identical(
        &uncached_hat,
        &cached_hat2,
        "newly tapped kit piece warm hit",
    );

    // 6. Corrupt ONE stem file from the latest kit render and verify full kit self-heals bit-identically.
    //    Pick the newest `.maac-stem` file (one of the newly written `drums` piece/out stems).
    let mut files = stem_files(dir.path());
    files.sort_by_key(|p| fs::metadata(p).unwrap().modified().unwrap());
    let target = files.last().unwrap().clone();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target)
            .unwrap();
        let len = f.metadata().unwrap().len();
        f.seek(SeekFrom::Start(len / 2)).unwrap();
        let mut b = [0u8; 1];
        f.read_exact(&mut b).unwrap();
        b[0] ^= 0x80;
        f.seek(SeekFrom::Start(len / 2)).unwrap();
        f.write_all(&b).unwrap();
    }
    let (healed, healed_stats) = render_f64(&hat_tap_plan, Some(cfg.clone()));
    assert_eq!(healed_stats, StemCacheStats { hits: 2, misses: 1 });
    assert_f64_bit_identical(&uncached_hat, &healed, "corrupted kit piece self-heal");
    let (_, after_heal) = render_f64(&hat_tap_plan, Some(cfg.clone()));
    assert_eq!(after_heal, StemCacheStats { hits: 3, misses: 0 });
}
