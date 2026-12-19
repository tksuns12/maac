//! Live mixer & node/FX parameter inspection and transactional editing via
//! `maac::editing::SourceDocument` + `BundleEditContext::checking_compile`.

mod edit;
mod extract;
mod native_fx;
#[cfg(test)]
mod tests;

pub use edit::{apply_node_param_edit, apply_node_param_reset};
#[cfg(test)]
pub use extract::extract_mixer_nodes;
pub use extract::extract_mixer_nodes_with_tree;
pub use native_fx::{
    insert_native_fx_after_node, remove_native_fx_node, NativeFxPreset, NATIVE_FX_PRESETS,
};

use std::collections::BTreeMap;

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeCategory {
    Instrument,
    Effect,
    MixBus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParamUnit {
    Number,
    Decibels,
    Hertz,
    Seconds,
    Quarter,
}

#[derive(Clone, Debug)]
pub struct NodeParamInfo {
    pub name: String,
    pub unit: ParamUnit,
    pub value: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub default: f32,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub is_authored: bool,
    pub is_automated: bool,
    pub logarithmic: bool,
}

impl NodeParamInfo {
    /// Convert a real parameter value into a normalized `0.0..=1.0` slider position.
    pub fn to_slider_pos(&self, val: f32) -> f32 {
        let clamped = val.clamp(self.min, self.max);
        if self.logarithmic && self.min > 0.0 && self.max > self.min {
            let lo = self.min.ln();
            let hi = self.max.ln();
            ((clamped.ln() - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            let span = (self.max - self.min).max(1e-6);
            ((clamped - self.min) / span).clamp(0.0, 1.0)
        }
    }

    /// Convert a normalized `0.0..=1.0` slider position back into a real value.
    pub fn value_at_slider_pos(&self, pos: f32) -> f32 {
        let t = pos.clamp(0.0, 1.0);
        let raw = if self.logarithmic && self.min > 0.0 && self.max > self.min {
            let lo = self.min.ln();
            let hi = self.max.ln();
            (lo + t * (hi - lo)).exp()
        } else {
            self.min + t * (self.max - self.min)
        };
        if self.step > 0.0 && !self.logarithmic {
            let snapped = (raw / self.step).round() * self.step;
            snapped.clamp(self.min, self.max)
        } else {
            raw.clamp(self.min, self.max)
        }
    }

    /// Format a value cleanly for display on mixer strips and the inspector.
    pub fn format_value(&self, val: f32) -> String {
        format_param_value(self.unit, val)
    }
}

#[derive(Clone, Debug)]
pub struct MixerNodeInfo {
    pub id: String,
    pub processor_label: String,
    pub category: NodeCategory,
    pub track_idx: Option<usize>,
    pub editable_in_entry: bool,
    pub params: Vec<NodeParamInfo>,
}

pub fn format_param_value(unit: ParamUnit, val: f32) -> String {
    match unit {
        ParamUnit::Number => format!("{val:.2}"),
        ParamUnit::Decibels => format!("{val:+.1} dB"),
        ParamUnit::Hertz => {
            if val >= 1000.0 {
                format!("{:.2} kHz", val / 1000.0)
            } else {
                format!("{:.0} Hz", val.round())
            }
        }
        ParamUnit::Seconds => {
            if val < 1.0 {
                format!("{:.0} ms", (val * 1000.0).round())
            } else {
                format!("{val:.2} s")
            }
        }
        ParamUnit::Quarter => format!("{val:.2} q"),
    }
}

fn param_value_json(unit: ParamUnit, val: f32) -> Value {
    match unit {
        ParamUnit::Number => {
            let scaled = (val as f64 * 100.0).round() as i64;
            let (n, d) = reduce_frac(scaled, 100);
            json!({ "t": "number", "n": n.to_string(), "d": d.to_string() })
        }
        ParamUnit::Decibels => {
            let scaled = (val as f64 * 10.0).round() as i64;
            let (n, d) = reduce_frac(scaled, 10);
            json!({ "t": "quantity", "n": n.to_string(), "d": d.to_string(), "u": "dB" })
        }
        ParamUnit::Hertz => {
            let hz = (val as f64).round().max(1.0) as i64;
            json!({ "t": "quantity", "n": hz.to_string(), "d": "1", "u": "Hz" })
        }
        ParamUnit::Seconds => {
            if val < 1.0 {
                let ms = (val as f64 * 1000.0).round().max(1.0) as i64;
                json!({ "t": "quantity", "n": ms.to_string(), "d": "1", "u": "ms" })
            } else {
                let scaled = (val as f64 * 100.0).round().max(1.0) as i64;
                let (n, d) = reduce_frac(scaled, 100);
                json!({ "t": "quantity", "n": n.to_string(), "d": d.to_string(), "u": "s" })
            }
        }
        ParamUnit::Quarter => {
            let scaled = (val as f64 * 4.0).round().max(1.0) as i64;
            let (n, d) = reduce_frac(scaled, 4);
            json!({ "t": "quantity", "n": n.to_string(), "d": d.to_string(), "u": "q" })
        }
    }
}

fn parse_resolved_params(raw: Option<&Value>) -> BTreeMap<String, f32> {
    let mut map = BTreeMap::new();
    let Some(obj) = raw.and_then(|v| v.as_object()) else {
        return map;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            if let Some(f) = parse_rational_str(s) {
                map.insert(k.clone(), f);
            }
        } else if let Some(f) = v.as_f64() {
            map.insert(k.clone(), f as f32);
        }
    }
    map
}

fn parse_rational_str(s: &str) -> Option<f32> {
    if let Some((n, d)) = s.split_once('/') {
        let num: f64 = n.parse().ok()?;
        let den: f64 = d.parse().ok()?;
        (den != 0.0).then_some((num / den) as f32)
    } else {
        s.parse::<f64>().ok().map(|v| v as f32)
    }
}

fn short_program_label(id: &str) -> String {
    id.rsplit(['/', ':', '.'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_owned()
}

fn param_priority(name: &str) -> u8 {
    match name {
        "level" => 0,
        "gain" => 1,
        "pan" => 2,
        "mix" => 3,
        "threshold" => 4,
        "ceiling" => 5,
        "ratio" => 6,
        "drive" => 7,
        "brightness" | "tone" | "cutoff" | "frequency" => 8,
        "decay" => 9,
        "attack" => 10,
        "release" => 11,
        "makeup" => 12,
        _ => 50,
    }
}

fn gcd_i64(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn reduce_frac(n: i64, d: i64) -> (i64, i64) {
    let g = gcd_i64(n, d);
    (n / g, d / g)
}
