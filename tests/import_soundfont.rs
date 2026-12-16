use std::fs;
use std::process::Command;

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

fn make_sine_i16(frames: usize, freq: f64, rate: f64) -> Vec<i16> {
    (0..frames)
        .map(|i| ((std::f64::consts::TAU * freq * i as f64 / rate).sin() * 22_000.0) as i16)
        .collect()
}

fn write_chunk(buf: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    buf.extend_from_slice(id);
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
    if body.len() % 2 == 1 {
        buf.push(0);
    }
}

fn write_list(buf: &mut Vec<u8>, list_type: &[u8; 4], body: &[u8]) {
    let mut inner = Vec::with_capacity(4 + body.len());
    inner.extend_from_slice(list_type);
    inner.extend_from_slice(body);
    write_chunk(buf, b"LIST", &inner);
}

/// Build a valid synthetic 2-preset SF2:
/// - Bank 0 Program 0: "Warm Piano" (440 Hz tone)
/// - Bank 0 Program 48: "Warm Strings" (523.25 Hz tone)
fn build_two_preset_sf2() -> Vec<u8> {
    let pcm0 = make_sine_i16(2400, 440.0, 24_000.0);
    let pcm1 = make_sine_i16(2400, 523.25, 24_000.0);
    let mut smpl_bytes = Vec::with_capacity((pcm0.len() + pcm1.len()) * 2);
    for s in pcm0.iter().chain(pcm1.iter()) {
        smpl_bytes.extend_from_slice(&s.to_le_bytes());
    }

    let mut sdta = Vec::new();
    write_chunk(&mut sdta, b"smpl", &smpl_bytes);

    let mut phdr = Vec::new();
    let mut p0 = [0u8; 38];
    p0[..10].copy_from_slice(b"Warm Piano");
    p0[20..22].copy_from_slice(&0u16.to_le_bytes()); // preset = 0
    p0[22..24].copy_from_slice(&0u16.to_le_bytes()); // bank = 0
    p0[24..26].copy_from_slice(&0u16.to_le_bytes()); // bag_ndx = 0
    phdr.extend_from_slice(&p0);

    let mut p1 = [0u8; 38];
    p1[..12].copy_from_slice(b"Warm Strings");
    p1[20..22].copy_from_slice(&48u16.to_le_bytes()); // preset = 48
    p1[22..24].copy_from_slice(&0u16.to_le_bytes()); // bank = 0
    p1[24..26].copy_from_slice(&1u16.to_le_bytes()); // bag_ndx = 1
    phdr.extend_from_slice(&p1);

    let mut eop = [0u8; 38];
    eop[..3].copy_from_slice(b"EOP");
    eop[24..26].copy_from_slice(&2u16.to_le_bytes());
    phdr.extend_from_slice(&eop);

    let mut pbag = Vec::new();
    for g in [0u16, 1, 2] {
        pbag.extend_from_slice(&g.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());
    }

    let mut pgen = Vec::new();
    pgen.extend_from_slice(&41u16.to_le_bytes()); // instrument = 0
    pgen.extend_from_slice(&0u16.to_le_bytes());
    pgen.extend_from_slice(&41u16.to_le_bytes()); // instrument = 1
    pgen.extend_from_slice(&1u16.to_le_bytes());

    let mut inst = Vec::new();
    let mut i0 = [0u8; 22];
    i0[..5].copy_from_slice(b"Piano");
    i0[20..22].copy_from_slice(&0u16.to_le_bytes());
    inst.extend_from_slice(&i0);

    let mut i1 = [0u8; 22];
    i1[..7].copy_from_slice(b"Strings");
    i1[20..22].copy_from_slice(&1u16.to_le_bytes());
    inst.extend_from_slice(&i1);

    let mut eoi = [0u8; 22];
    eoi[..3].copy_from_slice(b"EOI");
    eoi[20..22].copy_from_slice(&2u16.to_le_bytes());
    inst.extend_from_slice(&eoi);

    let mut ibag = Vec::new();
    for g in [0u16, 3, 6] {
        ibag.extend_from_slice(&g.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());
    }

    let mut igen = Vec::new();
    for sample_id in [0u16, 1] {
        igen.extend_from_slice(&43u16.to_le_bytes()); // keyRange 0..127
        igen.extend_from_slice(&(127u16 << 8).to_le_bytes());
        igen.extend_from_slice(&54u16.to_le_bytes()); // sampleModes = loop
        igen.extend_from_slice(&1u16.to_le_bytes());
        igen.extend_from_slice(&53u16.to_le_bytes()); // sampleID
        igen.extend_from_slice(&sample_id.to_le_bytes());
    }

    let mut shdr = Vec::new();
    let mut s0 = [0u8; 46];
    s0[..6].copy_from_slice(b"A4Tone");
    s0[20..24].copy_from_slice(&0u32.to_le_bytes());
    s0[24..28].copy_from_slice(&(pcm0.len() as u32).to_le_bytes());
    s0[28..32].copy_from_slice(&200u32.to_le_bytes());
    s0[32..36].copy_from_slice(&1800u32.to_le_bytes());
    s0[36..40].copy_from_slice(&24_000u32.to_le_bytes());
    s0[40] = 69;
    s0[44..46].copy_from_slice(&1u16.to_le_bytes());
    shdr.extend_from_slice(&s0);

    let mut s1 = [0u8; 46];
    s1[..6].copy_from_slice(b"C5Tone");
    let start1 = pcm0.len() as u32;
    let end1 = (pcm0.len() + pcm1.len()) as u32;
    s1[20..24].copy_from_slice(&start1.to_le_bytes());
    s1[24..28].copy_from_slice(&end1.to_le_bytes());
    s1[28..32].copy_from_slice(&(start1 + 200).to_le_bytes());
    s1[32..36].copy_from_slice(&(start1 + 1800).to_le_bytes());
    s1[36..40].copy_from_slice(&24_000u32.to_le_bytes());
    s1[40] = 72;
    s1[44..46].copy_from_slice(&1u16.to_le_bytes());
    shdr.extend_from_slice(&s1);

    let mut eos = [0u8; 46];
    eos[..3].copy_from_slice(b"EOS");
    shdr.extend_from_slice(&eos);

    let mut pdta = Vec::new();
    write_chunk(&mut pdta, b"phdr", &phdr);
    write_chunk(&mut pdta, b"pbag", &pbag);
    write_chunk(&mut pdta, b"pgen", &pgen);
    write_chunk(&mut pdta, b"inst", &inst);
    write_chunk(&mut pdta, b"ibag", &ibag);
    write_chunk(&mut pdta, b"igen", &igen);
    write_chunk(&mut pdta, b"shdr", &shdr);

    let mut body = Vec::new();
    body.extend_from_slice(b"sfbk");
    write_list(&mut body, b"sdta", &sdta);
    write_list(&mut body, b"pdta", &pdta);

    let mut riff = Vec::new();
    riff.extend_from_slice(b"RIFF");
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

#[test]
fn cli_import_soundfont_lists_presets_and_builds_inline_and_disk_media() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let sf2 = root.join("gm_mini.sf2");
    fs::write(&sf2, build_two_preset_sf2()).unwrap();

    // 1. --list-presets
    let list_out = run_maac(&[
        "--json",
        "import-soundfont",
        sf2.to_str().unwrap(),
        "--list-presets",
    ]);
    assert!(
        list_out.status.success(),
        "list-presets failed: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["ok"], true);
    let presets = list_json["soundfont_import"]["presets"].as_array().unwrap();
    assert_eq!(presets.len(), 2);
    assert_eq!(presets[0]["bank"], 0);
    assert_eq!(presets[0]["program"], 0);
    assert_eq!(presets[0]["name"], "Warm Piano");
    assert_eq!(presets[1]["program"], 48);
    assert_eq!(presets[1]["name"], "Warm Strings");

    // 2. Inline WAV import (program 48) -> build WAV -> audible audio.
    let proj_inline = root.join("proj_inline");
    fs::create_dir_all(&proj_inline).unwrap();
    let imp_out = run_maac(&[
        "--json",
        "import-soundfont",
        sf2.to_str().unwrap(),
        "-o",
        proj_inline.to_str().unwrap(),
        "--bank",
        "0",
        "--program",
        "48",
    ]);
    assert!(
        imp_out.status.success(),
        "inline import failed: {} / {}",
        String::from_utf8_lossy(&imp_out.stdout),
        String::from_utf8_lossy(&imp_out.stderr)
    );
    let imp_json: Value = serde_json::from_slice(&imp_out.stdout).unwrap();
    let summary = &imp_json["soundfont_import"]["summary"];
    assert_eq!(summary["disk_media"], false);
    assert_eq!(summary["instrument_name"], "warm_strings");
    let lib_rel = summary["library_rel_path"].as_str().unwrap();
    let lib_hash = summary["library_hash"].as_str().unwrap();
    assert!(proj_inline.join(lib_rel).exists());

    // Refuse overwrite without --force.
    let dup_out = run_maac(&[
        "--json",
        "import-soundfont",
        sf2.to_str().unwrap(),
        "-o",
        proj_inline.to_str().unwrap(),
        "--bank",
        "0",
        "--program",
        "48",
    ]);
    assert!(!dup_out.status.success());
    let dup_json: Value = serde_json::from_slice(&dup_out.stdout).unwrap();
    assert_eq!(dup_json["code"], "E_OUTPUT_EXISTS");

    // Succeed with --force.
    let force_out = run_maac(&[
        "--json",
        "import-soundfont",
        sf2.to_str().unwrap(),
        "-o",
        proj_inline.to_str().unwrap(),
        "--bank",
        "0",
        "--program",
        "48",
        "--force",
    ]);
    assert!(force_out.status.success());

    let song_path = proj_inline.join("main.maac");
    let wav_path = proj_inline.join("strings.wav");
    fs::write(
        &song_path,
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &inst:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             import lib {{ path = \"{lib_rel}\"; hash = \"{lib_hash}\"; }}\n\
             node inst {{ instrument = &lib.warm_strings; }}\n\
             pattern pat {{ length = 2q; note n1 {{ at = 0q; dur = 1q; pitch = C5; velocity = 8/10; }} }}\n\
             track t {{ target = &inst:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        ),
    )
    .unwrap();
    let build_out = run_maac(&[
        "build",
        song_path.to_str().unwrap(),
        "-o",
        wav_path.to_str().unwrap(),
        "--profile",
        "song",
    ]);
    assert!(
        build_out.status.success(),
        "inline SF2 build failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    let mut reader = WavReader::open(&wav_path).unwrap();
    let peak = reader
        .samples::<f32>()
        .map(|s| s.unwrap().abs())
        .fold(0.0_f32, f32::max);
    assert!(peak > 0.01, "expected audible SF2 WAV, got peak={peak}");

    // 3. Full-quality --disk-media import -> build --disk-media --format ogg -> decode OGG.
    let proj_dm = root.join("proj_dm");
    fs::create_dir_all(&proj_dm).unwrap();
    let dm_out = run_maac(&[
        "--json",
        "import-soundfont",
        sf2.to_str().unwrap(),
        "-o",
        proj_dm.to_str().unwrap(),
        "--bank",
        "0",
        "--program",
        "0",
        "--name",
        "hq_piano",
        "--disk-media",
    ]);
    assert!(
        dm_out.status.success(),
        "disk-media import failed: {} / {}",
        String::from_utf8_lossy(&dm_out.stdout),
        String::from_utf8_lossy(&dm_out.stderr)
    );
    let dm_json: Value = serde_json::from_slice(&dm_out.stdout).unwrap();
    let dm_sum = &dm_json["soundfont_import"]["summary"];
    assert_eq!(dm_sum["disk_media"], true);
    assert_eq!(dm_sum["instrument_name"], "hq_piano");
    let dm_rel = dm_sum["library_rel_path"].as_str().unwrap();
    let dm_hash = dm_sum["library_hash"].as_str().unwrap();

    let dm_song = proj_dm.join("main.maac");
    let dm_ogg = proj_dm.join("piano.ogg");
    fs::write(
        &dm_song,
        format!(
            "maac 1;\n\
             project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &inst:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             import lib {{ path = \"{dm_rel}\"; hash = \"{dm_hash}\"; }}\n\
             node inst {{ instrument = &lib.hq_piano; }}\n\
             pattern pat {{ length = 2q; note n1 {{ at = 0q; dur = 1q; pitch = A4; velocity = 8/10; }} }}\n\
             track t {{ target = &inst:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n"
        ),
    )
    .unwrap();
    let dm_build = run_maac(&[
        "build",
        "--disk-media",
        dm_song.to_str().unwrap(),
        "-o",
        dm_ogg.to_str().unwrap(),
        "--format",
        "ogg",
        "--profile",
        "song",
    ]);
    assert!(
        dm_build.status.success(),
        "disk-media build --format ogg failed: {}",
        String::from_utf8_lossy(&dm_build.stderr)
    );
    let ogg_bytes = fs::read(&dm_ogg).unwrap();
    let decoded = decode_ogg_to_pcm(&ogg_bytes).expect("decode disk-media ogg");
    assert_eq!(decoded.sample_rate, 48_000);
    let ogg_peak = decoded
        .pcm
        .iter()
        .flat_map(|ch| ch.iter().copied())
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    assert!(
        ogg_peak > 0.01,
        "expected audible disk-media SF2 OGG, got peak={ogg_peak}"
    );
}

#[test]
fn cli_import_soundfont_handles_sfz_and_rejects_list_presets_on_sfz() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let wav_path = root.join("bell.wav");
    {
        let mut writer = hound::WavWriter::create(
            &wav_path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 24_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for s in make_sine_i16(2400, 660.0, 24_000.0) {
            writer.write_sample(f32::from(s) / 32768.0).unwrap();
        }
        writer.finalize().unwrap();
    }
    let sfz_path = root.join("bell.sfz");
    fs::write(
        &sfz_path,
        "<global>\nampeg_attack=0.005\nampeg_release=0.25\n<region>\nsample=bell.wav\nlokey=48 hikey=84 pitch_keycenter=76\n",
    )
    .unwrap();

    // --list-presets on SFZ should fail cleanly with E_USAGE.
    let bad = run_maac(&[
        "--json",
        "import-soundfont",
        sfz_path.to_str().unwrap(),
        "--list-presets",
    ]);
    assert!(!bad.status.success());
    let bad_json: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_json["code"], "E_USAGE");

    // Normal SFZ import succeeds and produces a working human-readable MaaC snippet.
    let proj = root.join("sfz_proj");
    fs::create_dir_all(&proj).unwrap();
    let ok = run_maac(&[
        "import-soundfont",
        sfz_path.to_str().unwrap(),
        "-o",
        proj.to_str().unwrap(),
    ]);
    assert!(
        ok.status.success(),
        "sfz import failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(
        stdout.contains("imported/bell/bell.maac"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("import bell_lib {"), "stdout: {stdout}");
    assert!(proj.join("imported/bell/bell.maac").exists());
}
