//! Persistent DAW state (`#[persist = "listen-state"]`) for `MaaC Listen`.
//!
//! Stores the bus identity (`bus_id`, `bus_name`, `role`), active reference
//! target preset or analyzed custom reference `.wav` profile, and selected AI
//! CLI advisor inside the host DAW project chunk.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use maac_workbench::listen::{BusRole, ReferencePreset, ReferenceProfile};
use nih_plug::params::persist::PersistentField;
use serde::{Deserialize, Serialize};

static INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistent JSON slot implementing `nih_plug`'s `PersistentField<String>`.
#[derive(Default)]
pub struct PersistedListenSlot {
    json: Mutex<String>,
    host_load_gen: AtomicU64,
}

impl PersistedListenSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn write_from_coordinator(&self, value: String) {
        if let Ok(mut g) = self.json.lock() {
            *g = value;
        }
    }

    pub fn read_json(&self) -> String {
        self.json.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn host_load_generation(&self) -> u64 {
        self.host_load_gen.load(Ordering::Acquire)
    }
}

impl<'a> PersistentField<'a, String> for PersistedListenSlot {
    fn set(&self, new_value: String) {
        if let Ok(mut g) = self.json.lock() {
            *g = new_value;
        }
        self.host_load_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let guard = self
            .json
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard)
    }
}

#[derive(Clone, Default)]
pub struct SharedPersistedListen(pub Arc<PersistedListenSlot>);

impl<'a> PersistentField<'a, String> for SharedPersistedListen {
    fn set(&self, new_value: String) {
        self.0.set(new_value);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        self.0.map(f)
    }
}

pub fn fresh_bus_identity() -> (String, String, BusRole) {
    let seq = INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let pid = std::process::id();
    let bus_id = format!("listen-{pid}-{seq:03}");
    if seq == 1 {
        (bus_id, "Master".to_owned(), BusRole::Master)
    } else {
        (bus_id, format!("Bus {}", seq - 1), BusRole::Bus)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenPluginState {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub bus_id: String,
    #[serde(default)]
    pub bus_name: String,
    #[serde(default)]
    pub role: BusRole,
    #[serde(default)]
    pub reference_preset: ReferencePreset,
    #[serde(default)]
    pub custom_reference_path: Option<PathBuf>,
    #[serde(default)]
    pub custom_reference_profile: Option<ReferenceProfile>,
    #[serde(default)]
    pub selected_agent_bin: Option<String>,
}

impl Default for ListenPluginState {
    fn default() -> Self {
        let (bus_id, bus_name, role) = fresh_bus_identity();
        Self {
            version: 1,
            bus_id,
            bus_name,
            role,
            reference_preset: ReferencePreset::PopRock,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: None,
        }
    }
}

impl ListenPluginState {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(raw: &str) -> Option<Self> {
        if raw.trim().is_empty() {
            return None;
        }
        let mut parsed: Self = serde_json::from_str(raw).ok()?;
        if parsed.bus_id.trim().is_empty() {
            let (id, _, _) = fresh_bus_identity();
            parsed.bus_id = id;
        }
        if parsed.bus_name.trim().is_empty() {
            parsed.bus_name = match parsed.role {
                BusRole::Master => "Master".to_owned(),
                BusRole::Bus => "Bus".to_owned(),
            };
        }
        Some(parsed)
    }

    pub fn active_reference(&self) -> Option<ReferenceProfile> {
        match self.reference_preset {
            ReferencePreset::None => None,
            ReferencePreset::CustomWav => self.custom_reference_profile.clone(),
            other => other.profile(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_listen_state_and_resolves_reference_profiles() {
        let st = ListenPluginState {
            version: 1,
            bus_id: "bass-01".into(),
            bus_name: "Bass".into(),
            role: BusRole::Bus,
            reference_preset: ReferencePreset::EdmClub,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: Some("claude".into()),
        };
        let json = st.to_json();
        let parsed = ListenPluginState::from_json(&json).expect("parse listen state");
        assert_eq!(parsed, st);
        assert!(parsed.active_reference().is_some());
        assert_eq!(parsed.active_reference().unwrap().target_lufs, -9.0);
    }
}
