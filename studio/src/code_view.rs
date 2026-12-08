//! Live `.maac` source line highlighting and pure-Rust unified line diffing
//! for GUI-edit previews and AI/external-editor collaboration.

pub use maac_workbench::code_view::{
    changed_new_lines, compute_line_diff, locate_object_lines, DiffLineKind, DiffSummary,
    SourceHighlight,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{apply_note_edit, NoteEdit};
    use crate::project::load_and_compile;
    use std::path::Path;

    #[test]
    fn locates_note_and_node_lines_in_ferry() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let src = &data.bundle.sources[&data.bundle.entry];

        let note_hl = locate_object_lines(src, &["melody_chorus".into(), "f3".into()])
            .expect("locate melody_chorus/f3");
        let line_text = src.lines().nth(note_hl.start_line - 1).unwrap();
        assert!(
            line_text.contains("note f3") && line_text.contains("B5"),
            "unexpected line {}: {line_text}",
            note_hl.start_line
        );

        let node_hl = locate_object_lines(src, &["hall".into()]).expect("locate node hall");
        let hall_line = src.lines().nth(node_hl.start_line - 1).unwrap();
        assert!(
            hall_line.contains("node hall"),
            "unexpected hall line {}: {hall_line}",
            node_hl.start_line
        );
    }

    #[test]
    fn computes_minimal_diff_after_note_edit() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let before = &data.bundle.sources[&data.bundle.entry];
        let (edited, _) = apply_note_edit(
            &data.bundle,
            &["melody_chorus".into(), "f3".into()],
            NoteEdit::SetPitchMidi(71),
            &data.limits,
            Some(&data.plan),
        )
        .expect("transpose f3 to B4");
        let after = &edited.bundle.sources[&edited.bundle.entry];

        let diff = compute_line_diff(before, after, 2);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
        assert_eq!(diff.hunks.len(), 1);
        assert!(diff.hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Removed && l.text.contains("pitch = B5")));
        assert!(diff.hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.text.contains("pitch = B4")));
    }
}
