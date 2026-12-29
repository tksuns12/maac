use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

fn invoke(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_maac"))
        .current_dir(cwd)
        .arg("--json")
        .args(args)
        .output()
        .unwrap()
}
fn value(output: &Output) -> Value {
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn profile_is_a_leaf_option_with_default_and_song_values() {
    let temp = tempdir().unwrap();
    fs::write(
        temp.path().join("main.maac"),
        "maac 1; library main { version = \"1\"; }",
    )
    .unwrap();
    for profile in ["default", "song"] {
        let result = invoke(temp.path(), &["check", "--profile", profile]);
        assert!(result.status.success(), "{result:?}");
        assert_eq!(value(&result)["ok"], true);
    }
    for args in [
        vec!["check", "--profile", "unlimited"],
        vec!["--profile", "song", "check"],
        vec!["hash", "main.maac", "--profile", "song"],
        vec!["instruments", "--profile", "song"],
    ] {
        let result = invoke(temp.path(), &args);
        assert!(!result.status.success());
        assert_eq!(value(&result)["code"], "E_USAGE");
    }
}

/// Conservative max-release accounting exceeds500M while actual note-off
/// release is zero: real CLI render coverage need not execute500M visits.
fn high_work_source() -> String {
    let mut source = String::from(
        r#"maac 1;
project p { score = [0q, 1/2q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &sound:out; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument dense {
 channels = 1;
 voice voice {
  channels = 1; amplitude = &amp; output = &wave0:out;
  node amp { type = "synth.adsr/1"; }
"#,
    );
    for i in 0..63 {
        source.push_str(&format!("node wave{i} {{ type = \"synth.sine/1\"; params = {{ phase = 0.25; level = 0.0001; }}; }}\n"));
    }
    source.push_str(
        r#" }
 control release { target = &voice.amp.params.release; default = 0s; }
}
node sound { instrument = &dense; config = { voices = 1000; }; }
pattern phrase { length = 1/2q;
"#,
    );
    for i in 0..1000 {
        source.push_str(&format!(
            "note n{i} {{ at = 0q; dur = 1/24000q; pitch = A4; velocity = 1; }}\n"
        ));
    }
    source.push_str(
        r#"}
track notes { target = &sound:events; }
place play { pattern = &phrase; track = &notes; at = 0q; }
curve release_later { clock = seconds; points = [(0s, 0s, step), (1/10s, 20s, step)]; }
automation later { target = &sound.params.release; curve = &release_later; at = 0s; }
"#,
    );
    source
}

fn success(cwd: &Path, args: &[&str]) -> Value {
    let output = invoke(cwd, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    let result = value(&output);
    assert_eq!(result["ok"], true);
    result
}
fn failure(cwd: &Path, args: &[&str], code: &str) {
    let output = invoke(cwd, args);
    assert!(!output.status.success(), "{args:?}: {output:?}");
    assert_eq!(value(&output)["code"], code, "{args:?}");
}

#[test]
fn large_source_requires_explicit_song_at_every_cli_boundary_and_retained_render() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("main.maac"), high_work_source()).unwrap();
    for profile in [vec![], vec!["--profile", "default"]] {
        let mut check = vec!["check"];
        check.extend(profile.iter().copied());
        failure(root, &check, "E_RESOURCE_LIMIT");
        let mut compile = vec!["compile", "-o", "rejected.json"];
        compile.extend(profile.iter().copied());
        failure(root, &compile, "E_RESOURCE_LIMIT");
        let mut build = vec!["build", "-o", "rejected.wav"];
        build.extend(profile.iter().copied());
        failure(root, &build, "E_RESOURCE_LIMIT");
    }
    assert!(!root.join("rejected.json").exists() && !root.join("rejected.wav").exists());
    let checked = success(root, &["check", "--profile", "song"]);
    assert_eq!(checked["notes"], 1000);
    assert_eq!(checked["frames"], 12000);
    failure(
        root,
        &[
            "query-events",
            "main.maac",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
        "E_RESOURCE_LIMIT",
    );
    let source_query = success(
        root,
        &[
            "query-events",
            "main.maac",
            "--profile",
            "song",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
    );
    assert_eq!(source_query["events"], serde_json::json!([]));
    success(root, &["compile", "--profile", "song", "-o", "song.json"]);
    failure(
        root,
        &[
            "query-events",
            "song.json",
            "--plan",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
        "E_RESOURCE_LIMIT",
    );
    let retained_query = success(
        root,
        &[
            "query-events",
            "song.json",
            "--plan",
            "--profile",
            "song",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
    );
    assert_eq!(retained_query["events"], serde_json::json!([]));
    success(
        root,
        &[
            "build",
            ".",
            "--profile",
            "song",
            "-o",
            "song.wav",
            "--format",
            "pcm16",
        ],
    );
    let wire: Value = serde_json::from_slice(&fs::read(root.join("song.json")).unwrap()).unwrap();
    assert!(wire.get("profile").is_none());
    fs::remove_file(root.join("main.maac")).unwrap();
    failure(
        root,
        &["render", "song.json", "-o", "default.wav"],
        "E_RESOURCE_LIMIT",
    );
    assert!(!root.join("default.wav").exists());
    success(
        root,
        &[
            "render",
            "song.json",
            "--profile",
            "song",
            "-o",
            "retained.wav",
            "--format",
            "pcm16",
        ],
    );
    assert_eq!(
        fs::read(root.join("song.wav")).unwrap(),
        fs::read(root.join("retained.wav")).unwrap()
    );
    assert_eq!(
        maac::cli::read_plan(&root.join("song.json"))
            .unwrap_err()
            .code,
        "E_RESOURCE_LIMIT"
    );
    maac::cli::read_plan_with_limits(&root.join("song.json"), &maac::plan::PlanLimits::song())
        .unwrap();
}

#[test]
fn song_does_not_relax_graph_or_source_limits_and_budget_failure_preserves_destination() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let source = high_work_source();
    fs::write(root.join("main.maac"), &source).unwrap();
    fs::write(root.join("protected.wav"), b"original").unwrap();
    failure(
        root,
        &["build", "--force", "-o", "protected.wav"],
        "E_RESOURCE_LIMIT",
    );
    assert_eq!(fs::read(root.join("protected.wav")).unwrap(), b"original");
    let too_many = source.replace(
        "node amp {",
        "node excess { type = \"synth.sine/1\"; } node amp {",
    );
    fs::write(root.join("main.maac"), too_many).unwrap();
    failure(root, &["check", "--profile", "song"], "E_RESOURCE_LIMIT");
    fs::write(root.join("main.maac"), vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    failure(root, &["check", "--profile", "song"], "E_RESOURCE_LIMIT");
}

#[test]
fn a_default_refusal_names_the_song_profile_when_song_would_allow_it() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("main.maac"), high_work_source()).unwrap();
    let hint = "--profile song allows up to 100000000000 units";
    let output = invoke(root, &["check"]);
    assert!(!output.status.success());
    let error = value(&output);
    assert_eq!(error["code"], "E_RESOURCE_LIMIT");
    assert_eq!(error["hint"], hint);
    let human = Command::new(env!("CARGO_BIN_EXE_maac"))
        .current_dir(root)
        .arg("check")
        .output()
        .unwrap();
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(stderr.starts_with("E_RESOURCE_LIMIT: "), "{stderr}");
    assert!(stderr.ends_with(&format!("\nhint: {hint}\n")), "{stderr}");

    // No hint where `song` would not help: work beyond its ceiling, under
    // either profile, and a graph limit that `song` leaves unchanged.
    let beyond = high_work_source()
        .replace("score = [0q, 1/2q]", "score = [0q, 160q]")
        .replace("(1/10s, 20s, step)", "(1/10s, 60s, step)");
    let too_many = high_work_source().replace(
        "node amp {",
        "node excess { type = \"synth.sine/1\"; } node amp {",
    );
    for (source, refusal) in [(beyond, "execution work"), (too_many, "graph")] {
        fs::write(root.join("main.maac"), source).unwrap();
        for args in [vec!["check"], vec!["check", "--profile", "song"]] {
            let output = invoke(root, &args);
            assert!(!output.status.success(), "{args:?}");
            let error = value(&output);
            assert_eq!(error["code"], "E_RESOURCE_LIMIT", "{args:?}");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(refusal), "{args:?}: {message}");
            assert!(error.get("hint").is_none(), "{args:?}: {error}");
        }
    }
}

/// `patch --check-compile` compiles what the patch leaves under its profile:
/// the default refuses this source's work and names `song`, which allows it.
#[test]
fn a_checked_patch_compiles_under_its_profile() {
    use maac::editing::{Operation, SourceDocument, Transaction};
    let temp = tempdir().unwrap();
    let root = temp.path();
    let source = high_work_source();
    fs::write(root.join("main.maac"), &source).unwrap();
    let transaction = Transaction::new(
        SourceDocument::parse(source.as_str())
            .unwrap()
            .revision()
            .to_owned(),
        vec![Operation::Set {
            object: vec!["play".into()],
            field: vec!["label".into()],
            value: serde_json::json!({"t":"string","v":"dense"}),
            expect: None,
            expect_absent: false,
        }],
    )
    .unwrap();
    fs::write(root.join("edit.json"), transaction.to_json().unwrap()).unwrap();
    let patch = ["patch", "main.maac", "edit.json", "-o", "out.maac"];

    let output = invoke(root, &[&patch[..], &["--check-compile"]].concat());
    assert!(!output.status.success());
    let error = value(&output);
    assert_eq!(error["code"], "E_RESOURCE_LIMIT");
    assert_eq!(
        error["hint"],
        "--profile song allows up to 100000000000 units"
    );
    assert!(!root.join("out.maac").exists());

    success(
        root,
        &[&patch[..], &["--check-compile", "--profile", "song"]].concat(),
    );
    assert!(root.join("out.maac").exists());
}

fn dense_plan_json_source() -> String {
    let mut src = String::from(
        r#"maac 1;
project dense_json { score = [0q, 2q]; rate = 48000Hz; tail = 0s; tempo = &clock; meter = &metre; output = &sound:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node sound { type = "core.sine/1"; config = { voices = 4; }; params = { attack = 0s; release = 0s; }; }
node ctrl { type = "core.constant/1"; params = { value = 0; }; }
pattern p10 {
  length = 1/1000q;
"#,
    );
    for i in 0..10 {
        src.push_str(&format!(
            "  note n{i} {{ at = {i}/10000q; dur = 1/10000q; pitch = A4; velocity = 0.5; }}\n"
        ));
    }
    src.push_str("}\npattern p100 { length = 1/100q;\n");
    for i in 0..10 {
        src.push_str(&format!(
            "  use u{i} {{ pattern = &p10; at = {i}/1000q; }}\n"
        ));
    }
    src.push_str("}\npattern p1000 { length = 1/10q;\n");
    for i in 0..10 {
        src.push_str(&format!(
            "  use v{i} {{ pattern = &p100; at = {i}/100q; }}\n"
        ));
    }
    src.push_str("}\ntrack t { target = &sound:events; }\n");
    for i in 0..15 {
        src.push_str(&format!(
            "place pl_dense_section_{i:02} {{ pattern = &p1000; track = &t; at = {i}/10q; }}\n"
        ));
    }
    src
}

#[test]
fn large_plan_json_requires_song_profile_on_compile_render_and_query() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("main.maac"), dense_plan_json_source()).unwrap();
    let expected_hint = format!(
        "--profile song allows up to {} bytes of plan JSON",
        maac::plan::PlanLimits::MAX_SONG_JSON_BYTES
    );

    let check_default = invoke(root, &["check"]);
    assert!(!check_default.status.success());
    let check_err = value(&check_default);
    assert_eq!(check_err["code"], "E_RESOURCE_LIMIT");
    assert_eq!(check_err["hint"], expected_hint);

    let compile_default = invoke(root, &["compile", "-o", "bad.json"]);
    assert!(!compile_default.status.success());
    assert_eq!(value(&compile_default)["code"], "E_RESOURCE_LIMIT");
    assert_eq!(value(&compile_default)["hint"], expected_hint);
    assert!(!root.join("bad.json").exists());

    success(root, &["check", "--profile", "song"]);
    success(root, &["compile", "--profile", "song", "-o", "song.json"]);
    let json_len = fs::metadata(root.join("song.json")).unwrap().len() as usize;
    assert!(
        json_len > maac::plan::PlanLimits::MAX_JSON_BYTES,
        "expected compiled plan >4 MiB, got {json_len} bytes"
    );

    let render_default = invoke(root, &["render", "song.json", "-o", "bad.wav"]);
    assert!(!render_default.status.success());
    assert_eq!(value(&render_default)["code"], "E_RESOURCE_LIMIT");
    assert_eq!(value(&render_default)["hint"], expected_hint);
    assert!(!root.join("bad.wav").exists());

    let query_default = invoke(
        root,
        &[
            "query-events",
            "song.json",
            "--plan",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
    );
    assert!(!query_default.status.success());
    assert_eq!(value(&query_default)["code"], "E_RESOURCE_LIMIT");
    assert_eq!(value(&query_default)["hint"], expected_hint);

    success(
        root,
        &[
            "render",
            "song.json",
            "--profile",
            "song",
            "-o",
            "ok.wav",
            "--format",
            "pcm16",
        ],
    );
    assert!(root.join("ok.wav").exists());
    let queried = success(
        root,
        &[
            "query-events",
            "song.json",
            "--plan",
            "--profile",
            "song",
            "--start-q",
            "0",
            "--end-q",
            "0",
        ],
    );
    assert_eq!(queried["events"], serde_json::json!([]));
    let loaded = maac::cli::read_plan_artifact_with_limits(
        &root.join("song.json"),
        &maac::plan::PlanLimits::song(),
    )
    .unwrap();
    assert_eq!(loaded.event_count(), 15_000);
}
