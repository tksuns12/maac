//! Pure-Rust Standard MIDI File (`.mid`) import and export for MaaC Studio,
//! backed by the shared `maac_workbench::midi` implementation.

#[cfg(test)]
use maac::interchange::MidiExport;
use maac::interchange::{export_midi1_smf, AdapterPolicy};
#[cfg(test)]
use maac::PlanArtifact;
#[cfg(test)]
use maac_workbench::midi::encode_track_chunk;
pub use maac_workbench::midi::{
    export_smf_format1, midi_bytes_to_maac_source, MidiExportHit, MidiExportNote,
    MidiExportRequest, MidiExportSummary, MidiExportTrack,
};

use crate::project::ProjectData;

/// Export using MaaC core's official §25 MIDI 1.0 interchange adapter
/// (Format 0, 1ms SMPTE ticks, with certified `LossReport`).
#[cfg(test)]
pub fn export_project_to_interchange_smf(plan: &PlanArtifact) -> Result<MidiExport, String> {
    export_midi1_smf(plan, &AdapterPolicy::default()).map_err(|err| err.to_string())
}

/// Export a compiled Studio project to a DAW-friendly Format 1 multi-track SMF
/// (480 TPQ, tempo + time signature + named tracks + GM Channel 10 drums).
pub fn export_project_to_midi(project: &ProjectData) -> Result<MidiExportSummary, String> {
    let interchange_losses = export_midi1_smf(&project.plan, &AdapterPolicy::default())
        .map(|ex| ex.loss_report.losses.len())
        .unwrap_or(0);

    let bpm = (project.tempo_bpm as f64).clamp(20.0, 360.0);
    let meter_num = project.beats_per_bar_at(0).clamp(1, 16) as u8;
    let meter_den_exp: u8 = 2;

    let mut tempo_points: Vec<(f64, f64)> = Vec::new();
    if let Some(pts) = project
        .plan_json
        .as_deref()
        .and_then(|j| j.pointer("/tempo/points"))
        .and_then(|v| v.as_array())
    {
        for pt in pts {
            let q = pt.get("at_q").and_then(parse_json_f64).unwrap_or(0.0);
            let pt_bpm = pt.get("bpm").and_then(parse_json_f64).unwrap_or(bpm);
            if pt_bpm > 1.0 {
                tempo_points.push((q.max(0.0), pt_bpm));
            }
        }
    }

    let mut tracks = Vec::new();
    for (tidx, track) in project.tracks.iter().enumerate() {
        let notes: Vec<MidiExportNote> = project
            .notes
            .iter()
            .filter(|n| n.track_idx == tidx)
            .map(|note| {
                let on_q = project.frame_to_score_q(note.on_frame).max(0.0);
                let off_q = project.frame_to_score_q(note.off_frame).max(on_q + 0.05);
                MidiExportNote {
                    start_q: on_q,
                    end_q: off_q,
                    midi_pitch: (note.midi_pitch.round() as i32).clamp(0, 127) as u8,
                    velocity: note.velocity,
                }
            })
            .collect();
        let hits: Vec<MidiExportHit> = project
            .hits
            .iter()
            .filter(|h| h.track_idx == tidx)
            .map(|hit| MidiExportHit {
                start_q: project.frame_to_score_q(hit.on_frame).max(0.0),
                key: hit.key.clone(),
                velocity: hit.velocity,
            })
            .collect();
        if notes.is_empty() && hits.is_empty() {
            continue;
        }
        tracks.push(MidiExportTrack {
            name: track.name.clone(),
            channel: None,
            notes,
            keyswitches: Vec::new(),
            hits,
            controls: Vec::new(),
        });
    }

    export_smf_format1(&MidiExportRequest {
        title: project.title.clone(),
        initial_bpm: bpm,
        tempo_points,
        meter_num,
        meter_den_exp,
        tracks,
        interchange_losses,
    })
}

fn parse_json_f64(v: &serde_json::Value) -> Option<f64> {
    if let Some(f) = v.as_f64() {
        return Some(f);
    }
    if let Some(s) = v.as_str() {
        if let Some((num, den)) = s.split_once('/') {
            let n: f64 = num.trim().parse().ok()?;
            let d: f64 = den.trim().parse().ok()?;
            if d.abs() > 1e-12 {
                return Some(n / d);
            }
        }
        return s.trim().parse::<f64>().ok();
    }
    if let Some(obj) = v.as_object() {
        if let (Some(n), Some(d)) = (
            obj.get("n").and_then(|x| x.as_str()),
            obj.get("d").and_then(|x| x.as_str()),
        ) {
            let n: f64 = n.parse().ok()?;
            let d: f64 = d.parse().ok()?;
            if d.abs() > 1e-12 {
                return Some(n / d);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;
    use maac::bundle::SourceBundle;
    use maac::compiler::compile_bundle_artifact_with_limits;
    use maac::plan::PlanLimits;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn compile_generated_maac(src: &str) -> PlanArtifact {
        let mut sources = BTreeMap::new();
        sources.insert("imported.maac".into(), src.to_owned());
        let bundle = SourceBundle {
            entry: "imported.maac".into(),
            sources,
            assets: BTreeMap::new(),
        };
        compile_bundle_artifact_with_limits(&bundle, &PlanLimits::default())
            .expect("generated .maac from MIDI must compile cleanly")
    }

    #[test]
    fn round_trips_hello_via_format1_and_interchange_smf() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello.maac");

        // 1. Export DAW-friendly Format 1 multi-track PPQ MIDI
        let f1 = export_project_to_midi(&proj).expect("export Format 1 MIDI");
        assert!(f1.bytes.starts_with(b"MThd"));
        assert_eq!(f1.track_count, 2, "hello has piano + drums");
        assert!(f1.note_count > 0 && f1.hit_count > 0);

        let reimported =
            midi_bytes_to_maac_source(&f1.bytes, "Hello From MIDI").expect("import Format 1 MIDI");
        assert_eq!(reimported.track_count, 2);
        assert_eq!(reimported.note_count, f1.note_count + f1.hit_count);
        assert!((reimported.bpm - 84.0).abs() < 0.5);
        assert!(reimported.source.contains("studio.drums"));
        assert!(reimported.source.contains("studio.piano"));
        let plan_f1 = compile_generated_maac(&reimported.source);
        assert!(plan_f1.output().total_frames > 0);

        // 2. Also verify importing MaaC core's official §25 Format 0 SMPTE 1ms export
        let official =
            export_project_to_interchange_smf(&proj.plan).expect("export official §25 SMF");
        assert!(official.bytes.starts_with(b"MThd"));
        let reimported_f0 = midi_bytes_to_maac_source(&official.bytes, "Hello Official SMF")
            .expect("import Format 0 SMPTE SMF");
        assert!(reimported_f0.note_count >= f1.note_count);
        let plan_f0 = compile_generated_maac(&reimported_f0.source);
        assert!(plan_f0.output().total_frames > 0);
    }

    #[test]
    fn imports_synthetic_multitrack_smf_with_triplets_meter_and_gm_programs() {
        let conductor = encode_track_chunk(vec![
            (0, 0, vec![0xFF, 0x58, 0x04, 3, 2, 24, 8]),      // 3/4
            (0, 1, vec![0xFF, 0x51, 0x03, 0x09, 0x89, 0x68]), // 625000 us = 96 BPM
        ]);
        let strings_trk = encode_track_chunk(vec![
            (0, 0, vec![0xC0, 48]),       // GM Strings
            (0, 1, vec![0x90, 67, 100]),  // G4 @ 0
            (160, 1, vec![0x80, 67, 0]),  // 1/3q triplet
            (160, 2, vec![0x90, 69, 96]), // A4 @ 1/3q
            (320, 1, vec![0x80, 69, 0]),
            (320, 2, vec![0x90, 71, 104]), // B4 @ 2/3q
            (480, 1, vec![0x80, 71, 0]),
        ]);
        let guitar_trk = encode_track_chunk(vec![
            (0, 0, vec![0xC1, 24]), // GM Nylon Guitar
            (0, 1, vec![0x91, 55, 90]),
            (1440, 1, vec![0x81, 55, 0]), // full 3/4 bar
        ]);
        let drums_trk = encode_track_chunk(vec![
            (0, 1, vec![0x99, 36, 110]), // kick
            (120, 1, vec![0x89, 36, 0]),
            (480, 1, vec![0x99, 42, 80]), // hat
            (600, 1, vec![0x89, 42, 0]),
            (960, 1, vec![0x99, 38, 100]), // snare
            (1080, 1, vec![0x89, 38, 0]),
        ]);

        let mut smf = Vec::new();
        smf.extend_from_slice(b"MThd");
        smf.extend_from_slice(&6u32.to_be_bytes());
        smf.extend_from_slice(&1u16.to_be_bytes());
        smf.extend_from_slice(&4u16.to_be_bytes());
        smf.extend_from_slice(&480u16.to_be_bytes());
        smf.extend_from_slice(&conductor);
        smf.extend_from_slice(&strings_trk);
        smf.extend_from_slice(&guitar_trk);
        smf.extend_from_slice(&drums_trk);

        let res = midi_bytes_to_maac_source(&smf, "Waltz Study").expect("import synthetic SMF");
        assert_eq!(res.track_count, 3);
        assert_eq!(res.note_count, 7);
        assert_eq!(res.meter, (3, 4));
        assert!((res.bpm - 96.0).abs() < 0.2);
        assert!(res.source.contains("std/orchestra/1.0.0"));
        assert!(res.source.contains("std/acoustic/1.0.0"));
        assert!(res.source.contains("std/studio/1.2.0"));
        assert!(
            res.source.contains("1/3q"),
            "triplet timing must be preserved"
        );
        let plan = compile_generated_maac(&res.source);
        assert!(plan.output().total_frames > 0);
    }
}
