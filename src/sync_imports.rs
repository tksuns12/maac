//! Recompute and update SHA-256 `hash` pins for local `import` and asset
//! declarations across one or more `.maac` files or a project directory.
//!
//! Files are processed in bottom-up topological order so transitive library
//! chains (`song.maac` -> `shared/theme.maac` -> `shared/chords.maac` or audio
//! assets) converge in a single pass. Only the exact UTF-8 byte spans of
//! authored `hash = "..."` string literals are replaced, preserving all
//! comments, whitespace, line endings, and formatting byte-for-byte.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use cap_std::ambient_authority;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::bundle::{
    discover_document_references, locate, lower_hex, sha256_digest, Declared, ImportReference,
};
use crate::bundle_fs::{
    logical_path_under_root, open_contained_file, read_bounded_source, resolve_contained_disk_path,
    ProjectRoot,
};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Diagnostics, Span};
use crate::disk_media::MAX_DISK_MEDIA_TOTAL_BYTES;
use crate::export;

/// Upper bound on `.maac` files scanned in one `sync-imports` invocation.
pub const MAX_SYNC_SOURCES: usize = 512;

/// One local dependency pin whose authored `hash` differed from the target's
/// current canonical SHA-256 digest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PinUpdate {
    /// Logical project-relative POSIX path of the `.maac` file declaring the pin.
    pub file: String,
    /// Declaration kind (`import`, `sample`, `wavetable`, or `asset`).
    pub kind: String,
    /// Authored declaration identifier.
    pub alias: String,
    /// Normalized project-relative POSIX path of the pinned target file.
    pub target: String,
    /// Previously authored `hash` value (may be empty or stale).
    pub old_hash: String,
    /// Recomputed canonical `sha256:<hex>` digest.
    pub new_hash: String,
}

/// Result of syncing or checking local import and asset hashes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SyncImportsReport {
    pub project_root: String,
    pub check_only: bool,
    pub files_scanned: usize,
    pub files_updated: usize,
    pub pins_checked: usize,
    pub pins_updated: usize,
    pub updates: Vec<PinUpdate>,
}

/// Options controlling [`sync_imports`].
#[derive(Clone, Debug, Default)]
pub struct SyncImportsOptions<'a> {
    /// Explicit root used to resolve project-relative imports and assets.
    pub project_root: Option<&'a Path>,
    /// When `true`, compute stale pins without modifying any file on disk.
    pub check_only: bool,
}

#[derive(Clone)]
struct LocalPin {
    kind: String,
    alias: String,
    target: String,
    old_hash: String,
    hash_span: Span,
    declared: Option<Declared>,
}

struct LoadedSource {
    source: String,
    imports: Vec<LocalPin>,
    assets: Vec<LocalPin>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VisitState {
    Visiting,
    Visited,
}

/// Recompute local `import` and asset SHA-256 pins across `inputs`.
///
/// Each entry in `inputs` may be a `.maac` file or a directory (walked
/// recursively for `*.maac` files, skipping hidden directories, `target`,
/// `node_modules`, and symlinked directories). When `inputs` is empty, the
/// current working directory (`.`) is scanned.
///
/// All updates are computed and re-parsed in memory before any file is written.
/// On error—or when `options.check_only` is `true`—zero files are modified.
pub fn sync_imports(
    inputs: &[PathBuf],
    options: SyncImportsOptions<'_>,
) -> Result<SyncImportsReport, Diagnostics> {
    let default_inputs = [PathBuf::from(".")];
    let raw_inputs = if inputs.is_empty() {
        &default_inputs[..]
    } else {
        inputs
    };

    let mut resolved_inputs = Vec::with_capacity(raw_inputs.len());
    for raw in raw_inputs {
        let canonical = fs::canonicalize(raw).map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot resolve input `{}`: {failure}", raw.display()),
            )
        })?;
        resolved_inputs.push((raw.clone(), canonical));
    }

    let root_path = match options.project_root {
        Some(root) => root.to_path_buf(),
        None => infer_project_root(&resolved_inputs)?,
    };
    let root = ProjectRoot::open(&root_path, ambient_authority())?;

    let mut seed_files = BTreeSet::new();
    for (original, canonical) in &resolved_inputs {
        if !canonical.starts_with(root.canonical_path()) {
            return Err(one_error(
                DiagnosticCode::Reference,
                format!(
                    "input `{}` resolves outside project root `{}`",
                    original.display(),
                    root.canonical_path().display()
                ),
            ));
        }
        let metadata = fs::metadata(canonical).map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot inspect `{}`: {failure}", original.display()),
            )
        })?;
        if metadata.is_dir() {
            collect_maac_files(root.canonical_path(), canonical, &mut seed_files)?;
        } else if metadata.is_file() {
            let logical = logical_path_under_root(root.canonical_path(), original, canonical)?;
            seed_files.insert(logical);
        } else {
            return Err(one_error(
                DiagnosticCode::Reference,
                format!(
                    "input `{}` is not a regular file or directory",
                    original.display()
                ),
            ));
        }
    }

    if seed_files.is_empty() {
        let first = raw_inputs
            .first()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| ".".to_owned());
        return Err(one_error(
            DiagnosticCode::Reference,
            format!("no `.maac` files found under `{first}`"),
        ));
    }

    // Load seed files plus their full transitive local import closure.
    let mut loaded: BTreeMap<String, LoadedSource> = BTreeMap::new();
    let mut queue: VecDeque<(String, Option<Declared>)> = seed_files
        .iter()
        .cloned()
        .map(|path| (path, None))
        .collect();
    let mut queued: BTreeSet<String> = seed_files;

    while let Some((logical_path, imported_from)) = queue.pop_front() {
        if loaded.len() >= MAX_SYNC_SOURCES {
            return Err(one_error(
                DiagnosticCode::ResourceLimit,
                format!("sync-imports exceeds limit of {MAX_SYNC_SOURCES} `.maac` files"),
            ));
        }
        let file = open_contained_file(&root, &logical_path, "source", DiagnosticCode::Reference)
            .map_err(|failure| locate(imported_from.as_ref(), failure))?;
        let bytes = read_bounded_source(file, &logical_path)
            .map_err(|failure| locate(imported_from.as_ref(), failure))?;
        let source = String::from_utf8(bytes).map_err(|invalid| {
            one_error(
                DiagnosticCode::Syntax,
                format!(
                    "source `{logical_path}` is not UTF-8 at byte {}",
                    invalid.utf8_error().valid_up_to()
                ),
            )
        })?;
        let document = crate::syntax::parse(&source).map_err(|diagnostics| {
            contextualize(diagnostics, &format!("source `{logical_path}`"))
        })?;
        let references = discover_document_references(&logical_path, &document, false)?;

        let mut local_imports = Vec::new();
        for import in references.imports {
            let ImportReference::Local(reference) = import else {
                continue;
            };
            let target = reference
                .target_path(&logical_path)
                .map_err(|failure| locate(reference.declared.as_ref(), failure))?;
            let hash_span = reference
                .declared
                .as_ref()
                .map(Declared::hash_span)
                .ok_or_else(|| {
                    one_error(
                        DiagnosticCode::Reference,
                        format!(
                            "import `{}` in `{logical_path}` is missing a hash span",
                            reference.alias
                        ),
                    )
                })?;
            if queued.insert(target.clone()) {
                if queued.len() > MAX_SYNC_SOURCES {
                    return Err(one_error(
                        DiagnosticCode::ResourceLimit,
                        format!("sync-imports exceeds limit of {MAX_SYNC_SOURCES} `.maac` files"),
                    ));
                }
                queue.push_back((target.clone(), reference.declared.clone()));
            }
            local_imports.push(LocalPin {
                kind: "import".to_owned(),
                alias: reference.alias,
                target,
                old_hash: reference.hash,
                hash_span,
                declared: reference.declared,
            });
        }

        let mut local_assets = Vec::new();
        for asset in references.assets {
            let target = asset
                .target_path(&logical_path)
                .map_err(|failure| locate(asset.declared.as_ref(), failure))?;
            let hash_span = asset
                .declared
                .as_ref()
                .map(Declared::hash_span)
                .ok_or_else(|| {
                    one_error(
                        DiagnosticCode::Asset,
                        format!(
                            "asset `{}` in `{logical_path}` is missing a hash span",
                            asset.alias
                        ),
                    )
                })?;
            let (kind, alias) = match asset.alias.split_once(':') {
                Some((kind, id)) => (kind.to_owned(), id.to_owned()),
                None => ("asset".to_owned(), asset.alias.clone()),
            };
            local_assets.push(LocalPin {
                kind,
                alias,
                target,
                old_hash: asset.hash,
                hash_span,
                declared: asset.declared,
            });
        }

        loaded.insert(
            logical_path,
            LoadedSource {
                source,
                imports: local_imports,
                assets: local_assets,
            },
        );
    }

    // Order files bottom-up (dependencies before dependents) and reject cycles.
    let topo_order = topological_post_order(&loaded)?;

    let mut effective_source_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut cached_asset_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut pending_writes: Vec<PendingWrite<'_>> = Vec::new();
    let mut all_updates: Vec<PinUpdate> = Vec::new();
    let mut pins_checked = 0usize;

    for logical_path in &topo_order {
        let entry = &loaded[logical_path];
        let mut file_edits: Vec<(Span, PinUpdate)> = Vec::new();

        for pin in &entry.imports {
            pins_checked += 1;
            let actual = effective_source_hashes
                .get(&pin.target)
                .ok_or_else(|| {
                    one_error(
                        DiagnosticCode::Reference,
                        format!(
                            "import `{}` in `{logical_path}` refers to unresolved source `{}`",
                            pin.alias, pin.target
                        ),
                    )
                })?
                .clone();
            if actual != pin.old_hash {
                file_edits.push((
                    pin.hash_span,
                    PinUpdate {
                        file: logical_path.clone(),
                        kind: pin.kind.clone(),
                        alias: pin.alias.clone(),
                        target: pin.target.clone(),
                        old_hash: pin.old_hash.clone(),
                        new_hash: actual,
                    },
                ));
            }
        }

        for pin in &entry.assets {
            pins_checked += 1;
            let actual = if let Some(cached) = cached_asset_hashes.get(&pin.target) {
                cached.clone()
            } else {
                let file = open_contained_file(&root, &pin.target, "asset", DiagnosticCode::Asset)
                    .map_err(|failure| locate(pin.declared.as_ref(), failure))?;
                let digest = hash_stream_bounded(file, &pin.target)
                    .map_err(|failure| locate(pin.declared.as_ref(), failure))?;
                cached_asset_hashes.insert(pin.target.clone(), digest.clone());
                digest
            };
            if actual != pin.old_hash {
                file_edits.push((
                    pin.hash_span,
                    PinUpdate {
                        file: logical_path.clone(),
                        kind: pin.kind.clone(),
                        alias: pin.alias.clone(),
                        target: pin.target.clone(),
                        old_hash: pin.old_hash.clone(),
                        new_hash: actual,
                    },
                ));
            }
        }

        if file_edits.is_empty() {
            effective_source_hashes
                .insert(logical_path.clone(), sha256_digest(entry.source.as_bytes()));
            continue;
        }

        // Report edits in source order while applying replacements back-to-front.
        file_edits.sort_by_key(|(span, _)| (span.start, span.end));
        let (updated_source, deduped_updates) =
            apply_hash_span_edits(logical_path, &entry.source, &file_edits)?;

        // Sanity-check that the patched file still parses cleanly before publishing.
        crate::syntax::parse(&updated_source).map_err(|diagnostics| {
            contextualize(
                diagnostics,
                &format!("patched source `{logical_path}` failed to parse"),
            )
        })?;

        let disk_path =
            resolve_contained_disk_path(&root, logical_path, "source", DiagnosticCode::Reference)?;
        effective_source_hashes.insert(
            logical_path.clone(),
            sha256_digest(updated_source.as_bytes()),
        );
        pending_writes.push(PendingWrite {
            disk_path,
            original: entry.source.as_bytes(),
            updated: updated_source,
        });
        all_updates.extend(deduped_updates);
    }

    let files_updated = pending_writes.len();
    if !options.check_only {
        commit_pending_writes_with(&pending_writes, |disk_path, bytes| {
            export::atomic_write(disk_path, bytes, true).map_err(|failure| failure.to_string())
        })?;
    }

    Ok(SyncImportsReport {
        project_root: root.canonical_path().display().to_string(),
        check_only: options.check_only,
        files_scanned: loaded.len(),
        files_updated,
        pins_checked,
        pins_updated: all_updates.len(),
        updates: all_updates,
    })
}

struct PendingWrite<'a> {
    disk_path: PathBuf,
    original: &'a [u8],
    updated: String,
}

fn commit_pending_writes_with<F>(
    writes: &[PendingWrite<'_>],
    mut write_file: F,
) -> Result<(), Diagnostics>
where
    F: FnMut(&Path, &[u8]) -> Result<(), String>,
{
    let mut written: Vec<usize> = Vec::with_capacity(writes.len());
    for (idx, pending) in writes.iter().enumerate() {
        if let Err(failure) = write_file(&pending.disk_path, pending.updated.as_bytes()) {
            let mut rollback_failures = Vec::new();
            for &prev_idx in written.iter().rev() {
                let prev = &writes[prev_idx];
                if let Err(rb_err) = write_file(&prev.disk_path, prev.original) {
                    rollback_failures.push(format!("`{}` ({rb_err})", prev.disk_path.display()));
                }
            }
            let message = if rollback_failures.is_empty() {
                if written.is_empty() {
                    format!("cannot write `{}`: {failure}", pending.disk_path.display())
                } else {
                    format!(
                        "cannot write `{}`: {failure} (rolled back {} previously updated file{})",
                        pending.disk_path.display(),
                        written.len(),
                        if written.len() == 1 { "" } else { "s" }
                    )
                }
            } else {
                format!(
                    "cannot write `{}`: {failure} (rollback failed for {})",
                    pending.disk_path.display(),
                    rollback_failures.join(", ")
                )
            };
            return Err(one_error(DiagnosticCode::Reference, message));
        }
        written.push(idx);
    }
    Ok(())
}

fn infer_project_root(inputs: &[(PathBuf, PathBuf)]) -> Result<PathBuf, Diagnostics> {
    let mut anchors = Vec::with_capacity(inputs.len());
    for (original, canonical) in inputs {
        let metadata = fs::metadata(canonical).map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot inspect `{}`: {failure}", original.display()),
            )
        })?;
        let anchor = if metadata.is_dir() {
            canonical.clone()
        } else {
            canonical
                .parent()
                .ok_or_else(|| {
                    one_error(
                        DiagnosticCode::Reference,
                        format!("input `{}` has no parent directory", original.display()),
                    )
                })?
                .to_path_buf()
        };
        anchors.push(anchor);
    }

    common_project_root(&anchors)
}

fn common_project_root(anchors: &[PathBuf]) -> Result<PathBuf, Diagnostics> {
    let Some(first) = anchors.first() else {
        return Err(one_error(
            DiagnosticCode::Reference,
            "inputs do not share a common project root; pass `--project-root` explicitly",
        ));
    };
    let mut common = first.clone();
    for anchor in &anchors[1..] {
        while !anchor.starts_with(&common) {
            if !common.pop() {
                return Err(one_error(
                    DiagnosticCode::Reference,
                    "inputs do not share a common project root; pass `--project-root` explicitly",
                ));
            }
        }
    }
    if common.parent().is_none() {
        return Err(one_error(
            DiagnosticCode::Reference,
            "inputs do not share a common project root (inferred filesystem root); pass `--project-root` explicitly",
        ));
    }
    Ok(common)
}

fn collect_maac_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), Diagnostics> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
        .map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot read directory `{}`: {failure}", dir.display()),
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot read entry in `{}`: {failure}", dir.display()),
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let file_type = entry.file_type().map_err(|failure| {
            one_error(
                DiagnosticCode::Reference,
                format!("cannot inspect `{}`: {failure}", entry.path().display()),
            )
        })?;

        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            collect_maac_files(root, &entry.path(), out)?;
        } else if file_type.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("maac"))
        {
            if out.len() >= MAX_SYNC_SOURCES {
                return Err(one_error(
                    DiagnosticCode::ResourceLimit,
                    format!("sync-imports exceeds limit of {MAX_SYNC_SOURCES} `.maac` files"),
                ));
            }
            let path = entry.path();
            let canonical = fs::canonicalize(&path).map_err(|failure| {
                one_error(
                    DiagnosticCode::Reference,
                    format!("cannot resolve `{}`: {failure}", path.display()),
                )
            })?;
            let logical = logical_path_under_root(root, &path, &canonical)?;
            out.insert(logical);
        }
    }
    Ok(())
}

fn topological_post_order(
    loaded: &BTreeMap<String, LoadedSource>,
) -> Result<Vec<String>, Diagnostics> {
    let mut states: BTreeMap<String, VisitState> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::with_capacity(loaded.len());

    fn visit(
        node: &str,
        loaded: &BTreeMap<String, LoadedSource>,
        states: &mut BTreeMap<String, VisitState>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), Diagnostics> {
        if let Some(state) = states.get(node) {
            return match state {
                VisitState::Visited => Ok(()),
                VisitState::Visiting => {
                    let start = stack.iter().position(|item| item == node).unwrap_or(0);
                    let mut chain: Vec<&str> = stack[start..].iter().map(String::as_str).collect();
                    chain.push(node);
                    Err(one_error(
                        DiagnosticCode::Reference,
                        format!("import cycle detected: {}", chain.join(" -> ")),
                    ))
                }
            };
        }

        states.insert(node.to_owned(), VisitState::Visiting);
        stack.push(node.to_owned());

        if let Some(source) = loaded.get(node) {
            let mut deps: BTreeSet<&str> = BTreeSet::new();
            for pin in &source.imports {
                deps.insert(pin.target.as_str());
            }
            for dep in deps {
                visit(dep, loaded, states, stack, order)?;
            }
        }

        stack.pop();
        states.insert(node.to_owned(), VisitState::Visited);
        order.push(node.to_owned());
        Ok(())
    }

    for node in loaded.keys() {
        visit(node, loaded, &mut states, &mut stack, &mut order)?;
    }

    Ok(order)
}

fn apply_hash_span_edits(
    logical_path: &str,
    source: &str,
    edits_sorted_asc: &[(Span, PinUpdate)],
) -> Result<(String, Vec<PinUpdate>), Diagnostics> {
    let mut deduped: Vec<(Span, PinUpdate)> = Vec::with_capacity(edits_sorted_asc.len());
    for (span, update) in edits_sorted_asc {
        if let Some((prev_span, prev_update)) = deduped.last() {
            if *prev_span == *span {
                if prev_update.new_hash == update.new_hash {
                    continue;
                }
                return Err(one_error(
                    DiagnosticCode::Reference,
                    format!(
                        "conflicting hash pin replacements at bytes {}..{} in `{logical_path}`",
                        span.start, span.end
                    ),
                ));
            }
            if span.start < prev_span.end {
                return Err(one_error(
                    DiagnosticCode::Reference,
                    format!(
                        "overlapping hash pin spans in `{logical_path}` ({}..{} vs {}..{})",
                        prev_span.start, prev_span.end, span.start, span.end
                    ),
                ));
            }
        }
        if span.start >= span.end
            || span.end > source.len()
            || !source.is_char_boundary(span.start)
            || !source.is_char_boundary(span.end)
        {
            return Err(one_error(
                DiagnosticCode::Reference,
                format!(
                    "invalid hash span {}..{} in `{logical_path}`",
                    span.start, span.end
                ),
            ));
        }
        let slice = &source[span.start..span.end];
        if !(slice.len() >= 2 && slice.starts_with('"') && slice.ends_with('"')) {
            return Err(one_error(
                DiagnosticCode::Reference,
                format!(
                    "expected quoted string literal for `hash` in `{logical_path}`, found `{slice}`"
                ),
            ));
        }
        deduped.push((*span, update.clone()));
    }

    let mut updated = source.to_owned();
    for (span, update) in deduped.iter().rev() {
        updated.replace_range(span.start..span.end, &format!("\"{}\"", update.new_hash));
    }

    let updates = deduped.into_iter().map(|(_, update)| update).collect();
    Ok((updated, updates))
}

fn hash_stream_bounded(mut file: File, logical_path: &str) -> Result<String, Diagnostics> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|failure| {
            one_error(
                DiagnosticCode::Asset,
                format!("cannot read asset `{logical_path}`: {failure}"),
            )
        })?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_DISK_MEDIA_TOTAL_BYTES {
            return Err(one_error(
                DiagnosticCode::ResourceLimit,
                format!("asset `{logical_path}` exceeds {MAX_DISK_MEDIA_TOTAL_BYTES} bytes"),
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("sha256:{}", lower_hex(&hasher.finalize())))
}

fn one_error(code: DiagnosticCode, message: impl Into<String>) -> Diagnostics {
    let mut diagnostics = Diagnostics::new();
    diagnostics.push(Diagnostic::error(code, message, None));
    diagnostics
}

fn contextualize(diagnostics: Diagnostics, context: &str) -> Diagnostics {
    let mut result = Diagnostics::new();
    for mut diagnostic in diagnostics {
        diagnostic.message = format!("{context}: {}", diagnostic.message);
        result.push(diagnostic);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn common_project_root_rejects_filesystem_root() {
        let err = common_project_root(&[PathBuf::from("/tmp/a"), PathBuf::from("/var/b")])
            .expect_err("unrelated top-level directories must not infer `/`");
        let first = err.first().expect("diagnostic");
        assert_eq!(first.code, DiagnosticCode::Reference);
        assert!(
            first.message.contains("--project-root"),
            "unexpected message: {}",
            first.message
        );

        let err_single = common_project_root(&[PathBuf::from("/")])
            .expect_err("bare filesystem root `/` must be rejected");
        assert_eq!(err_single.first().unwrap().code, DiagnosticCode::Reference);
        assert!(err_single
            .first()
            .unwrap()
            .message
            .contains("--project-root"));

        let ok = common_project_root(&[
            PathBuf::from("/tmp/project/songs/a"),
            PathBuf::from("/tmp/project/shared"),
        ])
        .expect("shared subdirectory root should succeed");
        assert_eq!(ok, PathBuf::from("/tmp/project"));
    }

    #[test]
    fn commit_pending_writes_rolls_back_previous_files_on_mid_loop_failure() {
        let dir = tempdir().unwrap();
        let a_path = dir.path().join("a.maac");
        let b_path = dir.path().join("b.maac");
        fs::write(&a_path, "original-a").unwrap();
        fs::write(&b_path, "original-b").unwrap();

        let pending = vec![
            PendingWrite {
                disk_path: a_path.clone(),
                original: b"original-a",
                updated: "updated-a".to_owned(),
            },
            PendingWrite {
                disk_path: b_path.clone(),
                original: b"original-b",
                updated: "updated-b".to_owned(),
            },
        ];

        let err = commit_pending_writes_with(&pending, |path, bytes| {
            if path == b_path {
                return Err("simulated write error".to_owned());
            }
            export::atomic_write(path, bytes, true).map_err(|e| e.to_string())
        })
        .expect_err("second write failure must return error");
        let first = err.first().expect("diagnostic");
        assert_eq!(first.code, DiagnosticCode::Reference);
        assert!(
            first
                .message
                .contains("rolled back 1 previously updated file"),
            "unexpected rollback error: {}",
            first.message
        );
        assert_eq!(
            fs::read_to_string(&a_path).unwrap(),
            "original-a",
            "first written file must be rolled back to original contents"
        );
        assert_eq!(fs::read_to_string(&b_path).unwrap(), "original-b");
    }
}
