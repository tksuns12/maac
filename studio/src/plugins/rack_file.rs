//! Sidecar rack file persistence (`<song>.maac-rack.json`) so external AU/CLAP
//! plugin chains and preset states survive Studio restarts while keeping `.maac`
//! sources 100% pure and portable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{PluginFormat, SlotTarget};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RackFile {
    pub version: u32,
    pub slots: Vec<RackSlotRecord>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RackParamShape {
    #[default]
    Step,
    Linear,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RackParamPoint {
    /// Score position in quarter notes (`q`).
    pub q: f64,
    /// Target parameter value in the plugin's native units.
    pub value: f32,
    /// Interpolation mode to the next point (`"step"` or `"linear"`).
    #[serde(default)]
    pub shape: RackParamShape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RackParamAutomation {
    /// Case-insensitive parameter name matched against `PluginInstance::params()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
    /// Explicit numeric plugin parameter ID (takes precedence over `param` name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_id: Option<u32>,
    /// Breakpoints ordered by score quarter note `q`.
    pub points: Vec<RackParamPoint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RackSlotRecord {
    pub target: SlotTarget,
    pub plugin_id: String,
    pub plugin_name: String,
    pub format: PluginFormat,
    #[serde(default)]
    pub bypassed: bool,
    #[serde(default)]
    pub params: BTreeMap<u32, f32>,
    #[serde(default)]
    pub state_b64: Option<String>,
    /// Optional external preset/state file path (e.g. `.aupreset`, `.vstpreset`,
    /// or raw saved state blob), resolved relative to the rack file directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_file: Option<PathBuf>,
    /// Optional human-readable parameter overrides matched case-insensitively
    /// against plugin parameter names (applied after state load and numeric `params`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub named_params: BTreeMap<String, f32>,
    /// Optional articulation map binding (e.g. `"bbcso_strings"`,
    /// `"bbcso_strings:spiccato"`, or a path to a `.maac-artic.json` file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub articulation_map: Option<String>,
    /// When `true`, emit MIDI `CC1` (Modulation/Dynamics) tracking note velocity
    /// before each note-on (essential for orchestral libraries like BBCSO).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc1_from_velocity: Option<bool>,
    /// Per-slot asynchronous sample warmup duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_ms: Option<u64>,
    /// Optional output trim in dB applied to this slot's rendered audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f32>,
    /// Optional musical role hint for analysis (e.g. `"lead"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// MIDI Pitch Bend range in semitones configured on the hosted instrument
    /// (defaults to `2.0` per GM/MIDI; e.g. set `12.0` for SFZ patches with
    /// `bend_up=1200 / bend_down=-1200`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch_bend_range: Option<f32>,
    /// Optional score-clocked plugin parameter automations evaluated per block
    /// during offline `maac-rack` rendering (TrackInstrument, NodeInsert, MasterInsert).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_automations: Vec<RackParamAutomation>,
}

impl RackSlotRecord {
    /// Default values for the additive optional CLI fields (useful with struct update syntax).
    pub fn default_extras() -> Self {
        Self {
            target: SlotTarget::MasterInsert,
            plugin_id: String::new(),
            plugin_name: String::new(),
            format: PluginFormat::Clap,
            bypassed: false,
            params: BTreeMap::new(),
            state_b64: None,
            state_file: None,
            named_params: BTreeMap::new(),
            articulation_map: None,
            cc1_from_velocity: None,
            warmup_ms: None,
            gain_db: None,
            role: None,
            pitch_bend_range: None,
            param_automations: Vec::new(),
        }
    }
}

/// Load a `RackFile` directly from an explicit JSON file path.
pub fn load_rack_file_from_path(path: &Path) -> Result<RackFile, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))
}

/// Extract the component state payload (`Comp` chunk) from a standard Steinberg
/// `.vstpreset` container. Returns `None` if `bytes` is not a `.vstpreset` file
/// so callers fall back cleanly to raw `load_state(bytes)`.
pub fn extract_vst3_component_state(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 48 || &bytes[0..4] != b"VST3" {
        return None;
    }
    let list_offset = i64::from_le_bytes(bytes[40..48].try_into().ok()?);
    if list_offset < 48 {
        return None;
    }
    let list_pos = usize::try_from(list_offset).ok()?;
    if list_pos + 8 > bytes.len() || &bytes[list_pos..list_pos + 4] != b"List" {
        return None;
    }
    let count = i32::from_le_bytes(bytes[list_pos + 4..list_pos + 8].try_into().ok()?);
    if count <= 0 {
        return None;
    }
    let mut cursor = list_pos + 8;
    for _ in 0..count {
        if cursor + 20 > bytes.len() {
            return None;
        }
        let chunk_id = &bytes[cursor..cursor + 4];
        let offset = i64::from_le_bytes(bytes[cursor + 4..cursor + 12].try_into().ok()?);
        let size = i64::from_le_bytes(bytes[cursor + 12..cursor + 20].try_into().ok()?);
        cursor += 20;
        if chunk_id == b"Comp" && offset >= 0 && size >= 0 {
            let start = usize::try_from(offset).ok()?;
            let len = usize::try_from(size).ok()?;
            let end = start.checked_add(len)?;
            if end <= bytes.len() {
                return Some(bytes[start..end].to_vec());
            }
        }
    }
    None
}

/// Return the sidecar rack path next to a `.maac` entry file:
/// `examples/ferry/ferry.maac` -> `examples/ferry/ferry.maac-rack.json`.
pub fn rack_path_for(entry_path: &Path) -> PathBuf {
    let mut name = entry_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project.maac".into());
    name.push_str("-rack.json");
    entry_path.with_file_name(name)
}

pub fn load_rack_file(entry_path: &Path) -> Result<Option<RackFile>, String> {
    let path = rack_path_for(entry_path);
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        std::fs::read(&path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let parsed: RackFile = serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))?;
    Ok(Some(parsed))
}

pub fn save_rack_file(entry_path: &Path, rack: &RackFile) -> Result<(), String> {
    let path = rack_path_for(entry_path);
    if rack.slots.is_empty() {
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        return Ok(());
    }
    let json = serde_json::to_string_pretty(rack)
        .map_err(|err| format!("failed to serialize rack: {err}"))?;
    std::fs::write(&path, json)
        .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    Ok(())
}

// Minimal self-contained RFC 4648 base64 codec (no extra crate dependency).

const B64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(B64_CHARS[((n >> 18) & 63) as usize] as char);
        out.push(B64_CHARS[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_CHARS[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_CHARS[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(input.len());
    let mut pad = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            pad += 1;
            vals.push(0u8);
            continue;
        }
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64 character".into()),
        };
        vals.push(v);
    }
    if !vals.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((vals.len() / 4) * 3);
    for chunk in vals.as_chunks::<4>().0 {
        let n = ((chunk[0] as u32) << 18)
            | ((chunk[1] as u32) << 12)
            | ((chunk[2] as u32) << 6)
            | (chunk[3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
    }
    if pad > 0 && out.len() >= pad {
        out.truncate(out.len() - pad);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrips_all_padding_lengths_and_rejects_invalid_input() {
        let cases: &[&[u8]] = &[
            b"",
            b"a",
            b"ab",
            b"abc",
            b"abcd",
            b"MaaC Studio rack state!\x00\xff\x7f\x80",
        ];
        for &raw in cases {
            let enc = base64_encode(raw);
            let dec = base64_decode(&enc).expect("decode encoded bytes");
            assert_eq!(dec, raw);
        }
        // Whitespace inside encoded text is ignored cleanly.
        let with_ws = format!("  {}\n\t ", base64_encode(b"hello world"));
        assert_eq!(base64_decode(&with_ws).unwrap(), b"hello world");

        assert!(base64_decode("abc").is_err(), "length not multiple of 4");
        assert!(base64_decode("ab*d").is_err(), "invalid base64 char");
    }

    #[test]
    fn rack_file_save_load_and_empty_cleanup_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "maac_studio_rack_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let entry = dir.join("song.maac");
        assert_eq!(rack_path_for(&entry), dir.join("song.maac-rack.json"));
        assert!(load_rack_file(&entry).expect("missing ok").is_none());

        let mut params = BTreeMap::new();
        params.insert(0, 0.75);
        params.insert(4, -3.5);
        let rack = RackFile {
            version: 1,
            slots: vec![
                RackSlotRecord {
                    target: SlotTarget::TrackInstrument("piano".into()),
                    plugin_id: "clap:demo.piano".into(),
                    plugin_name: "Demo Piano".into(),
                    format: PluginFormat::Clap,
                    bypassed: false,
                    params: params.clone(),
                    state_b64: Some(base64_encode(b"\x01\x02\x03preset")),
                    ..RackSlotRecord::default_extras()
                },
                RackSlotRecord {
                    target: SlotTarget::MasterInsert,
                    plugin_id: "vst3:demo.limiter".into(),
                    plugin_name: "Demo Limiter".into(),
                    format: PluginFormat::Vst3,
                    bypassed: true,
                    params: BTreeMap::new(),
                    state_b64: None,
                    param_automations: vec![RackParamAutomation {
                        param: Some("Decay".into()),
                        param_id: None,
                        points: vec![
                            RackParamPoint {
                                q: 0.0,
                                value: 1.5,
                                shape: RackParamShape::Linear,
                            },
                            RackParamPoint {
                                q: 16.0,
                                value: 3.2,
                                shape: RackParamShape::Step,
                            },
                        ],
                    }],
                    ..RackSlotRecord::default_extras()
                },
            ],
        };
        save_rack_file(&entry, &rack).expect("save rack");
        let loaded = load_rack_file(&entry)
            .expect("load rack")
            .expect("rack present");
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.slots.len(), 2);
        assert_eq!(loaded.slots[0].plugin_id, "clap:demo.piano");
        assert_eq!(loaded.slots[0].params, params);
        assert_eq!(
            base64_decode(loaded.slots[0].state_b64.as_deref().unwrap()).unwrap(),
            b"\x01\x02\x03preset"
        );
        assert!(loaded.slots[1].bypassed);
        assert_eq!(loaded.slots[1].format, PluginFormat::Vst3);
        assert_eq!(loaded.slots[1].param_automations.len(), 1);
        assert_eq!(
            loaded.slots[1].param_automations[0].param.as_deref(),
            Some("Decay")
        );
        assert_eq!(loaded.slots[1].param_automations[0].points.len(), 2);
        assert_eq!(
            loaded.slots[1].param_automations[0].points[0].shape,
            RackParamShape::Linear
        );

        // Saving an empty rack removes the sidecar file cleanly.
        save_rack_file(&entry, &RackFile::default()).expect("save empty rack");
        assert!(!rack_path_for(&entry).exists());
        assert!(load_rack_file(&entry)
            .expect("missing after clean")
            .is_none());

        // Malformed JSON returns an explicit error.
        std::fs::write(rack_path_for(&entry), b"{not valid json").expect("write bad json");
        assert!(load_rack_file(&entry).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
