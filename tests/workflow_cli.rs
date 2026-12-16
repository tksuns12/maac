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
