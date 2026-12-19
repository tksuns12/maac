use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use hound::WavReader;
use oxideav_vorbis::decode_ogg_to_pcm;
use serde_json::Value;
use tempfile::tempdir;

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
fn cli_import_midi_roundtrips_hello_and_enforces_force_guard() {
    let dir = tempdir().unwrap();
    let hello = repo_path("examples/hello.maac");
    let mid_path = dir.path().join("hello.mid");
    let imported_maac = dir.path().join("imported.maac");
    let out_wav = dir.path().join("imported.wav");

    let exp = run_maac(&[
        "export-midi",
        hello.to_str().unwrap(),
        "-o",
        mid_path.to_str().unwrap(),
    ]);
    assert!(
        exp.status.success(),
        "export-midi failed: {}",
        String::from_utf8_lossy(&exp.stderr)
    );

    let imp = run_maac(&[
        "--json",
        "import-midi",
        mid_path.to_str().unwrap(),
        "-o",
        imported_maac.to_str().unwrap(),
        "--name",
        "hello_roundtrip",
    ]);
    assert!(
        imp.status.success(),
        "import-midi failed: {} / {}",
        String::from_utf8_lossy(&imp.stdout),
        String::from_utf8_lossy(&imp.stderr)
    );
    let json: Value = serde_json::from_slice(&imp.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["command"], "import-midi");
    assert_eq!(json["midi_import"]["track_count"], 2);
    assert_eq!(json["midi_import"]["verified"], true);
    assert!(json["midi_import"]["note_count"].as_u64().unwrap() > 10);
    assert!((json["midi_import"]["bpm"].as_f64().unwrap() - 84.0).abs() < 1.0);

    // Overwrite refused without --force.
    let dup = run_maac(&[
        "--json",
        "import-midi",
        mid_path.to_str().unwrap(),
        "-o",
        imported_maac.to_str().unwrap(),
    ]);
    assert!(!dup.status.success());
    let dup_json: Value = serde_json::from_slice(&dup.stdout).unwrap();
    assert_eq!(dup_json["code"], "E_OUTPUT_EXISTS");

    // Overwrite allowed with --force and --subdiv 12.
    let forced = run_maac(&[
        "import-midi",
        mid_path.to_str().unwrap(),
        "-o",
        imported_maac.to_str().unwrap(),
        "--subdiv",
        "12",
        "--force",
    ]);
    assert!(forced.status.success());

    // Build imported .maac -> audible WAV.
    let build = run_maac(&[
        "build",
        imported_maac.to_str().unwrap(),
        "-o",
        out_wav.to_str().unwrap(),
        "--profile",
        "song",
    ]);
    assert!(
        build.status.success(),
        "build imported.maac failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let mut reader = WavReader::open(&out_wav).unwrap();
    let peak = reader
        .samples::<f32>()
        .map(|s| s.unwrap().abs())
        .fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible imported MIDI render, got {peak}"
    );
}

#[test]
fn cli_init_lists_and_scaffolds_runnable_templates() {
    let dir = tempdir().unwrap();

    // 1. --list returns all 5 built-in templates.
    let list = run_maac(&["--json", "init", "--list"]);
    assert!(list.status.success());
    let list_json: Value = serde_json::from_slice(&list.stdout).unwrap();
    let templates = list_json["init"]["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 5);

    // 2. Directory output writes <DIR>/main.maac and compiles cleanly.
    let proj_dir = dir.path().join("my_song");
    let init_dir = run_maac(&[
        "--json",
        "init",
        proj_dir.to_str().unwrap(),
        "--template",
        "hello",
    ]);
    assert!(
        init_dir.status.success(),
        "init dir failed: {}",
        String::from_utf8_lossy(&init_dir.stderr)
    );
    assert!(proj_dir.join("main.maac").exists());
    let check = run_maac(&["check", proj_dir.to_str().unwrap()]);
    assert!(check.status.success());

    // Refuse overwrite without --force.
    let dup = run_maac(&[
        "--json",
        "init",
        proj_dir.to_str().unwrap(),
        "--template",
        "hello",
    ]);
    assert!(!dup.status.success());
    let dup_json: Value = serde_json::from_slice(&dup.stdout).unwrap();
    assert_eq!(dup_json["code"], "E_OUTPUT_EXISTS");

    // 3. Explicit .maac file output for sfx-pack works directly with export-sfx.
    let sfx_file = dir.path().join("custom_sfx.maac");
    let sfx_out = dir.path().join("sfx_out");
    let init_sfx = run_maac(&["init", sfx_file.to_str().unwrap(), "--template", "sfx-pack"]);
    assert!(init_sfx.status.success());
    assert!(sfx_file.exists());
    let exp_sfx = run_maac(&[
        "export-sfx",
        sfx_file.to_str().unwrap(),
        "-o",
        sfx_out.to_str().unwrap(),
        "--region",
        "coin",
        "--format",
        "ogg",
        "--trim-silence",
        "--profile",
        "song",
    ]);
    assert!(
        exp_sfx.status.success(),
        "export-sfx on scaffolded sfx-pack failed: {}",
        String::from_utf8_lossy(&exp_sfx.stderr)
    );
    assert!(sfx_out.join("coin.ogg").exists());
}

#[test]
fn cli_watch_once_supports_ogg_infer_analyze_and_sfx_mode() {
    let dir = tempdir().unwrap();
    let hello = repo_path("examples/hello.maac");
    let out_ogg = dir.path().join("live.ogg");

    // 1. Single-pass watch --once -o live.ogg --loop-wrap --analyze (auto-infers OGG).
    let res = run_maac(&[
        "--json",
        "watch",
        hello.to_str().unwrap(),
        "-o",
        out_ogg.to_str().unwrap(),
        "--loop-wrap",
        "--analyze",
        "--once",
    ]);
    assert!(
        res.status.success(),
        "watch --once failed: {} / {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    let ev: Value = serde_json::from_slice(&res.stdout).unwrap();
    assert_eq!(ev["ok"], true);
    assert_eq!(ev["cycle"], 1);
    assert_eq!(ev["format"], "ogg");
    assert!(ev["integrated_lufs"].as_f64().is_some());
    assert!(ev["true_peak_dbtp"].as_f64().is_some());
    assert!(ev["findings_count"].as_u64().is_some());
    let ogg_bytes = fs::read(&out_ogg).unwrap();
    let dec = decode_ogg_to_pcm(&ogg_bytes).expect("decode watched ogg");
    assert_eq!(dec.sample_rate, 48_000);

    // 2. watch --once --sfx-dir mode.
    let sfx_pack = repo_path("skills/maac-audio/examples/game-sfx-pack.maac");
    let sfx_dir = dir.path().join("watched_sfx");
    let sfx_res = run_maac(&[
        "--json",
        "watch",
        sfx_pack.to_str().unwrap(),
        "--sfx-dir",
        sfx_dir.to_str().unwrap(),
        "--region",
        "hit",
        "--format",
        "pcm16",
        "--trim-silence",
        "--once",
    ]);
    assert!(
        sfx_res.status.success(),
        "watch --sfx-dir failed: {} / {}",
        String::from_utf8_lossy(&sfx_res.stdout),
        String::from_utf8_lossy(&sfx_res.stderr)
    );
    let sfx_ev: Value = serde_json::from_slice(&sfx_res.stdout).unwrap();
    assert_eq!(sfx_ev["ok"], true);
    assert_eq!(sfx_ev["clips"], 1);
    assert!(sfx_dir.join("hit.wav").exists());
}

#[test]
fn cli_watch_rebuilds_on_save_survives_syntax_error_and_preserves_last_output() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("live.maac");
    let out_wav = dir.path().join("live.wav");

    let valid_v1 = r#"maac 1;
project w { score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node k { instrument = &studio.piano; }
pattern p { length = 2q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    let broken_v2 = "maac 1;\nproject broken { score = [0q, ; }\n";
    let valid_v3 = valid_v1.replace("pitch = C4", "pitch = G4");

    fs::write(&score, valid_v1).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_maac"))
        .args([
            "--json",
            "watch",
            score.to_str().unwrap(),
            "-o",
            out_wav.to_str().unwrap(),
            "--interval-ms",
            "60",
            "--max-rebuilds",
            "3",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maac watch");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // Cycle 1: initial build succeeds.
    reader.read_line(&mut line).unwrap();
    let ev1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev1["cycle"], 1);
    assert_eq!(ev1["ok"], true);
    let wav_v1 = fs::read(&out_wav).unwrap();
    assert!(!wav_v1.is_empty());

    // Cycle 2: broken syntax edit -> reports error, preserves v1 WAV untouched!
    fs::write(&score, broken_v2).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let ev2: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev2["cycle"], 2);
    assert_eq!(ev2["ok"], false);
    assert!(ev2["error_code"].as_str().is_some());
    assert_eq!(
        fs::read(&out_wav).unwrap(),
        wav_v1,
        "broken save must leave previous valid WAV intact"
    );

    // Cycle 3: fixed edit with new pitch -> rebuilds new WAV and exits cleanly.
    fs::write(&score, valid_v3).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let ev3: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev3["cycle"], 3);
    assert_eq!(ev3["ok"], true);

    let status = child.wait().unwrap();
    assert!(status.success());
    let wav_v3 = fs::read(&out_wav).unwrap();
    assert_ne!(wav_v3, wav_v1, "updated pitch must produce different WAV");
}

#[test]
fn cli_watch_oversized_asset_does_not_infinite_loop() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("song.maac");
    let big_asset = dir.path().join("big.pcm");

    // Create an asset strictly larger than watch's 4 MiB hash threshold.
    let big_len = 4 * 1024 * 1024 + 64;
    fs::write(&big_asset, vec![0u8; big_len]).unwrap();

    let oversized_score = r#"maac 1;
project w { score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
asset big { kind = audio; path = "big.pcm"; hash = "sha256:0000000000000000000000000000000000000000000000000000000000000000"; format = "pcm_f32le_interleaved/1"; rate = 48000Hz; channels = 1; frames = 16; }
node k { type = "core.sine/1"; }
pattern p { length = 1q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    let valid_score = r#"maac 1;
project w { score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node k { type = "core.sine/1"; }
pattern p { length = 1q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    fs::write(&score, oversized_score).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_maac"))
        .args([
            "--json",
            "watch",
            score.to_str().unwrap(),
            "--interval-ms",
            "50",
            "--max-rebuilds",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maac watch");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // Cycle 1 fails on the >4 MiB asset, and watches both song.maac and big.pcm.
    reader.read_line(&mut line).unwrap();
    let ev1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev1["cycle"], 1);
    assert_eq!(ev1["ok"], false);
    assert_eq!(ev1["watched_files"], 2);

    // Wait across multiple poll ticks without touching any file; watch must stay
    // idle and NOT enter an infinite rebuild loop (which would hit max-rebuilds=2).
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        child.try_wait().unwrap().is_none(),
        "watch must not trigger a spurious rebuild on an unmodified >4 MiB asset"
    );

    // Editing song.maac triggers cycle 2 and exits cleanly.
    fs::write(&score, valid_score).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let ev2: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev2["cycle"], 2);
    assert_eq!(ev2["ok"], true);

    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn cli_watch_recovers_from_initial_imported_file_error_when_import_is_fixed() {
    let dir = tempdir().unwrap();
    let shared = dir.path().join("shared");
    fs::create_dir_all(&shared).unwrap();
    let lib_path = shared.join("melody.maac");
    let entry_path = dir.path().join("main.maac");
    let out_wav = dir.path().join("live.wav");

    let lib_good = r#"maac 1;
library melody { version = "1.0.0"; }
pattern lead { length = 2q; note n1 { at = 0q; dur = 1q; pitch = E4; velocity = 8/10; } }
"#;
    let lib_broken = "maac 1;\nlibrary melody { version = ; }\n";
    let lib_hash = maac::bundle::sha256_digest(lib_good.as_bytes());
    let entry_src = format!(
        r#"maac 1;
project w {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}
tempo c {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
import melody {{ path = "shared/melody.maac"; hash = "{lib_hash}"; }}
node k {{ type = "core.sine/1"; }}
track t {{ target = &k:events; }}
place pl {{ pattern = &melody.lead; track = &t; at = 0q; }}
"#
    );

    // Initial state: imported file has a syntax error while entry is valid.
    fs::write(&lib_path, lib_broken).unwrap();
    fs::write(&entry_path, &entry_src).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_maac"))
        .args([
            "--json",
            "watch",
            entry_path.to_str().unwrap(),
            "-o",
            out_wav.to_str().unwrap(),
            "--interval-ms",
            "50",
            "--max-rebuilds",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maac watch");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // Cycle 1 fails on the broken import, yet watches both main.maac and shared/melody.maac.
    reader.read_line(&mut line).unwrap();
    let ev1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev1["cycle"], 1);
    assert_eq!(ev1["ok"], false);
    assert_eq!(ev1["watched_files"], 2);

    // Fix ONLY the imported library without touching main.maac -> cycle 2 succeeds!
    fs::write(&lib_path, lib_good).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let ev2: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev2["cycle"], 2);
    assert_eq!(ev2["ok"], true);
    assert_eq!(ev2["watched_files"], 2);

    let status = child.wait().unwrap();
    assert!(status.success());
    let mut wav = WavReader::open(&out_wav).unwrap();
    let peak = wav
        .samples::<f32>()
        .map(|s| s.unwrap().abs())
        .fold(0.0_f32, f32::max);
    assert!(
        peak > 0.01,
        "expected audible WAV after fixing imported file"
    );
}

#[test]
fn cli_watch_analyze_honors_window_and_rejects_incompatible_flags() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("two_bars.maac");
    let out_wav = dir.path().join("out.wav");
    let sfx_dir = dir.path().join("sfx");

    // 2 bars of 4/4 at 120 BPM = 4.0 seconds = 192,000 frames at 48 kHz.
    let two_bar_score = r#"maac 1;
project w { score = [0q, 8q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node k { type = "core.sine/1"; }
pattern p {
  length = 8q;
  note n1 { at = 0q; dur = 3q; pitch = C4; velocity = 8/10; }
  note n2 { at = 4q; dur = 3q; pitch = G4; velocity = 8/10; }
}
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    fs::write(&score, two_bar_score).unwrap();
    let score_str = score.to_str().unwrap();
    let wav_str = out_wav.to_str().unwrap();
    let sfx_str = sfx_dir.to_str().unwrap();

    // Legitimate check-only mode still works.
    let check_only = run_maac(&["--json", "watch", score_str, "--once"]);
    assert!(
        check_only.status.success(),
        "check-only watch failed: {}",
        String::from_utf8_lossy(&check_only.stderr)
    );

    // Full analyze vs windowed analyze: --window MUST slice the analyzed frames.
    let full_res = run_maac(&["--json", "watch", score_str, "--analyze", "--once"]);
    assert!(full_res.status.success());
    let full_ev: Value = serde_json::from_slice(&full_res.stdout).unwrap();
    let full_frames = full_ev["frames"].as_u64().unwrap();

    let win_res = run_maac(&[
        "--json",
        "watch",
        score_str,
        "--analyze",
        "--window",
        "bars:1-1",
        "--once",
    ]);
    assert!(
        win_res.status.success(),
        "watch --analyze --window failed: {} / {}",
        String::from_utf8_lossy(&win_res.stdout),
        String::from_utf8_lossy(&win_res.stderr)
    );
    let win_ev: Value = serde_json::from_slice(&win_res.stdout).unwrap();
    assert_eq!(win_ev["ok"], true);
    let win_frames = win_ev["frames"].as_u64().unwrap();
    assert!(
        win_frames < full_frames,
        "expected windowed analyze frames ({win_frames}) < full frames ({full_frames})"
    );
    assert_eq!(win_frames, 96_000);

    // --analyze --window with --preroll also works cleanly.
    let preroll_res = run_maac(&[
        "--json",
        "watch",
        score_str,
        "--analyze",
        "--window",
        "bars:2-2",
        "--preroll",
        "0.1",
        "--once",
    ]);
    assert!(
        preroll_res.status.success(),
        "watch --analyze --window --preroll failed: {} / {}",
        String::from_utf8_lossy(&preroll_res.stdout),
        String::from_utf8_lossy(&preroll_res.stderr)
    );
    let preroll_ev: Value = serde_json::from_slice(&preroll_res.stdout).unwrap();
    assert_eq!(preroll_ev["frames"], 96_000);

    // -o + --analyze + --window slices both the WAV output and the analysis.
    let audio_win_res = run_maac(&[
        "--json",
        "watch",
        score_str,
        "-o",
        wav_str,
        "--analyze",
        "--window",
        "bars:1-1",
        "--once",
    ]);
    assert!(
        audio_win_res.status.success(),
        "watch -o --analyze --window failed: {} / {}",
        String::from_utf8_lossy(&audio_win_res.stdout),
        String::from_utf8_lossy(&audio_win_res.stderr)
    );
    let audio_win_ev: Value = serde_json::from_slice(&audio_win_res.stdout).unwrap();
    assert_eq!(audio_win_ev["ok"], true);
    assert_eq!(audio_win_ev["frames"], 96_000);
    assert!(audio_win_ev["integrated_lufs"].as_f64().is_some());

    // Every incompatible flag combination must fail with E_USAGE (never silently ignored).
    let invalid_cases: Vec<Vec<&str>> = vec![
        vec![
            "--json", "watch", score_str, "--window", "bars:1-1", "--once",
        ],
        vec!["--json", "watch", score_str, "--preroll", "0.1", "--once"],
        vec![
            "--json",
            "watch",
            score_str,
            "-o",
            wav_str,
            "--window",
            "bars:1-1",
            "--loop-wrap",
            "--once",
        ],
        vec!["--json", "watch", score_str, "--format", "ogg", "--once"],
        vec![
            "--json",
            "watch",
            score_str,
            "--analyze",
            "--format",
            "ogg",
            "--once",
        ],
        vec!["--json", "watch", score_str, "--loop-wrap", "--once"],
        vec![
            "--json",
            "watch",
            score_str,
            "--analyze",
            "--loop-wrap",
            "--once",
        ],
        vec!["--json", "watch", score_str, "--lead", "k:out", "--once"],
        vec![
            "--json", "watch", score_str, "-o", wav_str, "--lead", "k:out", "--once",
        ],
        vec!["--json", "watch", score_str, "--region", "hit", "--once"],
        vec!["--json", "watch", score_str, "--variations", "2", "--once"],
        vec!["--json", "watch", score_str, "--seed-stride", "2", "--once"],
        vec![
            "--json",
            "watch",
            score_str,
            "--pitch-jitter-cents",
            "5",
            "--once",
        ],
        vec!["--json", "watch", score_str, "--trim-silence", "--once"],
        vec!["--json", "watch", score_str, "--manifest", "--once"],
        vec![
            "--json",
            "watch",
            score_str,
            "--sfx-dir",
            sfx_str,
            "--pad-ms",
            "20",
            "--once",
        ],
        vec![
            "--json",
            "watch",
            score_str,
            "--sfx-dir",
            sfx_str,
            "--silence-threshold-db",
            "-50",
            "--once",
        ],
        vec![
            "--json",
            "watch",
            score_str,
            "--sfx-dir",
            sfx_str,
            "--window",
            "bars:1-1",
            "--once",
        ],
    ];
    for args in invalid_cases {
        let out = run_maac(&args);
        assert!(
            !out.status.success(),
            "expected E_USAGE rejection for args {args:?}, but succeeded: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err_json: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "expected JSON E_USAGE for {args:?}, got stdout={:?} stderr={:?} ({e})",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(
            err_json["code"], "E_USAGE",
            "expected E_USAGE for {args:?}, got {err_json}"
        );
    }
}

#[test]
fn cli_watch_settles_non_atomic_truncate_then_write_save() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("live.maac");
    let out_wav = dir.path().join("live.wav");

    let valid_v1 = r#"maac 1;
project w { score = [0q, 1q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node k { type = "core.sine/1"; }
pattern p { length = 1q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    let valid_v2 = valid_v1.replace("pitch = C4", "pitch = G4");
    fs::write(&score, valid_v1).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_maac"))
        .args([
            "--json",
            "watch",
            score.to_str().unwrap(),
            "-o",
            out_wav.to_str().unwrap(),
            "--interval-ms",
            "50",
            "--max-rebuilds",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maac watch");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    reader.read_line(&mut line).unwrap();
    let ev1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev1["cycle"], 1);
    assert_eq!(ev1["ok"], true);
    let wav_v1 = fs::read(&out_wav).unwrap();

    // Non-atomic truncate-then-write save.
    fs::File::create(&score).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    fs::write(&score, &valid_v2).unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let ev2: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev2["cycle"], 2);
    assert_eq!(
        ev2["ok"], true,
        "non-atomic truncate-then-write save must not trigger a spurious FAIL cycle: {ev2}"
    );

    let status = child.wait().unwrap();
    assert!(status.success());
    assert_ne!(fs::read(&out_wav).unwrap(), wav_v1);
}

#[cfg(unix)]
#[test]
fn cli_watch_sigint_exits_cleanly_without_orphan_tmp_files() {
    let dir = tempdir().unwrap();
    let score = dir.path().join("live.maac");
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let out_wav = out_dir.join("live.wav");

    let valid_v1 = r#"maac 1;
project w { score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }
tempo c { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node k { instrument = &studio.piano; }
pattern p { length = 2q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; } }
track t { target = &k:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
    let valid_v2 = valid_v1.replace("pitch = C4", "pitch = G4");
    fs::write(&score, valid_v1).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_maac"))
        .args([
            "--json",
            "watch",
            score.to_str().unwrap(),
            "-o",
            out_wav.to_str().unwrap(),
            "--interval-ms",
            "50",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maac watch");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    reader.read_line(&mut line).unwrap();
    let ev1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev1["cycle"], 1);
    assert_eq!(ev1["ok"], true);

    // Trigger a second rebuild and interrupt with SIGINT while active.
    fs::write(&score, &valid_v2).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(60));
    let pid = child.id() as libc::pid_t;
    let rc = unsafe { libc::kill(pid, libc::SIGINT) };
    assert_eq!(rc, 0, "failed to deliver SIGINT to maac watch");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "maac watch did not exit cleanly after SIGINT"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert!(
        status.success(),
        "expected clean exit code 0 on SIGINT, got {status:?}"
    );

    // Ensure no orphan `.tmp*` files were left in the output directory and live.wav is valid.
    let entries: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.iter().all(|name| !name.starts_with(".tmp")),
        "found orphan temp files after SIGINT: {entries:?}"
    );
    let mut wav = WavReader::open(&out_wav).unwrap();
    assert!(wav.samples::<f32>().next().is_some());
}
