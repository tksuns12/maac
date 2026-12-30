//! Pure-Rust SFZ (`.sfz`) sample instrument parser.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use hound::SampleFormat;

use super::{sanitize_maac_ident, ImportedInstrument, ImportedSample, ImportedZone};

const MAX_SFZ_INCLUDE_DEPTH: usize = 8;
/// Cap total expanded SFZ text size (4 MiB) to prevent billion-laughs `#include` OOM.
const MAX_SFZ_EXPANDED_BYTES: usize = 4 * 1024 * 1024;
/// Cap total `#include` directive expansions to guard against empty-file expansion bombs.
const MAX_SFZ_INCLUDE_COUNT: usize = 16_384;

#[derive(Clone, Default)]
struct SfzState {
    default_path: String,
    opcodes: BTreeMap<String, String>,
}

fn parse_key_token(tok: &str) -> Option<u8> {
    let t = tok.trim();
    if let Ok(n) = t.parse::<u8>() {
        return (n <= 127).then_some(n);
    }
    let bytes = t.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let base: i32 = match bytes[0].to_ascii_uppercase() {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return None,
    };
    let mut idx = 1usize;
    let mut acc = 0i32;
    if idx < bytes.len() {
        match bytes[idx] {
            b'#' => {
                acc = 1;
                idx += 1;
            }
            b'b' | b'B' => {
                acc = -1;
                idx += 1;
            }
            _ => {}
        }
    }
    let octave: i32 = t[idx..].parse().ok()?;
    let midi = (octave + 1) * 12 + base + acc;
    (0..=127).contains(&midi).then_some(midi as u8)
}

fn load_wav_f32(path: &Path) -> Result<(u32, u8, Vec<f32>), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|err| format!("failed to open WAV {}: {err}", path.display()))?;
    let spec = reader.spec();
    let ch = spec.channels;
    if ch != 1 && ch != 2 {
        return Err(format!(
            "WAV {} has {} channels (only mono/stereo supported)",
            path.display(),
            ch
        ));
    }
    if spec.sample_rate == 0 {
        return Err(format!("WAV {} has zero sample rate", path.display()));
    }
    let samples: Vec<f32> = match spec.sample_format {
        SampleFormat::Float => {
            if spec.bits_per_sample != 32 {
                return Err(format!(
                    "WAV {} has unsupported float bit depth {} (expected 32)",
                    path.display(),
                    spec.bits_per_sample
                ));
            }
            let mut out = Vec::new();
            for r in reader.samples::<f32>() {
                let v = r.map_err(|e| format!("WAV decode error: {e}"))?;
                if !v.is_finite() {
                    return Err(format!(
                        "WAV {} contains non-finite sample value",
                        path.display()
                    ));
                }
                out.push(v);
            }
            out
        }
        SampleFormat::Int => {
            if !(1..=32).contains(&spec.bits_per_sample) {
                return Err(format!(
                    "WAV {} has unsupported integer bit depth {} (expected 1..=32)",
                    path.display(),
                    spec.bits_per_sample
                ));
            }
            let scale = (1_i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|r| r.map(|v| v as f32 / scale))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("WAV decode error: {e}"))?
        }
    };
    if samples.is_empty() {
        return Err(format!("WAV {} contains no audio samples", path.display()));
    }
    Ok((spec.sample_rate.max(8_000), ch as u8, samples))
}

fn is_absolute_or_drive_path(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    normalized.starts_with('/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || Path::new(normalized).is_absolute()
}

fn check_lexical_containment(
    canonical_root: &Path,
    current_dir: &Path,
    normalized_rel: &str,
    kind: &str,
) -> Result<PathBuf, String> {
    if is_absolute_or_drive_path(normalized_rel) {
        return Err(format!(
            "SFZ {kind} path must be relative to the SFZ root directory: {normalized_rel}"
        ));
    }
    let rel_base = current_dir.strip_prefix(canonical_root).map_err(|_| {
        format!(
            "SFZ directory {} is outside SFZ root {}",
            current_dir.display(),
            canonical_root.display()
        )
    })?;
    let mut stack: Vec<std::ffi::OsString> = rel_base
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();
    for comp in Path::new(normalized_rel).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg.to_os_string()),
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(format!(
                        "SFZ {kind} path escapes SFZ root directory: {normalized_rel}"
                    ));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "SFZ {kind} path must be relative to the SFZ root directory: {normalized_rel}"
                ));
            }
        }
    }
    let mut out = canonical_root.to_path_buf();
    for seg in stack {
        out.push(seg);
    }
    Ok(out)
}

fn resolve_contained_include_path(
    canonical_root: &Path,
    current_dir: &Path,
    raw_rel: &str,
) -> Result<PathBuf, String> {
    let normalized = raw_rel.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("SFZ #include path is empty".into());
    }
    let candidate =
        check_lexical_containment(canonical_root, current_dir, &normalized, "#include")?;
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|err| format!("failed to resolve SFZ #include {raw_rel}: {err}"))?;
    if !canonical.starts_with(canonical_root) {
        return Err(format!(
            "SFZ #include path escapes SFZ root directory: {raw_rel}"
        ));
    }
    Ok(canonical)
}

fn validate_default_path(canonical_root: &Path, raw_rel: &str) -> Result<String, String> {
    let normalized = raw_rel.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Ok(String::new());
    }
    let candidate =
        check_lexical_containment(canonical_root, canonical_root, &normalized, "default_path")?;
    match std::fs::symlink_metadata(&candidate) {
        Ok(_) => {
            let canonical = std::fs::canonicalize(&candidate)
                .map_err(|err| format!("failed to resolve SFZ default_path {raw_rel}: {err}"))?;
            if !canonical.starts_with(canonical_root) {
                return Err(format!(
                    "SFZ default_path escapes SFZ root directory: {raw_rel}"
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Ensure no existing ancestor inside root is a symlink escaping root.
            let mut cur = candidate.parent();
            while let Some(anc) = cur {
                if !anc.starts_with(canonical_root) || anc == canonical_root {
                    break;
                }
                if std::fs::symlink_metadata(anc).is_ok() {
                    let canonical = std::fs::canonicalize(anc)
                        .map_err(|e| format!("failed to resolve SFZ default_path ancestor: {e}"))?;
                    if !canonical.starts_with(canonical_root) {
                        return Err(format!(
                            "SFZ default_path escapes SFZ root directory: {raw_rel}"
                        ));
                    }
                    break;
                }
                cur = anc.parent();
            }
        }
        Err(err) => {
            return Err(format!(
                "failed to inspect SFZ default_path {raw_rel}: {err}"
            ));
        }
    }
    Ok(normalized)
}

fn resolve_contained_sample_path(
    canonical_root: &Path,
    default_path: &str,
    raw_sample: &str,
) -> Result<Option<PathBuf>, String> {
    let normalized_sample = raw_sample.trim().replace('\\', "/");
    if normalized_sample.is_empty() {
        return Ok(None);
    }
    if is_absolute_or_drive_path(&normalized_sample) {
        return Err(format!(
            "SFZ sample path must be relative to the SFZ root directory: {raw_sample}"
        ));
    }
    let combined = if default_path.is_empty() {
        normalized_sample
    } else {
        format!(
            "{}/{}",
            default_path.trim_end_matches('/'),
            normalized_sample
        )
    };
    let candidate = check_lexical_containment(canonical_root, canonical_root, &combined, "sample")?;
    match std::fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            let canonical = std::fs::canonicalize(&candidate).map_err(|err| {
                if meta.file_type().is_symlink() {
                    format!("SFZ sample symlink escapes or cannot be resolved: {raw_sample}")
                } else {
                    format!("failed to resolve SFZ sample {raw_sample}: {err}")
                }
            })?;
            if !canonical.starts_with(canonical_root) {
                return Err(format!(
                    "SFZ sample path escapes SFZ root directory: {raw_sample}"
                ));
            }
            if !canonical.is_file() {
                return Ok(None);
            }
            Ok(Some(canonical))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Check whether an existing ancestor symlink escaped the root directory.
            let mut cur = candidate.parent();
            while let Some(anc) = cur {
                if !anc.starts_with(canonical_root) || anc == canonical_root {
                    break;
                }
                if std::fs::symlink_metadata(anc).is_ok() {
                    let canonical = std::fs::canonicalize(anc).map_err(|e| {
                        format!("failed to resolve SFZ sample directory {raw_sample}: {e}")
                    })?;
                    if !canonical.starts_with(canonical_root) {
                        return Err(format!(
                            "SFZ sample path escapes SFZ root directory: {raw_sample}"
                        ));
                    }
                    break;
                }
                cur = anc.parent();
            }
            Ok(None)
        }
        Err(err) => Err(format!("failed to inspect SFZ sample {raw_sample}: {err}")),
    }
}

fn read_bounded_sfz_file(path: &Path, max_bytes: usize) -> Result<String, String> {
    let file = std::fs::File::open(path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    if buf.len() > max_bytes {
        return Err(format!(
            "SFZ expanded size limit exceeded (max {max_bytes} bytes)"
        ));
    }
    String::from_utf8(buf)
        .map_err(|err| format!("failed to read {} as UTF-8: {err}", path.display()))
}

fn expand_includes_bounded(
    canonical_file: &Path,
    canonical_root: &Path,
    depth: usize,
    out: &mut String,
    include_count: &mut usize,
    max_bytes: usize,
) -> Result<(), String> {
    if depth > MAX_SFZ_INCLUDE_DEPTH {
        return Err("SFZ #include recursion limit exceeded".into());
    }
    let text = read_bounded_sfz_file(canonical_file, max_bytes)?;
    let dir = canonical_file.parent().unwrap_or(canonical_root);
    for line in text.lines() {
        let trimmed = line.split("//").next().unwrap_or("").trim();
        if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, "#include") {
            if rest.is_empty()
                || rest.starts_with(char::is_whitespace)
                || rest.starts_with('"')
                || rest.starts_with('\'')
            {
                *include_count += 1;
                if *include_count > MAX_SFZ_INCLUDE_COUNT {
                    return Err(format!(
                        "SFZ #include expansion count limit exceeded (max {MAX_SFZ_INCLUDE_COUNT})"
                    ));
                }
                let inc = rest.trim().trim_matches('"').trim_matches('\'');
                let inc_path = resolve_contained_include_path(canonical_root, dir, inc)?;
                expand_includes_bounded(
                    &inc_path,
                    canonical_root,
                    depth + 1,
                    out,
                    include_count,
                    max_bytes,
                )?;
                if out.len().saturating_add(1) > max_bytes {
                    return Err(format!(
                        "SFZ expanded size limit exceeded (max {max_bytes} bytes)"
                    ));
                }
                out.push('\n');
                continue;
            }
        }
        if out.len().saturating_add(trimmed.len()).saturating_add(1) > max_bytes {
            return Err(format!(
                "SFZ expanded size limit exceeded (max {max_bytes} bytes)"
            ));
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    Ok(())
}

#[cfg(test)]
fn expand_includes(path: &Path, depth: usize) -> Result<String, String> {
    let canonical_file = std::fs::canonicalize(path)
        .map_err(|err| format!("failed to resolve {}: {err}", path.display()))?;
    let canonical_root = canonical_file
        .parent()
        .ok_or_else(|| format!("SFZ path {} has no parent directory", path.display()))?;
    let mut out = String::new();
    let mut include_count = 0usize;
    expand_includes_bounded(
        &canonical_file,
        canonical_root,
        depth,
        &mut out,
        &mut include_count,
        MAX_SFZ_EXPANDED_BYTES,
    )?;
    Ok(out)
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = s.as_bytes();
    let pbytes = prefix.as_bytes();
    if bytes.len() >= pbytes.len() && bytes[..pbytes.len()].eq_ignore_ascii_case(pbytes) {
        Some(&s[pbytes.len()..])
    } else {
        None
    }
}

/// Tokenize an SFZ section header/opcode stream while preserving spaces inside
/// `sample=...` and `default_path=...` (matched ASCII case-insensitively).
fn tokenize_sfz(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim();
        while !rest.is_empty() {
            if rest.starts_with('<') {
                if let Some(end) = rest.find('>') {
                    tokens.push(rest[..=end].to_owned());
                    rest = rest[end + 1..].trim_start();
                    continue;
                }
            }
            // Handle `sample=path with spaces.wav` and `default_path=...`
            // (ASCII case-insensitively) extending to next opcode (`word=`) or `<header>` or EOL.
            let path_opcode = strip_ascii_prefix_ignore_case(rest, "sample=")
                .map(|after| ("sample=", after))
                .or_else(|| {
                    strip_ascii_prefix_ignore_case(rest, "default_path=")
                        .map(|after| ("default_path=", after))
                });
            if let Some((key, after_sample)) = path_opcode {
                // Find next whitespace followed by `<` or an `ident=` token.
                let mut split_at = after_sample.len();
                for (idx, _) in after_sample.match_indices(char::is_whitespace) {
                    let tail = after_sample[idx..].trim_start();
                    if tail.starts_with('<') {
                        split_at = idx;
                        break;
                    }
                    if let Some(eq) = tail.find('=') {
                        let cand = &tail[..eq];
                        if !cand.is_empty()
                            && cand.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        {
                            split_at = idx;
                            break;
                        }
                    }
                }
                tokens.push(format!("{key}{}", after_sample[..split_at].trim()));
                rest = after_sample[split_at..].trim_start();
                continue;
            }
            let next_ws = rest.find(char::is_whitespace).unwrap_or(rest.len());
            tokens.push(rest[..next_ws].to_owned());
            rest = rest[next_ws..].trim_start();
        }
    }
    tokens
}

pub fn parse_sfz(path: &Path) -> Result<ImportedInstrument, String> {
    let canonical_sfz = std::fs::canonicalize(path)
        .map_err(|err| format!("failed to resolve {}: {err}", path.display()))?;
    let canonical_root = canonical_sfz
        .parent()
        .ok_or_else(|| format!("SFZ path {} has no parent directory", path.display()))?
        .to_path_buf();
    let mut text = String::new();
    let mut include_count = 0usize;
    expand_includes_bounded(
        &canonical_sfz,
        &canonical_root,
        0,
        &mut text,
        &mut include_count,
        MAX_SFZ_EXPANDED_BYTES,
    )?;
    let tokens = tokenize_sfz(&text);

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Section {
        None,
        Control,
        Global,
        Master,
        Group,
        Region,
    }

    let mut section = Section::None;
    let mut control = SfzState::default();
    let mut global = SfzState::default();
    let mut master = SfzState::default();
    let mut group = SfzState::default();
    let mut current_region: Option<BTreeMap<String, String>> = None;
    let mut regions: Vec<BTreeMap<String, String>> = Vec::new();

    let flush_region = |cur: &mut Option<BTreeMap<String, String>>,
                        out: &mut Vec<BTreeMap<String, String>>| {
        if let Some(reg) = cur.take() {
            if reg.contains_key("sample") {
                out.push(reg);
            }
        }
    };

    for tok in tokens {
        let lower = tok.to_ascii_lowercase();
        match lower.as_str() {
            "<control>" => {
                flush_region(&mut current_region, &mut regions);
                section = Section::Control;
                continue;
            }
            "<global>" => {
                flush_region(&mut current_region, &mut regions);
                global.opcodes.clear();
                master.opcodes.clear();
                group.opcodes.clear();
                section = Section::Global;
                continue;
            }
            "<master>" => {
                flush_region(&mut current_region, &mut regions);
                master.opcodes.clear();
                group.opcodes.clear();
                section = Section::Master;
                continue;
            }
            "<group>" => {
                flush_region(&mut current_region, &mut regions);
                group.opcodes.clear();
                section = Section::Group;
                continue;
            }
            "<region>" => {
                flush_region(&mut current_region, &mut regions);
                let mut base = global.opcodes.clone();
                for (k, v) in &master.opcodes {
                    base.insert(k.clone(), v.clone());
                }
                for (k, v) in &group.opcodes {
                    base.insert(k.clone(), v.clone());
                }
                current_region = Some(base);
                section = Section::Region;
                continue;
            }
            other if other.starts_with('<') && other.ends_with('>') => {
                // Unknown SFZ v2 header (e.g. <curve>, <effect>, <midi>):
                // end the active region/group so its opcodes cannot leak.
                flush_region(&mut current_region, &mut regions);
                section = Section::None;
                continue;
            }
            _ => {}
        }
        if let Some((k, v)) = tok.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            match section {
                Section::Control => {
                    if key == "default_path" {
                        control.default_path = validate_default_path(&canonical_root, &val)?;
                    }
                }
                Section::Global => {
                    global.opcodes.insert(key, val);
                }
                Section::Master => {
                    master.opcodes.insert(key, val);
                }
                Section::Group => {
                    group.opcodes.insert(key, val);
                }
                Section::Region => {
                    if let Some(reg) = current_region.as_mut() {
                        reg.insert(key, val);
                    }
                }
                Section::None => {}
            }
        }
    }
    flush_region(&mut current_region, &mut regions);

    if regions.is_empty() {
        return Err(format!(
            "SFZ {} contains no <region> with sample=",
            path.display()
        ));
    }

    type SampleCacheKey = (PathBuf, u8, Option<(u32, u32)>, u64);
    let mut samples_out: Vec<ImportedSample> = Vec::new();
    let mut sample_cache: BTreeMap<SampleCacheKey, usize> = BTreeMap::new();
    let mut zones_out: Vec<ImportedZone> = Vec::new();
    let mut warnings = Vec::new();
    let mut has_stereo = false;
    let mut attack_s = 0.005_f32;
    let mut decay_s = 0.25_f32;
    let mut sustain = 0.85_f32;
    let mut release_s = 0.25_f32;

    for reg in regions {
        let Some(sample_rel) = reg.get("sample") else {
            continue;
        };
        let Some(wav_path) =
            resolve_contained_sample_path(&canonical_root, &control.default_path, sample_rel)?
        else {
            warnings.push(format!("Skipped missing sample: {sample_rel}"));
            continue;
        };
        let trigger_release = match reg.get("trigger").map(|s| s.to_ascii_lowercase()) {
            None => false,
            Some(ref t) if t == "attack" || t == "first" || t == "legato" => false,
            Some(ref t) if t == "release" || t == "release_key" => true,
            Some(other) => {
                warnings.push(format!("Skipped unsupported SFZ trigger={other}"));
                continue;
            }
        };
        let key_single = reg.get("key").and_then(|s| parse_key_token(s));
        let low_key = reg
            .get("lokey")
            .and_then(|s| parse_key_token(s))
            .or(key_single)
            .unwrap_or(0);
        let high_key = reg
            .get("hikey")
            .and_then(|s| parse_key_token(s))
            .or(key_single)
            .unwrap_or(127);
        let root_midi = reg
            .get("pitch_keycenter")
            .and_then(|s| parse_key_token(s))
            .or(key_single)
            .unwrap_or(low_key);
        let low_vel = reg
            .get("lovel")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(0)
            .min(127);
        let high_vel = reg
            .get("hivel")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(127)
            .min(127);
        if low_key > high_key || low_vel > high_vel {
            continue;
        }

        let (rr_group, rr_index, rr_count) =
            match reg.get("seq_length").and_then(|s| s.parse::<u8>().ok()) {
                Some(len) if (2..=crate::sample_instrument::MAX_RR_COUNT).contains(&len) => {
                    let pos = reg
                        .get("seq_position")
                        .and_then(|s| s.parse::<u8>().ok())
                        .unwrap_or(1);
                    if (1..=len).contains(&pos) {
                        (Some(format!("rr{len}")), Some(pos - 1), Some(len))
                    } else {
                        warnings.push(format!(
                            "Ignored out-of-range seq_position={pos} for seq_length={len}"
                        ));
                        (None, None, None)
                    }
                }
                Some(len) if len > crate::sample_instrument::MAX_RR_COUNT => {
                    warnings.push(format!(
                        "Ignored seq_length={len} exceeding MaaC's {}-slot round-robin limit",
                        crate::sample_instrument::MAX_RR_COUNT
                    ));
                    (None, None, None)
                }
                _ => (None, None, None),
            };

        if !trigger_release {
            if let Some(v) = reg
                .get("ampeg_attack")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite())
            {
                attack_s = v.clamp(0.001, 10.0);
            }
            if let Some(v) = reg
                .get("ampeg_decay")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite())
            {
                decay_s = v.clamp(0.001, 10.0);
            }
            if let Some(v) = reg
                .get("ampeg_sustain")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite())
            {
                sustain = (v / 100.0).clamp(0.0, 1.0);
            }
            if let Some(v) = reg
                .get("ampeg_release")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite())
            {
                release_s = v.clamp(0.005, 10.0);
            }
        }

        // MaaC forbids sustain loops on release-trigger zones (`E_RANGE`).
        let looped = !trigger_release
            && reg.get("loop_mode").is_some_and(|m| {
                m.eq_ignore_ascii_case("loop_continuous") || m.eq_ignore_ascii_case("loop_sustain")
            });
        let loop_range = if looped {
            let ls = reg.get("loop_start").and_then(|s| s.parse::<u32>().ok());
            let le = reg.get("loop_end").and_then(|s| s.parse::<u32>().ok());
            match (ls, le) {
                (Some(a), Some(b)) if b > a + 1 => Some((a, b)),
                _ => None,
            }
        } else {
            None
        };
        let loop_crossfade_s = if loop_range.is_some() {
            reg.get("loop_crossfade")
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0)
        } else {
            0.0
        };

        let cache_key = (
            wav_path.clone(),
            root_midi,
            loop_range,
            loop_crossfade_s.to_bits(),
        );
        let sample_index = if let Some(&idx) = sample_cache.get(&cache_key) {
            idx
        } else {
            let (rate_hz, channels, samples) = load_wav_f32(&wav_path)?;
            if channels == 2 {
                has_stereo = true;
            }
            let total_frames = (samples.len() / usize::from(channels)) as u32;
            let clamped_loop = loop_range.and_then(|(a, b)| {
                let b2 = b.min(total_frames);
                (b2 > a + 1).then_some((a, b2))
            });
            let loop_crossfade_frames = match clamped_loop {
                Some((a, b)) if loop_crossfade_s > 0.0 => {
                    let raw = (loop_crossfade_s * f64::from(rate_hz)).round();
                    let clamped = raw.clamp(0.0, f64::from(u32::MAX)) as u32;
                    clamped.min(a).min((b - a) / 2)
                }
                _ => 0,
            };
            let idx = samples_out.len();
            let stem = wav_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("smp_{idx}"));
            samples_out.push(ImportedSample {
                id: format!("s{}_{}", idx + 1, sanitize_maac_ident(&stem)),
                rate_hz,
                channels,
                root_midi,
                loop_range: clamped_loop,
                loop_crossfade_frames,
                samples,
            });
            sample_cache.insert(cache_key, idx);
            idx
        };

        zones_out.push(ImportedZone {
            sample_index,
            low_key,
            high_key,
            low_vel,
            high_vel,
            rr_group,
            rr_index,
            rr_count,
            trigger_release,
        });
    }

    if zones_out.is_empty() || samples_out.is_empty() {
        return Err(format!(
            "SFZ {} produced no playable sample zones",
            path.display()
        ));
    }

    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sfz_instrument".into());

    Ok(ImportedInstrument {
        slug: sanitize_maac_ident(&name),
        name,
        channels: if has_stereo { 2 } else { 1 },
        attack_s,
        decay_s,
        sustain,
        release_s,
        samples: samples_out,
        zones: zones_out,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_float_wav(path: &Path, samples: &[f32]) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 24_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .expect("create wav");
        for &s in samples {
            writer.write_sample(s).expect("write sample");
        }
        writer.finalize().expect("finalize wav");
    }

    fn write_raw_pcm_wav_with_bits(path: &Path, bits_per_sample: u16) {
        // Minimal RIFF WAVE PCM header with custom bits_per_sample and 8 zero data bytes.
        let mut buf = Vec::new();
        let data = [0u8; 8];
        let fmt_chunk_size = 16u32;
        let channels = 1u16;
        let sample_rate = 24_000u32;
        let block_align = channels.saturating_mul(bits_per_sample.div_ceil(8)).max(1);
        let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
        let riff_size = 4 + (8 + fmt_chunk_size) + (8 + data.len() as u32);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&fmt_chunk_size.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&data);
        std::fs::write(path, buf).expect("write raw wav");
    }

    #[test]
    fn parse_key_token_handles_midi_numbers_accidentals_and_bounds() {
        assert_eq!(parse_key_token("60"), Some(60));
        assert_eq!(parse_key_token("0"), Some(0));
        assert_eq!(parse_key_token("127"), Some(127));
        assert_eq!(parse_key_token("128"), None);
        assert_eq!(parse_key_token("C4"), Some(60));
        assert_eq!(parse_key_token("c#4"), Some(61));
        assert_eq!(parse_key_token("Db4"), Some(61));
        assert_eq!(parse_key_token("A4"), Some(69));
        assert_eq!(parse_key_token("C-1"), Some(0));
        assert_eq!(parse_key_token("G9"), Some(127));
        assert_eq!(parse_key_token("G#9"), None);
        assert_eq!(parse_key_token("H4"), None);
        assert_eq!(parse_key_token(""), None);
    }

    #[test]
    fn expand_includes_rejects_recursive_cycles() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.sfz");
        let b = dir.path().join("b.sfz");
        std::fs::write(&a, "#include \"b.sfz\"\n").expect("write a");
        std::fs::write(&b, "#include \"a.sfz\"\n").expect("write b");

        let err = expand_includes(&a, 0).expect_err("must reject include cycle");
        assert!(err.contains("recursion limit"));
    }

    #[test]
    fn expand_includes_rejects_billion_laughs_byte_explosion() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 5 levels of 10x fanout over a 2 KiB leaf = 200 MiB if unbounded, depth = 5 <= 8.
        let leaf = dir.path().join("lvl5.sfz");
        let payload = format!("// payload\n{}\n", "lokey=60 ".repeat(256));
        std::fs::write(&leaf, payload).expect("write leaf");
        for lvl in (0..5).rev() {
            let p = dir.path().join(format!("lvl{lvl}.sfz"));
            let next = format!("lvl{}.sfz", lvl + 1);
            let mut body = String::new();
            for _ in 0..10 {
                body.push_str(&format!("#include \"{next}\"\n"));
            }
            std::fs::write(&p, body).expect("write lvl");
        }
        let err = expand_includes(&dir.path().join("lvl0.sfz"), 0)
            .expect_err("must reject billion-laughs expansion");
        assert!(
            err.contains("size limit") || err.contains("count limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn sfz_rejects_path_traversal_in_include_default_path_and_sample() {
        let outer = tempfile::tempdir().expect("outer tempdir");
        let secret_wav = outer.path().join("secret.wav");
        write_test_float_wav(&secret_wav, &[0.1, 0.2, 0.3, 0.4]);
        let secret_inc = outer.path().join("secret.sfz");
        std::fs::write(&secret_inc, "<region> sample=secret.wav\n").expect("write secret inc");

        let root = outer.path().join("pack");
        std::fs::create_dir_all(&root).expect("create pack dir");

        // 1. #include ../
        let sfz_inc_rel = root.join("inc_rel.sfz");
        std::fs::write(&sfz_inc_rel, "#include \"../secret.sfz\"\n").unwrap();
        assert!(parse_sfz(&sfz_inc_rel).is_err());

        // 2. #include absolute path
        let sfz_inc_abs = root.join("inc_abs.sfz");
        std::fs::write(
            &sfz_inc_abs,
            format!("#include \"{}\"\n", secret_inc.display()),
        )
        .unwrap();
        assert!(parse_sfz(&sfz_inc_abs).is_err());

        // 3. sample=../
        let sfz_smp_rel = root.join("smp_rel.sfz");
        std::fs::write(&sfz_smp_rel, "<region>\nsample=../secret.wav\n").unwrap();
        assert!(parse_sfz(&sfz_smp_rel).is_err());

        // 4. sample= absolute path
        let sfz_smp_abs = root.join("smp_abs.sfz");
        std::fs::write(
            &sfz_smp_abs,
            format!("<region>\nsample={}\n", secret_wav.display()),
        )
        .unwrap();
        assert!(parse_sfz(&sfz_smp_abs).is_err());

        // 5. default_path=../
        let sfz_def_rel = root.join("def_rel.sfz");
        std::fs::write(
            &sfz_def_rel,
            "<control>\ndefault_path=../\n<region>\nsample=secret.wav\n",
        )
        .unwrap();
        assert!(parse_sfz(&sfz_def_rel).is_err());

        // 6. default_path= absolute path
        let sfz_def_abs = root.join("def_abs.sfz");
        std::fs::write(
            &sfz_def_abs,
            format!(
                "<control>\ndefault_path={}\n<region>\nsample=secret.wav\n",
                outer.path().display()
            ),
        )
        .unwrap();
        assert!(parse_sfz(&sfz_def_abs).is_err());

        // 7. Symlink inside SFZ root pointing outside root (Unix)
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret_wav, root.join("link.wav")).unwrap();
            std::os::unix::fs::symlink(&secret_inc, root.join("link.sfz")).unwrap();
            std::os::unix::fs::symlink(outer.path(), root.join("link_dir")).unwrap();

            let sfz_sym_smp = root.join("sym_smp.sfz");
            std::fs::write(&sfz_sym_smp, "<region>\nsample=link.wav\n").unwrap();
            assert!(parse_sfz(&sfz_sym_smp).is_err());

            let sfz_sym_inc = root.join("sym_inc.sfz");
            std::fs::write(&sfz_sym_inc, "#include \"link.sfz\"\n").unwrap();
            assert!(parse_sfz(&sfz_sym_inc).is_err());

            let sfz_sym_def = root.join("sym_def.sfz");
            std::fs::write(
                &sfz_sym_def,
                "<control>\ndefault_path=link_dir/\n<region>\nsample=secret.wav\n",
            )
            .unwrap();
            assert!(parse_sfz(&sfz_sym_def).is_err());
        }
    }

    #[test]
    fn sfz_handles_uppercase_sample_with_spaces_and_master_header() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("My Samples");
        std::fs::create_dir_all(&sub).unwrap();
        write_test_float_wav(&sub.join("My Piano C4.wav"), &[0.25; 64]);
        write_test_float_wav(&sub.join("My Piano C5.wav"), &[0.5; 64]);

        let sfz = dir.path().join("grand.sfz");
        std::fs::write(
            &sfz,
            "<control>\n\
             DEFAULT_PATH=My Samples/\n\
             <global>\n\
             ampeg_release=0.4\n\
             <master>\n\
             loop_mode=loop_continuous loop_start=4 loop_end=40\n\
             <group>\n\
             lokey=48 hikey=65\n\
             <region>\n\
             SAMPLE=My Piano C4.wav pitch_keycenter=60\n\
             <master>\n\
             lokey=66 hikey=84\n\
             <region>\n\
             SAMPLE=My Piano C5.wav pitch_keycenter=72\n",
        )
        .unwrap();

        let inst = parse_sfz(&sfz).expect("parse sfz with uppercase SAMPLE and <master>");
        assert_eq!(inst.zones.len(), 2);
        assert_eq!(inst.samples.len(), 2);
        // Region 1 inherited <master> loop and <group> key range 48..=65;
        // the second <master> MUST NOT have leaked lokey=66 into Region 1!
        assert_eq!(inst.zones[0].low_key, 48);
        assert_eq!(inst.zones[0].high_key, 65);
        assert_eq!(inst.samples[0].loop_range, Some((4, 40)));
        assert_eq!(inst.samples[0].root_midi, 60);

        // Region 2 inherited second <master> key range 66..=84 and NOT first <master> loop!
        assert_eq!(inst.zones[1].low_key, 66);
        assert_eq!(inst.zones[1].high_key, 84);
        assert_eq!(inst.samples[1].loop_range, None);
        assert_eq!(inst.samples[1].root_midi, 72);
        assert!((inst.release_s - 0.4).abs() < 1e-3);
    }

    #[test]
    fn sfz_ignores_nan_ampeg_and_rejects_bad_wav_bits_and_nonfinite_float_wav() {
        let dir = tempfile::tempdir().expect("tempdir");

        // 1. NaN / Inf ampeg opcodes must be ignored (defaults preserved, never NaN).
        let ok_wav = dir.path().join("ok.wav");
        write_test_float_wav(&ok_wav, &[0.25; 64]);
        let nan_sfz = dir.path().join("nan_ampeg.sfz");
        std::fs::write(
            &nan_sfz,
            "<region>\nsample=ok.wav ampeg_attack=NaN ampeg_decay=inf ampeg_sustain=-inf ampeg_release=NaN\n",
        )
        .unwrap();
        let inst = parse_sfz(&nan_sfz).expect("parse sfz with NaN ampeg");
        assert!(inst.attack_s.is_finite());
        assert!(inst.decay_s.is_finite());
        assert!(inst.sustain.is_finite());
        assert!(inst.release_s.is_finite());

        // 2. Integer WAV with invalid bits_per_sample (64 and 0) must return Err without panic.
        let bad64 = dir.path().join("bad64.wav");
        write_raw_pcm_wav_with_bits(&bad64, 64);
        assert!(load_wav_f32(&bad64).is_err());

        let bad0 = dir.path().join("bad0.wav");
        write_raw_pcm_wav_with_bits(&bad0, 0);
        assert!(load_wav_f32(&bad0).is_err());

        // 3. Float WAV containing NaN / Inf must be rejected.
        let nan_wav = dir.path().join("nan.wav");
        write_test_float_wav(&nan_wav, &[0.1, f32::NAN, 0.2, 0.3]);
        assert!(load_wav_f32(&nan_wav).is_err());

        let inf_wav = dir.path().join("inf.wav");
        write_test_float_wav(&inf_wav, &[0.1, f32::INFINITY, 0.2, 0.3]);
        assert!(load_wav_f32(&inf_wav).is_err());
    }

    #[test]
    fn sfz_parses_round_robin_release_trigger_and_loop_crossfade() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_test_float_wav(&dir.path().join("rr1.wav"), &[0.2; 1024]);
        write_test_float_wav(&dir.path().join("rr2.wav"), &[0.4; 1024]);
        write_test_float_wav(&dir.path().join("rr3.wav"), &[0.6; 1024]);
        write_test_float_wav(&dir.path().join("rel.wav"), &[-0.3; 512]);

        let sfz = dir.path().join("piano_rr_rel.sfz");
        std::fs::write(
            &sfz,
            "<global>\n\
             ampeg_release=0.15\n\
             <group>\n\
             seq_length=3 loop_mode=loop_continuous loop_start=200 loop_end=800 loop_crossfade=0.005\n\
             <region> sample=rr1.wav seq_position=1 lokey=48 hikey=72 pitch_keycenter=60\n\
             <region> sample=rr2.wav seq_position=2 lokey=48 hikey=72 pitch_keycenter=60\n\
             <region> sample=rr3.wav seq_position=3 lokey=48 hikey=72 pitch_keycenter=60\n\
             <group>\n\
             trigger=release loop_mode=loop_continuous loop_start=10 loop_end=200\n\
             <region> sample=rel.wav lokey=48 hikey=72 pitch_keycenter=60\n",
        )
        .unwrap();

        let inst = parse_sfz(&sfz).expect("parse RR + release + loop_crossfade SFZ");
        assert_eq!(inst.zones.len(), 4);
        for (slot, zone) in inst.zones[..3].iter().enumerate() {
            assert!(!zone.trigger_release);
            assert_eq!(zone.rr_group.as_deref(), Some("rr3"));
            assert_eq!(zone.rr_index, Some(slot as u8));
            assert_eq!(zone.rr_count, Some(3));
            let smp = &inst.samples[zone.sample_index];
            assert_eq!(smp.loop_range, Some((200, 800)));
            // 0.005 s * 24_000 Hz = 120 frames <= min(200, 300)
            assert_eq!(smp.loop_crossfade_frames, 120);
        }
        let rel_zone = &inst.zones[3];
        assert!(rel_zone.trigger_release);
        assert_eq!(rel_zone.rr_index, None);
        // Release trigger must strip sustain loop.
        assert_eq!(inst.samples[rel_zone.sample_index].loop_range, None);
        assert_eq!(inst.samples[rel_zone.sample_index].loop_crossfade_frames, 0);
    }
}
