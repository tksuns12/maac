use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use hound::WavReader;
use maac::cli::{execute_artifact_with_range, Command as CliCommand, FormatArg, ProfileArg};
use maac::export::FrameRange;
use serde_json::Value;
use tempfile::tempdir;

const OVERLOAD_SOURCE: &str = r#"maac 1;
project overload {
  score = [0q, 1q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &sine:out;
  tail = 0s;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
pattern phrase {
  length = 1q;
  note impulse { at = 0q; dur = 1/2q; pitch = A4; velocity = 1; }
}
track melody { target = &sine:events; }
place notes { pattern = &phrase; track = &melody; at = 0q; }
node sine {
  type = "core.sine/1";
  params = { attack = 0s; release = 0s; level = 2; };
}
"#;

fn run(args: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_maac"));
    for argument in args {
        command.arg(argument);
    }
    command.output().expect("maac process starts")
}

fn json_stdout(output: &Output) -> Value {
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {:?}",
        output.stderr
    );
    serde_json::from_slice(&output.stdout).expect("command emits JSON")
}

fn render_plan(directory: &Path, plan: &Path, output_name: &str, extra: &[&Path]) -> Value {
    let output = directory.join(output_name);
    let mut args = vec![
        Path::new("--json"),
        Path::new("render"),
        plan,
        Path::new("-o"),
        output.as_path(),
    ];
    args.extend_from_slice(extra);
    let result = run(&args);
    assert!(result.status.success(), "render failed: {:?}", result);
    json_stdout(&result)
}

fn float_samples(path: &Path) -> Vec<f32> {
    let mut reader = WavReader::open(path).expect("WAV opens");
    reader.samples::<f32>().map(Result::unwrap).collect()
}

fn float_sample_bits(path: &Path) -> Vec<u32> {
    float_samples(path).into_iter().map(f32::to_bits).collect()
}

fn pcm16_samples(path: &Path) -> Vec<i16> {
    let mut reader = WavReader::open(path).expect("WAV opens");
    reader.samples::<i16>().map(Result::unwrap).collect()
}

#[test]
fn stateful_delay_range_is_an_exact_reset_origin_slice_in_both_formats() {
    let directory = tempdir().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/core-delay.maac");
    let plan = directory.path().join("delay.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);

    let full = render_plan(directory.path(), &plan, "full.wav", &[]);
    assert_eq!(full["frames"], 38_400);

    let start = Path::new("--start-frame");
    let start_value = Path::new("2400");
    let end = Path::new("--end-frame");
    let end_value = Path::new("7200");
    let crop = render_plan(
        directory.path(),
        &plan,
        "crop.wav",
        &[start, start_value, end, end_value],
    );
    assert_eq!(crop["frames"], 4_800);
    assert_eq!(crop["start_frame"], 2_400);
    assert_eq!(crop["end_frame"], 7_200);

    let full_samples = float_sample_bits(&directory.path().join("full.wav"));
    let crop_samples = float_sample_bits(&directory.path().join("crop.wav"));
    assert!(
        crop_samples.iter().any(|bits| bits & 0x7fff_ffff != 0),
        "delay excerpt should contain rendered signal"
    );
    assert_eq!(crop_samples, full_samples[2_400..7_200]);

    let full_pcm = render_plan(
        directory.path(),
        &plan,
        "full.pcm16.wav",
        &[Path::new("--format"), Path::new("pcm16")],
    );
    assert_eq!(full_pcm["frames"], 38_400);
    let crop_pcm = render_plan(
        directory.path(),
        &plan,
        "crop.pcm16.wav",
        &[
            Path::new("--format"),
            Path::new("pcm16"),
            start,
            start_value,
            end,
            end_value,
        ],
    );
    assert_eq!(crop_pcm["frames"], 4_800);
    let full_pcm_samples = pcm16_samples(&directory.path().join("full.pcm16.wav"));
    let crop_pcm_samples = pcm16_samples(&directory.path().join("crop.pcm16.wav"));
    assert_eq!(crop_pcm_samples, full_pcm_samples[2_400..7_200]);
}

#[test]
fn empty_and_full_ranges_report_metadata_without_changing_default_result_fields() {
    let directory = tempdir().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/tempo-ramps.maac");
    let plan = directory.path().join("tempo.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);

    let default_result = render_plan(directory.path(), &plan, "default.wav", &[]);
    assert_eq!(default_result["frames"], 208_158);
    assert!(default_result.get("start_frame").is_none());
    assert!(default_result.get("end_frame").is_none());

    let full_result = render_plan(
        directory.path(),
        &plan,
        "explicit-full.wav",
        &[
            Path::new("--start-frame"),
            Path::new("0"),
            Path::new("--end-frame"),
            Path::new("208158"),
        ],
    );
    assert_eq!(full_result["frames"], 208_158);
    assert_eq!(full_result["start_frame"], 0);
    assert_eq!(full_result["end_frame"], 208_158);
    assert_eq!(
        float_sample_bits(&directory.path().join("explicit-full.wav")),
        float_sample_bits(&directory.path().join("default.wav"))
    );

    let empty_result = render_plan(
        directory.path(),
        &plan,
        "empty.wav",
        &[
            Path::new("--start-frame"),
            Path::new("100"),
            Path::new("--end-frame"),
            Path::new("100"),
        ],
    );
    assert_eq!(empty_result["frames"], 0);
    assert_eq!(empty_result["start_frame"], 100);
    assert_eq!(empty_result["end_frame"], 100);
    assert!(float_samples(&directory.path().join("empty.wav")).is_empty());
}

#[test]
fn invalid_range_and_missing_pair_preserve_destinations() {
    let directory = tempdir().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/core-delay.maac");
    let plan = directory.path().join("delay.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);

    let destination = directory.path().join("existing.wav");
    fs::write(&destination, b"keep this destination").unwrap();
    let invalid = run(&[
        Path::new("--json"),
        Path::new("render"),
        plan.as_path(),
        Path::new("-o"),
        destination.as_path(),
        Path::new("--force"),
        Path::new("--start-frame"),
        Path::new("7200"),
        Path::new("--end-frame"),
        Path::new("2400"),
    ]);
    assert!(!invalid.status.success());
    let error = json_stdout(&invalid);
    assert_eq!(error["ok"], false);
    assert_eq!(error["code"], "E_RANGE");
    assert_eq!(fs::read(&destination).unwrap(), b"keep this destination");

    let missing_pair = run(&[
        Path::new("--json"),
        Path::new("render"),
        plan.as_path(),
        Path::new("-o"),
        destination.as_path(),
        Path::new("--force"),
        Path::new("--start-frame"),
        Path::new("100"),
    ]);
    assert!(!missing_pair.status.success());
    let error = json_stdout(&missing_pair);
    assert_eq!(error["ok"], false);
    assert_eq!(error["code"], "E_USAGE");
    assert_eq!(fs::read(&destination).unwrap(), b"keep this destination");

    let missing_end_pair = run(&[
        Path::new("--json"),
        Path::new("render"),
        plan.as_path(),
        Path::new("-o"),
        destination.as_path(),
        Path::new("--force"),
        Path::new("--end-frame"),
        Path::new("100"),
    ]);
    assert!(!missing_end_pair.status.success());
    let error = json_stdout(&missing_end_pair);
    assert_eq!(error["ok"], false);
    assert_eq!(error["code"], "E_USAGE");
    assert_eq!(fs::read(&destination).unwrap(), b"keep this destination");

    let out_of_bounds = run(&[
        Path::new("--json"),
        Path::new("render"),
        plan.as_path(),
        Path::new("-o"),
        destination.as_path(),
        Path::new("--force"),
        Path::new("--start-frame"),
        Path::new("0"),
        Path::new("--end-frame"),
        Path::new("38401"),
    ]);
    assert!(!out_of_bounds.status.success());
    let error = json_stdout(&out_of_bounds);
    assert_eq!(error["ok"], false);
    assert_eq!(error["code"], "E_RANGE");
    assert_eq!(fs::read(&destination).unwrap(), b"keep this destination");

    let overload_source = directory.path().join("overload.maac");
    let overload_plan = directory.path().join("overload.json");
    fs::write(&overload_source, OVERLOAD_SOURCE).unwrap();
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        overload_source.as_path(),
        Path::new("-o"),
        overload_plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);
    let overload_destination = directory.path().join("overload.wav");
    fs::write(&overload_destination, b"preserve on crop validation error").unwrap();
    let overload = run(&[
        Path::new("--json"),
        Path::new("render"),
        overload_plan.as_path(),
        Path::new("-o"),
        overload_destination.as_path(),
        Path::new("--force"),
        Path::new("--format"),
        Path::new("pcm16"),
        Path::new("--start-frame"),
        Path::new("0"),
        Path::new("--end-frame"),
        Path::new("1"),
    ]);
    assert!(!overload.status.success());
    let error = json_stdout(&overload);
    assert_eq!(error["code"], "E_PCM16_RANGE");
    assert_eq!(
        fs::read(&overload_destination).unwrap(),
        b"preserve on crop validation error"
    );

    let before_crop_destination = directory.path().join("overload-before-crop.wav");
    fs::write(
        &before_crop_destination,
        b"preserve on before-crop validation error",
    )
    .unwrap();
    let before_crop = run(&[
        Path::new("--json"),
        Path::new("render"),
        overload_plan.as_path(),
        Path::new("-o"),
        before_crop_destination.as_path(),
        Path::new("--force"),
        Path::new("--format"),
        Path::new("pcm16"),
        Path::new("--start-frame"),
        Path::new("20000"),
        Path::new("--end-frame"),
        Path::new("20001"),
    ]);
    assert!(!before_crop.status.success());
    let error = json_stdout(&before_crop);
    assert_eq!(error["code"], "E_PCM16_RANGE");
    assert_eq!(
        fs::read(&before_crop_destination).unwrap(),
        b"preserve on before-crop validation error"
    );
}

#[test]
fn newest_artifact_audio_and_modulation_range_matches_full_payload() {
    let directory = tempdir().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/core-modulation.maac");
    let plan = directory.path().join("modulation.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("--project-root"),
        Path::new("."),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);
    let plan_json: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    assert_eq!(plan_json["version"], 7);

    let full = render_plan(directory.path(), &plan, "mod-full.wav", &[]);
    assert_eq!(full["frames"], 109_688);
    let crop = render_plan(
        directory.path(),
        &plan,
        "mod-crop.wav",
        &[
            Path::new("--start-frame"),
            Path::new("48000"),
            Path::new("--end-frame"),
            Path::new("72000"),
        ],
    );
    assert_eq!(crop["frames"], 24_000);
    let full_samples = float_sample_bits(&directory.path().join("mod-full.wav"));
    let crop_samples = float_sample_bits(&directory.path().join("mod-crop.wav"));
    assert!(
        crop_samples.iter().any(|bits| bits & 0x7fff_ffff != 0),
        "modulation excerpt should contain rendered signal"
    );
    assert_eq!(crop_samples, full_samples[96_000..144_000]);
}

#[test]
fn range_helper_rejects_non_render_commands_before_publication() {
    let directory = tempdir().unwrap();
    let output = directory.path().join("must-not-exist.wav");
    let command = CliCommand::Build {
        input: Some(PathBuf::from("examples/core-delay.maac")),
        output: output.clone(),
        format: FormatArg::Float32,
        window: None,
        preroll: None,
        loop_wrap: false,
        force: false,
        project_root: None,
        profile: ProfileArg::Default,
    };
    let error = execute_artifact_with_range(&command, Some(FrameRange::new(0, 1))).unwrap_err();
    assert_eq!(error.code, "E_USAGE");
    assert!(!output.exists());
}

#[test]
fn render_help_documents_the_paired_range_flags() {
    let help = run(&[Path::new("render"), Path::new("--help")]);
    assert!(help.status.success(), "help failed: {:?}", help);
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("--start-frame"));
    assert!(stdout.contains("--end-frame"));
}

fn compile_delay_plan(directory: &Path) -> PathBuf {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/core-delay.maac");
    let plan = directory.join("delay.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);
    plan
}

#[test]
fn a_preview_that_reaches_back_to_frame_zero_is_exact() {
    let directory = tempdir().unwrap();
    let plan = compile_delay_plan(directory.path());
    render_plan(directory.path(), &plan, "full.wav", &[]);
    let args = [
        Path::new("--start-frame"),
        Path::new("2400"),
        Path::new("--end-frame"),
        Path::new("7200"),
        Path::new("--preroll-frames"),
        Path::new("5000"),
    ];
    let preview = render_plan(directory.path(), &plan, "preview.wav", &args);
    assert_eq!(preview["frames"], 4_800);
    let full = float_sample_bits(&directory.path().join("full.wav"));
    let preview = float_sample_bits(&directory.path().join("preview.wav"));
    assert_eq!(preview, full[2_400..7_200]);
}

#[test]
fn a_short_preview_starts_early_from_reset_state_and_says_it_is_approximate() {
    let directory = tempdir().unwrap();
    let plan = compile_delay_plan(directory.path());
    render_plan(directory.path(), &plan, "full.wav", &[]);
    let args = [
        Path::new("--start-frame"),
        Path::new("20000"),
        Path::new("--end-frame"),
        Path::new("24800"),
        Path::new("--preroll-frames"),
        Path::new("100"),
    ];
    let preview = render_plan(directory.path(), &plan, "preview.wav", &args);
    assert_eq!(preview["frames"], 4_800);
    assert_eq!(preview["start_frame"], 20_000);
    assert_eq!(preview["approximate"], true);
    assert_eq!(preview["render_start_frame"], 19_900);
    let exact = render_plan(
        directory.path(),
        &plan,
        "exact.wav",
        &[
            Path::new("--start-frame"),
            Path::new("20000"),
            Path::new("--end-frame"),
            Path::new("24800"),
        ],
    );
    assert!(exact.get("approximate").is_none());
    assert!(exact.get("render_start_frame").is_none());
    let preview = float_sample_bits(&directory.path().join("preview.wav"));
    let exact = float_sample_bits(&directory.path().join("exact.wav"));
    assert_eq!(preview.len(), exact.len());
    // The delay's earlier history is missing from the preview.
    assert_ne!(preview, exact);
    assert!(float_samples(&directory.path().join("preview.wav"))
        .iter()
        .all(|sample| sample.is_finite()));
}

#[test]
fn a_previews_warm_up_frames_cannot_overload_pcm16() {
    // The note overloads PCM16 from frame 1 to its end at 12000. The preview
    // restarts it at 11900, so its warm-up overloads, but nothing it writes
    // does; the exact excerpt fails because the plan itself overloads.
    let directory = tempdir().unwrap();
    let source = directory.path().join("overload.maac");
    fs::write(&source, OVERLOAD_SOURCE).unwrap();
    let plan = directory.path().join("overload.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);
    let render = |extra: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_maac"));
        command.current_dir(directory.path());
        command.args(["--json", "render"]).arg(&plan);
        command.args(["-o", "out.wav", "--force", "--format", "pcm16"]);
        command.args(["--start-frame", "12000", "--end-frame", "12100"]);
        command.args(extra);
        command.output().unwrap()
    };
    assert!(!render(&[]).status.success());
    let preview = render(&["--preroll-frames", "100"]);
    assert!(preview.status.success(), "preview failed: {preview:?}");
}

#[test]
fn a_preview_does_not_render_the_frames_after_it() {
    // The plan overloads PCM16 shortly after frame 0. An exact excerpt of
    // frame 0 still reports that (see the range test above); a preview of the
    // same frame stops at its end and does not.
    let directory = tempdir().unwrap();
    let source = directory.path().join("overload.maac");
    fs::write(&source, OVERLOAD_SOURCE).unwrap();
    let plan = directory.path().join("overload.json");
    let compile = run(&[
        Path::new("--json"),
        Path::new("compile"),
        source.as_path(),
        Path::new("-o"),
        plan.as_path(),
    ]);
    assert!(compile.status.success(), "compile failed: {:?}", compile);
    let render = |extra: &[&Path]| {
        let mut args = vec![
            Path::new("--json"),
            Path::new("render"),
            plan.as_path(),
            Path::new("-o"),
            Path::new("out.wav"),
            Path::new("--force"),
            Path::new("--format"),
            Path::new("pcm16"),
            Path::new("--start-frame"),
            Path::new("0"),
            Path::new("--end-frame"),
            Path::new("1"),
        ];
        args.extend_from_slice(extra);
        let mut command = Command::new(env!("CARGO_BIN_EXE_maac"));
        command.current_dir(directory.path());
        for argument in args {
            command.arg(argument);
        }
        command.output().unwrap()
    };
    assert!(!render(&[]).status.success());
    let preview = render(&[Path::new("--preroll-frames"), Path::new("1")]);
    assert!(preview.status.success(), "preview failed: {preview:?}");
}

#[test]
fn a_preroll_needs_a_start_frame() {
    let directory = tempdir().unwrap();
    let plan = compile_delay_plan(directory.path());
    let result = run(&[
        Path::new("--json"),
        Path::new("render"),
        plan.as_path(),
        Path::new("-o"),
        directory.path().join("x.wav").as_path(),
        Path::new("--preroll-frames"),
        Path::new("100"),
    ]);
    assert!(!result.status.success());
}

#[test]
fn build_window_exports_exact_region_and_bars_excerpts_plus_preroll_preview() {
    let directory = tempdir().unwrap();
    let src = r#"maac 1;
project p {
  score = [0q, 16q]; rate = 48000Hz; tail = 0s;
  tempo = &clock; meter = &metre; output = &s:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node s { type = "core.sine/1"; params = { attack = 1ms; release = 10ms; level = 0.25; }; }
region sec_b { span = [4q, 8q]; label = "Bar 2"; }
pattern pat {
  length = 4q;
  note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.8; }
}
track t { target = &s:events; }
place pl { pattern = &pat; track = &t; at = 0q; count = 4; }
"#;
    let source = directory.path().join("song.maac");
    fs::write(&source, src).unwrap();

    let full_wav = directory.path().join("full.wav");
    let win_region = directory.path().join("sec_b.wav");
    let win_bars = directory.path().join("bar2.wav");
    let win_preroll = directory.path().join("bar2_pre.wav");

    assert!(run(&[
        Path::new("build"),
        source.as_path(),
        Path::new("-o"),
        full_wav.as_path(),
    ])
    .status
    .success());

    let reg_out = run(&[
        Path::new("--json"),
        Path::new("build"),
        source.as_path(),
        Path::new("-o"),
        win_region.as_path(),
        Path::new("--window"),
        Path::new("region:sec_b"),
    ]);
    assert!(reg_out.status.success(), "region build failed: {reg_out:?}");
    let reg_json: Value = serde_json::from_slice(&reg_out.stdout).unwrap();
    assert_eq!(reg_json["start_frame"], 96_000);
    assert_eq!(reg_json["end_frame"], 192_000);
    assert!(reg_json.get("approximate").is_none());

    let bars_out = run(&[
        Path::new("--json"),
        Path::new("build"),
        source.as_path(),
        Path::new("-o"),
        win_bars.as_path(),
        Path::new("--window"),
        Path::new("bars:2-2"),
    ]);
    assert!(bars_out.status.success(), "bars build failed: {bars_out:?}");

    let pre_out = run(&[
        Path::new("--json"),
        Path::new("build"),
        source.as_path(),
        Path::new("-o"),
        win_preroll.as_path(),
        Path::new("--window"),
        Path::new("bars:2-2"),
        Path::new("--preroll"),
        Path::new("0.5"),
    ]);
    assert!(
        pre_out.status.success(),
        "preroll build failed: {pre_out:?}"
    );
    let pre_json: Value = serde_json::from_slice(&pre_out.stdout).unwrap();
    assert_eq!(pre_json["approximate"], true);
    assert_eq!(pre_json["render_start_frame"], 72_000);

    let full_samples = float_samples(&full_wav);
    let reg_samples = float_samples(&win_region);
    let bars_samples = float_samples(&win_bars);
    assert_eq!(reg_samples, full_samples[96_000..192_000]);
    assert_eq!(bars_samples, reg_samples);
}
