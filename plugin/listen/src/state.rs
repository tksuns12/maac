//! Persistent DAW state (`#[persist = "listen-state"]`) for `MaaC Listen`.
//!
//! Stores the bus identity (`bus_id`, `bus_name`, `role`), active reference
//! target preset or analyzed custom reference `.wav` profile, and selected AI
//! CLI advisor inside the host DAW project chunk.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::RwLock;
use std::sync::{Arc, Mutex, OnceLock};

use maac_workbench::listen::{BusRole, ReferencePreset, ReferenceProfile};
use nih_plug::params::persist::PersistentField;
use serde::{Deserialize, Serialize};

static INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);
static COLLISION_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_BUS_IDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

#[cfg(test)]
pub(crate) static TEST_SEQ_LOCK: RwLock<()> = RwLock::new(());

#[cfg(test)]
pub(crate) fn reset_instance_seq_for_test() {
    INSTANCE_SEQ.store(0, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn current_instance_seq_for_test() -> u64 {
    INSTANCE_SEQ.load(Ordering::SeqCst)
}

fn active_bus_ids() -> &'static Mutex<HashSet<String>> {
    ACTIVE_BUS_IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn sanitize_bus_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "bus".into()
    } else {
        cleaned
    }
}

fn allocate_unique_locked(set: &mut HashSet<String>, preferred: &str) -> (String, String) {
    let trimmed = preferred.trim();
    if !trimmed.is_empty() {
        let stem = sanitize_bus_stem(trimmed);
        if set.insert(stem.clone()) {
            return (trimmed.to_owned(), stem);
        }
        loop {
            let seq = COLLISION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            let suffix = format!("-r{seq}");
            let max_prefix = 48usize.saturating_sub(suffix.len());
            let prefix: String = stem.chars().take(max_prefix).collect();
            let candidate = format!("{prefix}{suffix}");
            let cand_stem = sanitize_bus_stem(&candidate);
            if set.insert(cand_stem.clone()) {
                return (candidate, cand_stem);
            }
        }
    }

    let pid = std::process::id();
    loop {
        let seq = COLLISION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let candidate = format!("listen-{pid}-r{seq:03}");
        let cand_stem = sanitize_bus_stem(&candidate);
        if set.insert(cand_stem.clone()) {
            return (candidate, cand_stem);
        }
    }
}

/// Process-local RAII lease ensuring every live `MaaC Listen` instance owns a
/// distinct IPC bus ID and filename stem, even when a DAW duplicates a track
/// and restores identical persisted JSON chunks into two live instances.
#[derive(Debug)]
pub struct BusIdLease {
    bus_id: String,
    stem: String,
}

impl BusIdLease {
    pub fn bus_id(&self) -> &str {
        &self.bus_id
    }

    /// Returns true if `preferred` maps to the IPC filename stem already leased
    /// by this instance.
    pub fn matches_preferred(&self, preferred: &str) -> bool {
        let trimmed = preferred.trim();
        !trimmed.is_empty() && !self.stem.is_empty() && sanitize_bus_stem(trimmed) == self.stem
    }

    /// Atomically release the previous lease (if changing) and claim `preferred`
    /// or a collision-free disambiguated ID if another live instance owns it.
    pub fn reclaim(&mut self, preferred: &str) -> String {
        let mut set = active_bus_ids()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let trimmed = preferred.trim();
        if !trimmed.is_empty() && !self.stem.is_empty() && sanitize_bus_stem(trimmed) == self.stem {
            self.bus_id = trimmed.to_owned();
            return self.bus_id.clone();
        }
        if !self.stem.is_empty() {
            set.remove(&self.stem);
            self.stem.clear();
        }
        let (bus_id, stem) = allocate_unique_locked(&mut set, trimmed);
        self.bus_id = bus_id.clone();
        self.stem = stem;
        bus_id
    }
}

impl Drop for BusIdLease {
    fn drop(&mut self) {
        if !self.stem.is_empty() {
            let mut set = active_bus_ids()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            set.remove(&self.stem);
        }
    }
}

pub fn claim_unique_bus_id(preferred: &str) -> BusIdLease {
    let mut set = active_bus_ids()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (bus_id, stem) = allocate_unique_locked(&mut set, preferred);
    BusIdLease { bus_id, stem }
}

#[derive(Default)]
struct PersistedInner {
    json: String,
    host_load_gen: u64,
}

/// Persistent JSON slot implementing `nih_plug`'s `PersistentField<String>`.
#[derive(Default)]
pub struct PersistedListenSlot {
    inner: Mutex<PersistedInner>,
}

impl PersistedListenSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn write_from_coordinator(&self, value: String) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.json = value;
    }

    /// Atomically write `value` only if the DAW host has not called
    /// `PersistentField::set` since `expected_gen` was observed.
    pub fn write_if_gen_unchanged(&self, expected_gen: u64, value: String) -> bool {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.host_load_gen == expected_gen {
            g.json = value;
            true
        } else {
            false
        }
    }

    /// Atomically read `(host_load_generation, json)` under a single lock.
    pub fn read_snapshot(&self) -> (u64, String) {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (g.host_load_gen, g.json.clone())
    }

    pub fn read_json(&self) -> String {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.json.clone()
    }

    pub fn host_load_generation(&self) -> u64 {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.host_load_gen
    }
}

impl<'a> PersistentField<'a, String> for PersistedListenSlot {
    fn set(&self, new_value: String) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.json = new_value;
        g.host_load_gen = g.host_load_gen.wrapping_add(1);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard.json)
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
    /// Static placeholder state used before a coordinator binds a real bus
    /// identity; intentionally does NOT consume `INSTANCE_SEQ`.
    pub fn placeholder() -> Self {
        Self {
            version: 1,
            bus_id: String::new(),
            bus_name: "Master".to_owned(),
            role: BusRole::Master,
            reference_preset: ReferencePreset::PopRock,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: None,
        }
    }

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

    #[test]
    fn persisted_slot_cas_prevents_clobbering_concurrent_host_set() {
        let slot = PersistedListenSlot::new();
        let (gen0, raw0) = slot.read_snapshot();
        assert_eq!(gen0, 0);
        assert!(raw0.is_empty());

        let restored = ListenPluginState {
            version: 1,
            bus_id: "host-restored-bass".into(),
            bus_name: "Bass".into(),
            role: BusRole::Bus,
            reference_preset: ReferencePreset::EdmClub,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: None,
        };
        slot.set(restored.to_json());

        let default_placeholder = ListenPluginState::placeholder().to_json();
        assert!(
            !slot.write_if_gen_unchanged(gen0, default_placeholder),
            "CAS write must fail after concurrent host PersistentField::set"
        );
        let (gen1, raw1) = slot.read_snapshot();
        assert_eq!(gen1, 1);
        assert_eq!(
            ListenPluginState::from_json(&raw1).expect("parse restored"),
            restored
        );

        let updated = ListenPluginState {
            bus_name: "Sub Bass".into(),
            ..restored
        };
        assert!(slot.write_if_gen_unchanged(gen1, updated.to_json()));
        assert_eq!(
            ListenPluginState::from_json(&slot.read_json())
                .expect("parse updated")
                .bus_name,
            "Sub Bass"
        );
    }

    #[test]
    fn claim_unique_bus_id_disambiguates_duplicates_and_releases_on_drop() {
        let mut lease_a = claim_unique_bus_id("dup-unit-bus");
        assert_eq!(lease_a.bus_id(), "dup-unit-bus");

        let lease_b = claim_unique_bus_id("dup-unit-bus");
        assert_ne!(lease_b.bus_id(), "dup-unit-bus");
        assert!(lease_b.bus_id().len() <= 48);

        // Reclaiming own ID must not self-collide.
        assert_eq!(lease_a.reclaim("dup-unit-bus"), "dup-unit-bus");

        // Long colliding prefix (>48 chars) still produces a distinct <=48-char stem.
        let long_a = "x".repeat(52);
        let long_b = format!("{}z", "x".repeat(51));
        let lease_long_a = claim_unique_bus_id(&long_a);
        let lease_long_b = claim_unique_bus_id(&long_b);
        assert_ne!(
            sanitize_bus_stem(lease_long_a.bus_id()),
            sanitize_bus_stem(lease_long_b.bus_id())
        );

        drop(lease_a);
        let lease_c = claim_unique_bus_id("dup-unit-bus");
        assert_eq!(lease_c.bus_id(), "dup-unit-bus");
        drop(lease_b);
        drop(lease_c);
        drop(lease_long_a);
        drop(lease_long_b);
    }
}
