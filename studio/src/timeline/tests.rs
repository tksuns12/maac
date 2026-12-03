use super::*;

#[test]
fn scale_guide_identifies_and_snaps_notes_cleanly() {
    let c_maj = ScaleGuide {
        root: 0,
        kind: ScaleKind::Major,
    };
    assert!(c_maj.contains_midi(60)); // C4
    assert!(c_maj.is_tonic(60));
    assert!(!c_maj.contains_midi(61)); // C#4
    assert_eq!(c_maj.snap_midi(61), 62); // snaps to D4
    assert_eq!(c_maj.snap_midi(64), 64); // E4 unchanged

    let a_min = ScaleGuide {
        root: 9,
        kind: ScaleKind::Minor,
    };
    assert!(a_min.contains_midi(69)); // A4
    assert!(a_min.contains_midi(72)); // C5
    assert!(!a_min.contains_midi(70)); // Bb4
    assert_eq!(a_min.snap_midi(70), 71); // B4
}
