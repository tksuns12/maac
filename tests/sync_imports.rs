use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::tempdir;

fn run_maac(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maac"))
        .args(args)
        .output()
        .expect("run maac binary")
}

fn run_maac_in(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_maac"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run maac binary")
}

fn minimal_mono_wav(sample_value: i16) -> Vec<u8> {
    let sample_rate: u32 = 48_000;
    let num_samples: u32 = 128;
    let data_bytes = num_samples * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let s = if i < 16 { sample_value } else { 0 };
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

#[test]
fn sync_imports_propagates_shared_library_edit_across_seasonal_variants() {
    let dir = tempdir().unwrap();
    let shared_dir = dir.path().join("shared");
    fs::create_dir_all(&shared_dir).unwrap();

    let theme_path = shared_dir.join("town_theme.maac");
    let morning_path = dir.path().join("town_morning.maac");
    let winter_path = dir.path().join("town_winter.maac");

    let theme_v1 = r#"maac 1;

library town_theme {
  version = "1.0.0";
}

pattern melody {
  length = 4q;
  note n1 { at = 0q; dur = 2q; pitch = C4; velocity = 7/10; }
  note n2 { at = 2q; dur = 2q; pitch = G4; velocity = 7/10; }
}
"#;
    let morning_src = r#"maac 1;
// Morning version shares the town theme library.
project town_morning {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &lead:out;
}
tempo t { points = [(0q, 112bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
import theme {
  path = "shared/town_theme.maac";
  // placeholder pin filled by sync-imports
  hash = "";
}
node lead { instrument = &studio.piano; }
track tr { target = &lead:events; }
place p1 { pattern = &theme.melody; track = &tr; at = 0q; }
"#;
    let winter_src = r#"maac 1;
// Winter festival overlay on the exact same base melody.
project town_winter {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &bus:out;
}
tempo t { points = [(0q, 112bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
import theme {
  path = "shared/town_theme.maac";
  hash = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
}
node lead { instrument = &studio.piano; }
node bells { instrument = &studio.piano; }
node bus { type = "core.sum/1"; config = { channels = 2; }; }
connect w1 { from = &lead:out; to = &bus:in; }
connect w2 { from = &bells:out; to = &bus:in; }
track tr_lead { target = &lead:events; }
track tr_bells { target = &bells:events; }
pattern winter_chimes {
  length = 4q;
  note b1 { at = 0q; dur = 1q; pitch = C6; velocity = 5/10; }
}
place p_base { pattern = &theme.melody; track = &tr_lead; at = 0q; }
place p_bells { pattern = &winter_chimes; track = &tr_bells; at = 0q; }
"#;

    fs::write(&theme_path, theme_v1).unwrap();
    fs::write(&morning_path, morning_src).unwrap();
    fs::write(&winter_path, winter_src).unwrap();

    // 1. --check fails with E_HASH, emits machine-readable sync_imports report, and modifies zero files.
    let check_stale = run_maac(&[
        "--json",
        "sync-imports",
        "--check",
        dir.path().to_str().unwrap(),
    ]);
    assert!(!check_stale.status.success());
    let stale_json: Value = serde_json::from_slice(&check_stale.stdout).unwrap();
    assert_eq!(stale_json["ok"], false);
    assert_eq!(stale_json["code"], "E_HASH");
    assert_eq!(stale_json["sync_imports"]["check_only"], true);
    assert_eq!(stale_json["sync_imports"]["files_scanned"], 3);
    assert_eq!(stale_json["sync_imports"]["files_updated"], 2);
    assert_eq!(stale_json["sync_imports"]["pins_checked"], 2);
    assert_eq!(stale_json["sync_imports"]["pins_updated"], 2);
    let stale_updates = stale_json["sync_imports"]["updates"]
        .as_array()
        .expect("check --json must include structured updates list");
    assert_eq!(stale_updates.len(), 2);
    assert!(stale_updates
        .iter()
        .all(|u| u["kind"] == "import" && u["target"] == "shared/town_theme.maac"));
    assert_eq!(fs::read_to_string(&morning_path).unwrap(), morning_src);
    assert_eq!(fs::read_to_string(&winter_path).unwrap(), winter_src);

    // 2. Sync updates both variants in one pass and preserves comments verbatim.
    let synced = run_maac(&["--json", "sync-imports", dir.path().to_str().unwrap()]);
    assert!(
        synced.status.success(),
        "sync-imports failed: {} / {}",
        String::from_utf8_lossy(&synced.stdout),
        String::from_utf8_lossy(&synced.stderr)
    );
    let synced_json: Value = serde_json::from_slice(&synced.stdout).unwrap();
    assert_eq!(synced_json["ok"], true);
    assert_eq!(synced_json["command"], "sync-imports");
    assert_eq!(synced_json["sync_imports"]["files_scanned"], 3);
    assert_eq!(synced_json["sync_imports"]["files_updated"], 2);
    assert_eq!(synced_json["sync_imports"]["pins_checked"], 2);
    assert_eq!(synced_json["sync_imports"]["pins_updated"], 2);

    let updated_morning = fs::read_to_string(&morning_path).unwrap();
    assert!(updated_morning.contains("// Morning version shares the town theme library."));
    assert!(updated_morning.contains("// placeholder pin filled by sync-imports"));
    assert!(updated_morning.contains("builtin = \"std/studio/1.2.0\""));

    // 3. Both variants pass `maac check`, and `--check` now passes cleanly.
    for variant in [&morning_path, &winter_path] {
        let chk = run_maac(&["check", variant.to_str().unwrap()]);
        assert!(
            chk.status.success(),
            "maac check failed for {}: {}",
            variant.display(),
            String::from_utf8_lossy(&chk.stderr)
        );
    }
    let check_fresh = run_maac(&["sync-imports", "--check", dir.path().to_str().unwrap()]);
    assert!(
        check_fresh.status.success(),
        "sync-imports --check should pass: {}",
        String::from_utf8_lossy(&check_fresh.stderr)
    );

    // 4. Edit a bar in shared/town_theme.maac -> check fails until sync-imports runs again.
    let theme_v2 = theme_v1.replace("pitch = C4;", "pitch = E4;");
    fs::write(&theme_path, theme_v2).unwrap();

    let check_after_edit = run_maac(&["check", winter_path.to_str().unwrap()]);
    assert!(!check_after_edit.status.success());

    let resync = run_maac(&["sync-imports", dir.path().to_str().unwrap()]);
    assert!(
        resync.status.success(),
        "resync failed: {}",
        String::from_utf8_lossy(&resync.stderr)
    );
    let resync_text = String::from_utf8_lossy(&resync.stdout);
    assert!(resync_text.contains("updated 2 pins across 2 files"));

    // Both variants compile cleanly against the edited shared theme.
    for variant in [&morning_path, &winter_path] {
        let chk = run_maac(&["check", variant.to_str().unwrap()]);
        assert!(
            chk.status.success(),
            "maac check after resync failed for {}: {}",
            variant.display(),
            String::from_utf8_lossy(&chk.stderr)
        );
    }

    // 5. Idempotence: running again updates 0 pins.
    let idem = run_maac(&["--json", "sync-imports", dir.path().to_str().unwrap()]);
    assert!(idem.status.success());
    let idem_json: Value = serde_json::from_slice(&idem.stdout).unwrap();
    assert_eq!(idem_json["sync_imports"]["pins_updated"], 0);
    assert_eq!(idem_json["sync_imports"]["files_updated"], 0);
}

#[test]
fn sync_imports_converges_transitive_library_and_asset_chain_in_one_pass() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("assets")).unwrap();
    fs::create_dir_all(dir.path().join("shared")).unwrap();

    let bell_path = dir.path().join("assets/bell.wav");
    let leaf_lib = dir.path().join("shared/bell_kit.maac");
    let mid_lib = dir.path().join("shared/town_theme.maac");
    let song = dir.path().join("town_winter.maac");

    fs::write(&bell_path, minimal_mono_wav(12_000)).unwrap();

    // Level 1 library pins a local WAV sample and exports a sampler instrument + pattern.
    fs::write(
        &leaf_lib,
        r#"maac 1;
library bell_kit {
  version = "1.0.0";
}
sample bell_wav {
  path = "../assets/bell.wav";
  hash = "";
  root = C4;
}
instrument bell_voice {
  channels = 1;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &play:out;
    node amp { type = "synth.adsr/1"; }
    node play {
      type = "synth.sample/1";
      config = { zones = [{ sample = &bell_wav; low = key(0); high = key(127); }]; };
    }
  }
}
pattern base_chime {
  length = 2q;
  note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 8/10; }
}
"#,
    )
    .unwrap();

    // Level 2 library imports Level 1 library.
    fs::write(
        &mid_lib,
        r#"maac 1;
library town_theme {
  version = "1.0.0";
}
import bell_lib {
  path = "bell_kit.maac";
  hash = "";
}
pattern chime_pat {
  length = 2q;
  use inner { pattern = &bell_lib.base_chime; at = 0q; }
}
"#,
    )
    .unwrap();

    // Top-level song imports Level 2 library (and Level 1 for its bell instrument).
    fs::write(
        &song,
        r#"maac 1;
project town_winter {
  score = [0q, 2q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &bells:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import bell_lib {
  path = "shared/bell_kit.maac";
  hash = "";
}
import theme {
  path = "shared/town_theme.maac";
  hash = "";
}
node bells { instrument = &bell_lib.bell_voice; }
track tr { target = &bells:events; }
place p1 { pattern = &theme.chime_pat; track = &tr; at = 0q; }
"#,
    )
    .unwrap();

    // Single file invocation walks the transitive import closure bottom-up!
    let sync = run_maac(&["--json", "sync-imports", song.to_str().unwrap()]);
    assert!(
        sync.status.success(),
        "transitive sync failed: {} / {}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr)
    );
    let json: Value = serde_json::from_slice(&sync.stdout).unwrap();
    assert_eq!(json["sync_imports"]["files_scanned"], 3);
    assert_eq!(json["sync_imports"]["files_updated"], 3);
    assert_eq!(json["sync_imports"]["pins_updated"], 4);

    // Song passes `maac check` immediately after one pass.
    let chk = run_maac(&["check", song.to_str().unwrap()]);
    assert!(
        chk.status.success(),
        "check failed after transitive sync: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    // Now edit the bottom WAV asset -> single sync converges all 3 .maac files!
    fs::write(&bell_path, minimal_mono_wav(20_000)).unwrap();
    let sync2 = run_maac(&["--json", "sync-imports", song.to_str().unwrap()]);
    assert!(sync2.status.success());
    let json2: Value = serde_json::from_slice(&sync2.stdout).unwrap();
    assert_eq!(json2["sync_imports"]["files_updated"], 3);
    assert_eq!(json2["sync_imports"]["pins_updated"], 4);

    let chk2 = run_maac(&["check", song.to_str().unwrap()]);
    assert!(
        chk2.status.success(),
        "check failed after WAV update + transitive sync: {}",
        String::from_utf8_lossy(&chk2.stderr)
    );
}

#[test]
fn sync_imports_preserves_crlf_and_unrelated_formatting_byte_for_byte() {
    let dir = tempdir().unwrap();
    let lib = dir.path().join("lib.maac");
    let main = dir.path().join("main.maac");

    fs::write(
        &lib,
        "maac 1;\r\nlibrary l { version = \"1.0.0\"; }\r\npattern p { length = 2q; note n { at = 0q; dur = 1q; pitch = A4; velocity = 7/10; } }\r\n",
    )
    .unwrap();
    let original_main = concat!(
        "maac 1;\r\n",
        "// Keep CRLF and exact indentation!\r\n",
        "project crlf_test { score = [0q, 2q]; rate = 48000Hz; tempo = &t; meter = &m; output = &k:out; }\r\n",
        "tempo t { points = [(0q, 120bpm, step)]; }\r\n",
        "meter m { points = [(0q, 4, 4)]; }\r\n",
        "import studio { builtin = \"std/studio/1.2.0\"; }\r\n",
        "import l {   path = \"lib.maac\";   hash = \"\";   }\r\n",
        "node k { instrument = &studio.piano; }\r\n",
        "track tr { target = &k:events; }\r\n",
        "place pl { pattern = &l.p; track = &tr; at = 0q; }\r\n",
    );
    fs::write(&main, original_main).unwrap();

    let res = run_maac_in(dir.path(), &["sync-imports"]);
    assert!(
        res.status.success(),
        "default-cwd sync failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let updated = fs::read_to_string(&main).unwrap();
    let hash_out = run_maac(&["hash", lib.to_str().unwrap()]);
    let expected_hash = String::from_utf8_lossy(&hash_out.stdout).trim().to_owned();
    let expected_main =
        original_main.replace("hash = \"\";", &format!("hash = \"{expected_hash}\";"));
    assert_eq!(updated, expected_main);

    let chk = run_maac(&["check", main.to_str().unwrap()]);
    assert!(
        chk.status.success(),
        "check failed on CRLF main.maac: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
}

#[test]
fn sync_imports_rejects_cycle_and_missing_target_without_partial_writes() {
    // 1. Cycle refusal.
    let cycle_dir = tempdir().unwrap();
    let a = cycle_dir.path().join("a.maac");
    let b = cycle_dir.path().join("b.maac");
    let a_src =
        "maac 1;\nlibrary a { version = \"1.0.0\"; }\nimport b { path = \"b.maac\"; hash = \"\"; }\n";
    let b_src =
        "maac 1;\nlibrary b { version = \"1.0.0\"; }\nimport a { path = \"a.maac\"; hash = \"\"; }\n";
    fs::write(&a, a_src).unwrap();
    fs::write(&b, b_src).unwrap();

    let cycle_res = run_maac(&["--json", "sync-imports", cycle_dir.path().to_str().unwrap()]);
    assert!(!cycle_res.status.success());
    let cycle_json: Value = serde_json::from_slice(&cycle_res.stdout).unwrap();
    assert_eq!(cycle_json["code"], "E_REFERENCE");
    assert!(cycle_json["message"].as_str().unwrap().contains("cycle"));
    assert_eq!(fs::read_to_string(&a).unwrap(), a_src);
    assert_eq!(fs::read_to_string(&b).unwrap(), b_src);

    // 2. Two-phase safety: missing target in one file leaves another stale file untouched.
    let partial_dir = tempdir().unwrap();
    let shared = partial_dir.path().join("shared.maac");
    let good = partial_dir.path().join("good.maac");
    let broken = partial_dir.path().join("broken.maac");
    fs::write(&shared, "maac 1;\nlibrary s { version = \"1.0.0\"; }\n").unwrap();
    let good_src =
        "maac 1;\nlibrary g { version = \"1.0.0\"; }\nimport s { path = \"shared.maac\"; hash = \"\"; }\n";
    let broken_src = "maac 1;\nlibrary br { version = \"1.0.0\"; }\nimport m { path = \"does_not_exist.maac\"; hash = \"\"; }\n";
    fs::write(&good, good_src).unwrap();
    fs::write(&broken, broken_src).unwrap();

    let partial_res = run_maac(&["sync-imports", partial_dir.path().to_str().unwrap()]);
    assert!(!partial_res.status.success());
    assert_eq!(
        fs::read_to_string(&good).unwrap(),
        good_src,
        "failed sync-imports must not partially modify other files"
    );
}

#[test]
fn sync_imports_supports_explicit_project_root_and_rejects_escape() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("shared")).unwrap();
    fs::create_dir_all(dir.path().join("variants")).unwrap();

    let shared = dir.path().join("shared/theme.maac");
    let variant = dir.path().join("variants/winter.maac");

    fs::write(
        &shared,
        "maac 1;\nlibrary theme { version = \"1.0.0\"; }\npattern p { length = 2q; note n { at = 0q; dur = 1q; pitch = D4; velocity = 7/10; } }\n",
    )
    .unwrap();
    fs::write(
        &variant,
        r#"maac 1;
project winter { score = [0q, 2q]; rate = 48000Hz; tempo = &t; meter = &m; output = &k:out; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
import theme { path = "../shared/theme.maac"; hash = ""; }
node k { instrument = &studio.piano; }
track tr { target = &k:events; }
place pl { pattern = &theme.p; track = &tr; at = 0q; }
"#,
    )
    .unwrap();

    // Without --project-root, `../shared/theme.maac` escapes variants/ and is refused.
    let escape = run_maac(&["sync-imports", variant.to_str().unwrap()]);
    assert!(!escape.status.success());

    // With --project-root <dir>, it resolves and syncs cleanly.
    let ok = run_maac(&[
        "sync-imports",
        variant.to_str().unwrap(),
        "--project-root",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        ok.status.success(),
        "sync with --project-root failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let chk = run_maac(&[
        "check",
        variant.to_str().unwrap(),
        "--project-root",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        chk.status.success(),
        "check with --project-root failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
}

#[test]
fn sync_imports_updates_package_root_audio_asset_and_multiple_explicit_files() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("audio")).unwrap();
    fs::create_dir_all(dir.path().join("songs")).unwrap();

    let pcm_path = dir.path().join("audio/take.pcm");
    let mut pcm_bytes = Vec::new();
    for s in [0.0f32, 0.25, -0.25, 0.0] {
        pcm_bytes.extend_from_slice(&s.to_le_bytes());
    }
    fs::write(&pcm_path, &pcm_bytes).unwrap();

    let song_a = dir.path().join("songs/a.maac");
    let song_b = dir.path().join("songs/b.maac");
    let score_template = |name: &str| {
        format!(
            r#"maac 1;
project {name} {{ score = [0q, 2q]; rate = 48000Hz; tempo = &t; meter = &m; output = &c:out; }}
tempo t {{ points = [(0q, 120bpm, step)]; }}
meter m {{ points = [(0q, 4, 4)]; }}
asset take {{
  kind = audio;
  path = "audio/take.pcm";
  hash = "";
  format = "pcm_f32le_interleaved/1";
  rate = 48000Hz;
  channels = 1;
  frames = 4;
}}
track group {{}}
audio c {{ asset = &take; at = 0q; source = [0frame, 4frame]; mode = rate; track = &group; }}
"#
        )
    };
    fs::write(&song_a, score_template("song_a")).unwrap();
    fs::write(&song_b, score_template("song_b")).unwrap();

    let synced = run_maac(&[
        "--json",
        "sync-imports",
        song_a.to_str().unwrap(),
        song_b.to_str().unwrap(),
        "--project-root",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        synced.status.success(),
        "multi-file package-root asset sync failed: {} / {}",
        String::from_utf8_lossy(&synced.stdout),
        String::from_utf8_lossy(&synced.stderr)
    );
    let json: Value = serde_json::from_slice(&synced.stdout).unwrap();
    assert_eq!(json["sync_imports"]["files_updated"], 2);
    assert_eq!(json["sync_imports"]["pins_updated"], 2);
    assert_eq!(json["sync_imports"]["updates"][0]["kind"], "asset");
    assert_eq!(json["sync_imports"]["updates"][0]["alias"], "take");
    assert_eq!(
        json["sync_imports"]["updates"][0]["target"],
        "audio/take.pcm"
    );

    for song in [&song_a, &song_b] {
        let chk = run_maac(&[
            "check",
            song.to_str().unwrap(),
            "--project-root",
            dir.path().to_str().unwrap(),
        ]);
        assert!(
            chk.status.success(),
            "maac check failed for {}: {}",
            song.display(),
            String::from_utf8_lossy(&chk.stderr)
        );
    }
}

#[test]
fn sync_imports_rejects_inferred_filesystem_root() {
    let res = run_maac(&["--json", "sync-imports", "/"]);
    assert!(!res.status.success());
    let json: Value = serde_json::from_slice(&res.stdout).unwrap();
    assert_eq!(json["code"], "E_REFERENCE");
    assert!(
        json["message"].as_str().unwrap().contains("--project-root"),
        "expected --project-root hint, got: {}",
        json["message"]
    );
}
