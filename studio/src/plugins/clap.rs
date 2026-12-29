//! Cross-platform CLAP 1.2 dynamic plugin scanner and host backend.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use libloading::Library;
use maac::dsp::{HostBlockContext, HostNoteEvent};

use super::clap_abi::*;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use super::native_window::NativePluginWindow;
use super::{
    HostMidiCc, PluginDescriptor, PluginFormat, PluginInstance, PluginKind, PluginParamDescriptor,
};

/// Standard system and user directories containing `.clap` bundles/libraries.
fn clap_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(home).join("Library/Audio/Plug-Ins/CLAP"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/lib/clap"));
        dirs.push(PathBuf::from("/usr/local/lib/clap"));
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(home).join(".clap"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(common) = std::env::var("CommonProgramFiles") {
            dirs.push(PathBuf::from(common).join("CLAP"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Programs\\Common\\CLAP"));
        }
    }
    if let Ok(extra) = std::env::var("CLAP_PATH") {
        for part in std::env::split_paths(&extra) {
            dirs.push(part);
        }
    }
    dirs
}

/// Resolve the dynamic library binary inside a `.clap` path.
/// On macOS, `.clap` is a bundle directory containing `Contents/MacOS/<binary>`.
fn resolve_clap_binary(clap_path: &Path) -> Option<PathBuf> {
    if clap_path.is_file() {
        return Some(clap_path.to_path_buf());
    }
    #[cfg(target_os = "macos")]
    {
        let macos_dir = clap_path.join("Contents/MacOS");
        if macos_dir.is_dir() {
            // Prefer executable matching bundle stem; otherwise first regular file.
            if let Some(stem) = clap_path.file_stem() {
                let candidate = macos_dir.join(stem);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if let Ok(entries) = std::fs::read_dir(&macos_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

const MAX_CLAP_FEATURES: usize = 64;
const MAX_CLAP_STATE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PENDING_PARAMS: usize = 4_096;

fn cstr_opt(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn cstr_fixed(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

fn sanitize_sample(sample: f64) -> f64 {
    if sample.is_finite() {
        sample
    } else {
        0.0
    }
}

fn classify_clap_features(features: *const *const c_char) -> PluginKind {
    if features.is_null() {
        return PluginKind::Effect;
    }
    for i in 0..MAX_CLAP_FEATURES {
        let feat_ptr = unsafe { *features.add(i) };
        if feat_ptr.is_null() {
            break;
        }
        let s = cstr_opt(feat_ptr);
        if s == "instrument" || s == "synthesizer" || s == "sampler" || s == "drum-machine" {
            return PluginKind::Instrument;
        }
    }
    PluginKind::Effect
}

// ---- Process-wide refcounted CLAP DSO registry ----------------------------

struct RefCountedEntry<T> {
    value: T,
    ref_count: usize,
}

struct DsoRefTable<T> {
    entries: HashMap<PathBuf, RefCountedEntry<T>>,
}

impl<T> DsoRefTable<T> {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn acquire<FInit, FProj, R>(
        &mut self,
        key: PathBuf,
        init_fn: FInit,
        project: FProj,
    ) -> Result<R, String>
    where
        FInit: FnOnce(&Path) -> Result<T, String>,
        FProj: FnOnce(&T) -> R,
    {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.ref_count += 1;
            return Ok(project(&entry.value));
        }
        let value = init_fn(&key)?;
        let projected = project(&value);
        self.entries.insert(
            key,
            RefCountedEntry {
                value,
                ref_count: 1,
            },
        );
        Ok(projected)
    }

    fn release<FDeinit>(&mut self, key: &Path, deinit_fn: FDeinit)
    where
        FDeinit: FnOnce(T),
    {
        let should_remove = if let Some(entry) = self.entries.get_mut(key) {
            entry.ref_count = entry.ref_count.saturating_sub(1);
            entry.ref_count == 0
        } else {
            false
        };
        if should_remove {
            if let Some(removed) = self.entries.remove(key) {
                deinit_fn(removed.value);
            }
        }
    }
}

struct LoadedClapDso {
    _lib: Library,
    entry_ptr: *const clap_plugin_entry_t,
    entry_deinit: Option<unsafe extern "C" fn()>,
}

// SAFETY: Access is serialized by `CLAP_DSO_REGISTRY`, and `entry_ptr` points to
// the static `clap_entry` symbol kept alive by `_lib`.
unsafe impl Send for LoadedClapDso {}

static CLAP_DSO_REGISTRY: OnceLock<Mutex<DsoRefTable<LoadedClapDso>>> = OnceLock::new();

fn clap_dso_registry() -> &'static Mutex<DsoRefTable<LoadedClapDso>> {
    CLAP_DSO_REGISTRY.get_or_init(|| Mutex::new(DsoRefTable::new()))
}

pub(crate) struct ClapDsoLease {
    key: PathBuf,
    entry_ptr: *const clap_plugin_entry_t,
}

// SAFETY: `entry_ptr` stays valid for the lifetime of the registry lease.
unsafe impl Send for ClapDsoLease {}

impl ClapDsoLease {
    fn acquire(clap_path: &Path) -> Result<Self, String> {
        let canonical =
            std::fs::canonicalize(clap_path).unwrap_or_else(|_| clap_path.to_path_buf());
        let orig_path = clap_path.to_path_buf();
        let mut reg = clap_dso_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry_ptr = reg.acquire(
            canonical.clone(),
            |key| {
                let bin_path = resolve_clap_binary(key)
                    .or_else(|| resolve_clap_binary(&orig_path))
                    .ok_or_else(|| format!("no CLAP binary inside {}", orig_path.display()))?;
                let path_cstr = CString::new(key.to_string_lossy().as_bytes())
                    .map_err(|_| "CLAP path contains interior NUL".to_string())?;
                let lib = unsafe { Library::new(&bin_path) }
                    .map_err(|err| format!("failed to dlopen {}: {err}", bin_path.display()))?;
                let entry_sym: libloading::Symbol<'_, *const clap_plugin_entry_t> = unsafe {
                    lib.get(b"clap_entry\0")
                }
                .map_err(|err| format!("missing clap_entry in {}: {err}", bin_path.display()))?;
                let entry_ptr = *entry_sym;
                if entry_ptr.is_null() {
                    return Err("clap_entry is null".into());
                }
                let entry = unsafe { &*entry_ptr };
                if let Some(init) = entry.init {
                    if !unsafe { init(path_cstr.as_ptr()) } {
                        return Err(format!("clap_entry.init failed for {}", key.display()));
                    }
                }
                Ok(LoadedClapDso {
                    _lib: lib,
                    entry_ptr,
                    entry_deinit: entry.deinit,
                })
            },
            |loaded| loaded.entry_ptr,
        )?;
        Ok(Self {
            key: canonical,
            entry_ptr,
        })
    }

    fn entry(&self) -> &clap_plugin_entry_t {
        // SAFETY: `entry_ptr` is non-null and kept valid by the refcounted registry entry.
        unsafe { &*self.entry_ptr }
    }
}

impl Drop for ClapDsoLease {
    fn drop(&mut self) {
        let mut reg = clap_dso_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.release(&self.key, |loaded| {
            // Call `entry.deinit()` strictly BEFORE unloading `loaded._lib`.
            if let Some(deinit) = loaded.entry_deinit {
                unsafe { deinit() };
            }
            drop(loaded._lib);
        });
    }
}

/// Enumerate all `.clap` plugins found in standard CLAP directories.
pub fn scan_clap_plugins() -> Vec<PluginDescriptor> {
    let mut out = Vec::new();
    for dir in clap_search_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("clap") {
                continue;
            }
            if let Ok(found) = scan_clap_bundle(&path) {
                out.extend(found);
            }
        }
    }
    out
}

pub(crate) fn scan_clap_bundle(clap_path: &Path) -> Result<Vec<PluginDescriptor>, String> {
    let lease = ClapDsoLease::acquire(clap_path)?;
    let entry = lease.entry();

    let mut out = Vec::new();
    if let Some(get_factory) = entry.get_factory {
        let factory_ptr =
            unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) } as *const clap_plugin_factory_t;
        if !factory_ptr.is_null() {
            let factory = unsafe { &*factory_ptr };
            let count = factory
                .get_plugin_count
                .map_or(0, |f| unsafe { f(factory_ptr) });
            for index in 0..count {
                let desc_ptr = factory
                    .get_plugin_descriptor
                    .map_or(ptr::null(), |f| unsafe { f(factory_ptr, index) });
                if desc_ptr.is_null() {
                    continue;
                }
                let desc = unsafe { &*desc_ptr };
                let raw_id = cstr_opt(desc.id);
                let name = cstr_opt(desc.name);
                let vendor = cstr_opt(desc.vendor);
                if raw_id.is_empty() || name.is_empty() {
                    continue;
                }
                out.push(PluginDescriptor {
                    id: format!("clap:{raw_id}"),
                    name,
                    vendor: if vendor.is_empty() {
                        "CLAP".into()
                    } else {
                        vendor
                    },
                    format: PluginFormat::Clap,
                    kind: classify_clap_features(desc.features),
                    path: Some(clap_path.to_path_buf()),
                });
            }
        }
    }

    // `lease` drops here, calling `entry.deinit()` only if no live instance holds the DSO.
    Ok(out)
}

// ---- Host callbacks & event queues ---------------------------------------

struct ClapHostState {
    callback_requested: AtomicBool,
    flush_requested: AtomicBool,
    gui_closed: AtomicBool,
    pending_resize: Mutex<Option<(u32, u32)>>,
}

impl ClapHostState {
    fn new() -> Self {
        Self {
            callback_requested: AtomicBool::new(false),
            flush_requested: AtomicBool::new(false),
            gui_closed: AtomicBool::new(false),
            pending_resize: Mutex::new(None),
        }
    }
}

unsafe fn host_state<'a>(host: *const clap_host_t) -> Option<&'a ClapHostState> {
    if host.is_null() {
        return None;
    }
    let data = (*host).host_data;
    if data.is_null() {
        return None;
    }
    Some(&*(data as *const ClapHostState))
}

unsafe extern "C" fn host_gui_resize_hints_changed(_host: *const clap_host_t) {}

unsafe extern "C" fn host_gui_request_resize(
    host: *const clap_host_t,
    width: u32,
    height: u32,
) -> bool {
    if let Some(state) = host_state(host) {
        if let Ok(mut guard) = state.pending_resize.lock() {
            *guard = Some((width, height));
        }
        return true;
    }
    false
}

unsafe extern "C" fn host_gui_request_show(_host: *const clap_host_t) -> bool {
    true
}

unsafe extern "C" fn host_gui_request_hide(_host: *const clap_host_t) -> bool {
    true
}

unsafe extern "C" fn host_gui_closed(host: *const clap_host_t, _was_destroyed: bool) {
    if let Some(state) = host_state(host) {
        state.gui_closed.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn host_params_rescan(_host: *const clap_host_t, _flags: u32) {}

unsafe extern "C" fn host_params_clear(_host: *const clap_host_t, _param_id: clap_id, _flags: u32) {
}

unsafe extern "C" fn host_params_request_flush(host: *const clap_host_t) {
    if let Some(state) = host_state(host) {
        state.flush_requested.store(true, Ordering::Release);
    }
}

static HOST_GUI_EXT: clap_host_gui_t = clap_host_gui_t {
    resize_hints_changed: Some(host_gui_resize_hints_changed),
    request_resize: Some(host_gui_request_resize),
    request_show: Some(host_gui_request_show),
    request_hide: Some(host_gui_request_hide),
    closed: Some(host_gui_closed),
};

static HOST_PARAMS_EXT: clap_host_params_t = clap_host_params_t {
    rescan: Some(host_params_rescan),
    clear: Some(host_params_clear),
    request_flush: Some(host_params_request_flush),
};

unsafe extern "C" fn host_get_extension(
    _host: *const clap_host_t,
    extension_id: *const c_char,
) -> *const c_void {
    if extension_id.is_null() {
        return ptr::null();
    }
    let ext = CStr::from_ptr(extension_id);
    if ext == CLAP_EXT_GUI {
        return (&HOST_GUI_EXT as *const clap_host_gui_t) as *const c_void;
    }
    if ext == CLAP_EXT_PARAMS {
        return (&HOST_PARAMS_EXT as *const clap_host_params_t) as *const c_void;
    }
    ptr::null()
}

unsafe extern "C" fn host_request_callback(host: *const clap_host_t) {
    if let Some(state) = host_state(host) {
        state.callback_requested.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn host_noop(_host: *const clap_host_t) {}

#[derive(Clone, Copy)]
enum QueuedEvent {
    Note(clap_event_note_t),
    Param(clap_event_param_value_t),
    Midi(clap_event_midi_t),
}

impl QueuedEvent {
    fn sort_key(&self) -> (u32, u8) {
        match self {
            Self::Param(e) => (e.header.time, 0),
            Self::Note(e) if e.header.type_ == CLAP_EVENT_NOTE_OFF => (e.header.time, 1),
            Self::Midi(e) => (e.header.time, 2),
            Self::Note(e) => (e.header.time, 3),
        }
    }
    fn as_header_ptr(&self) -> *const clap_event_header_t {
        match self {
            Self::Note(e) => &e.header as *const clap_event_header_t,
            Self::Param(e) => &e.header as *const clap_event_header_t,
            Self::Midi(e) => &e.header as *const clap_event_header_t,
        }
    }
}

unsafe extern "C" fn input_events_size(list: *const clap_input_events_t) -> u32 {
    if list.is_null() || (*list).ctx.is_null() {
        return 0;
    }
    let vec = &*((*list).ctx as *const Vec<QueuedEvent>);
    u32::try_from(vec.len()).unwrap_or(u32::MAX)
}

unsafe extern "C" fn input_events_get(
    list: *const clap_input_events_t,
    index: u32,
) -> *const clap_event_header_t {
    if list.is_null() || (*list).ctx.is_null() {
        return ptr::null();
    }
    let vec = &*((*list).ctx as *const Vec<QueuedEvent>);
    vec.get(index as usize)
        .map_or(ptr::null(), QueuedEvent::as_header_ptr)
}

unsafe extern "C" fn output_events_try_push(
    _list: *const clap_output_events_t,
    _event: *const clap_event_header_t,
) -> bool {
    true
}

unsafe extern "C" fn ostream_write(
    stream: *const clap_ostream_t,
    buffer: *const c_void,
    size: u64,
) -> i64 {
    if stream.is_null() || (*stream).ctx.is_null() || buffer.is_null() {
        return -1;
    }
    if size == 0 {
        return 0;
    }
    let Ok(req_len) = usize::try_from(size) else {
        return -1;
    };
    let Ok(written_i64) = i64::try_from(req_len) else {
        return -1;
    };
    let vec = &mut *((*stream).ctx as *mut Vec<u8>);
    let Some(new_len) = vec.len().checked_add(req_len) else {
        return -1;
    };
    if new_len > MAX_CLAP_STATE_BYTES {
        return -1;
    }
    if vec.try_reserve(req_len).is_err() {
        return -1;
    }
    let slice = std::slice::from_raw_parts(buffer as *const u8, req_len);
    vec.extend_from_slice(slice);
    written_i64
}

struct ReadCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

unsafe extern "C" fn istream_read(
    stream: *const clap_istream_t,
    buffer: *mut c_void,
    size: u64,
) -> i64 {
    if stream.is_null() || (*stream).ctx.is_null() || buffer.is_null() {
        return -1;
    }
    if size == 0 {
        return 0;
    }
    let max_read = usize::try_from(size)
        .unwrap_or(usize::MAX)
        .min(i64::MAX as usize);
    let cursor = &mut *((*stream).ctx as *mut ReadCursor<'_>);
    let remaining = cursor.bytes.len().saturating_sub(cursor.pos);
    let take = remaining.min(max_read);
    if take > 0 {
        ptr::copy_nonoverlapping(
            cursor.bytes.as_ptr().add(cursor.pos),
            buffer as *mut u8,
            take,
        );
        cursor.pos += take;
    }
    i64::try_from(take).unwrap_or(-1)
}

/// RAII allocation guard for raw-owned `ClapHostState` and `clap_host_t` during
/// instantiation so raw pointers passed to `create_plugin` are never invalidated
/// by moving a `Box`, and are never leaked on early error return.
struct ClapHostAlloc {
    host_state: *mut ClapHostState,
    host: *mut clap_host_t,
}

impl ClapHostAlloc {
    fn new() -> Self {
        let host_state = Box::into_raw(Box::new(ClapHostState::new()));
        let host = Box::into_raw(Box::new(clap_host_t {
            clap_version: CLAP_VERSION_INIT,
            host_data: host_state as *mut c_void,
            name: c"MaaC Studio".as_ptr(),
            vendor: c"MaaC".as_ptr(),
            url: c"https://github.com/tksuns12/maac".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: Some(host_get_extension),
            request_restart: Some(host_noop),
            request_process: Some(host_noop),
            request_callback: Some(host_request_callback),
        }));
        Self { host_state, host }
    }

    fn into_raw(mut self) -> (*mut ClapHostState, *mut clap_host_t) {
        let pair = (self.host_state, self.host);
        self.host_state = ptr::null_mut();
        self.host = ptr::null_mut();
        pair
    }
}

impl Drop for ClapHostAlloc {
    fn drop(&mut self) {
        if !self.host.is_null() {
            unsafe {
                drop(Box::from_raw(self.host));
            }
            self.host = ptr::null_mut();
        }
        if !self.host_state.is_null() {
            unsafe {
                drop(Box::from_raw(self.host_state));
            }
            self.host_state = ptr::null_mut();
        }
    }
}

pub struct ClapInstance {
    descriptor: PluginDescriptor,
    /// Refcounted process-wide DSO lease; dropped strictly AFTER `plugin.destroy`
    /// and freeing `host`/`host_state`.
    dso_lease: Option<ClapDsoLease>,
    host_state: *mut ClapHostState,
    host: *mut clap_host_t,
    plugin: *const clap_plugin_t,
    params_ext: *const clap_plugin_params_t,
    state_ext: *const clap_plugin_state_t,
    gui_ext: *const clap_plugin_gui_t,
    render_ext: *const clap_plugin_render_t,
    offline_render: bool,
    gui_created: bool,
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    native_ui: Option<NativePluginWindow>,
    activated: bool,
    processing: bool,
    max_block_frames: usize,
    params: Vec<PluginParamDescriptor>,
    param_cookies: BTreeMap<u32, *mut c_void>,
    pending_params: BTreeMap<u32, f64>,
    in_left: Vec<f32>,
    in_right: Vec<f32>,
    out_left: Vec<f32>,
    out_right: Vec<f32>,
}

// SAFETY: `ClapInstance` owns its plugin pointer & DSO lease exclusively
// and is synchronized behind `Mutex<HostRack>`.
unsafe impl Send for ClapInstance {}

impl ClapInstance {
    pub fn new(descriptor: &PluginDescriptor) -> Result<Self, String> {
        let clap_path = descriptor
            .path
            .as_deref()
            .ok_or_else(|| format!("missing CLAP bundle path for {}", descriptor.name))?;
        let lease = ClapDsoLease::acquire(clap_path)?;
        let entry_ptr = lease.entry_ptr;
        // SAFETY: `lease` keeps the DSO loaded & initialized; on `from_entry` error,
        // `lease` drops and calls `entry.deinit()` on 1->0.
        Self::from_entry(descriptor, Some(lease), unsafe { &*entry_ptr })
    }

    /// Instantiate directly from an in-process `clap_plugin_entry_t` (also used
    /// by unit tests to exercise the complete CLAP 1.2 C ABI without external files).
    pub(crate) fn from_entry(
        descriptor: &PluginDescriptor,
        dso_lease: Option<ClapDsoLease>,
        entry: &clap_plugin_entry_t,
    ) -> Result<Self, String> {
        let raw_id = descriptor
            .id
            .strip_prefix("clap:")
            .unwrap_or(&descriptor.id);
        let id_cstr =
            CString::new(raw_id).map_err(|_| "CLAP plugin id contains interior NUL".to_string())?;
        let get_factory = entry
            .get_factory
            .ok_or_else(|| "CLAP entry missing get_factory".to_string())?;
        let factory_ptr =
            unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) } as *const clap_plugin_factory_t;
        if factory_ptr.is_null() {
            return Err("CLAP bundle has no clap.plugin-factory".into());
        }
        let factory = unsafe { &*factory_ptr };
        let create_plugin = factory
            .create_plugin
            .ok_or_else(|| "CLAP factory missing create_plugin".to_string())?;

        // Allocated after `dso_lease` so on any error path `host_alloc` drops BEFORE `dso_lease`.
        let host_alloc = ClapHostAlloc::new();
        let plugin_ptr = unsafe { create_plugin(factory_ptr, host_alloc.host, id_cstr.as_ptr()) };
        if plugin_ptr.is_null() {
            return Err(format!("CLAP create_plugin failed for {}", descriptor.name));
        }
        let plugin = unsafe { &*plugin_ptr };
        if let Some(init) = plugin.init {
            if !unsafe { init(plugin_ptr) } {
                if let Some(destroy) = plugin.destroy {
                    unsafe { destroy(plugin_ptr) };
                }
                return Err(format!("CLAP plugin.init failed for {}", descriptor.name));
            }
        }

        let params_ext = plugin.get_extension.map_or(ptr::null(), |f| unsafe {
            f(plugin_ptr, CLAP_EXT_PARAMS.as_ptr())
        }) as *const clap_plugin_params_t;
        let state_ext = plugin.get_extension.map_or(ptr::null(), |f| unsafe {
            f(plugin_ptr, CLAP_EXT_STATE.as_ptr())
        }) as *const clap_plugin_state_t;
        let gui_ext = plugin.get_extension.map_or(ptr::null(), |f| unsafe {
            f(plugin_ptr, CLAP_EXT_GUI.as_ptr())
        }) as *const clap_plugin_gui_t;
        let render_ext = plugin.get_extension.map_or(ptr::null(), |f| unsafe {
            f(plugin_ptr, CLAP_EXT_RENDER.as_ptr())
        }) as *const clap_plugin_render_t;

        let (host_state, host) = host_alloc.into_raw();
        let mut inst = Self {
            descriptor: descriptor.clone(),
            dso_lease,
            host_state,
            host,
            plugin: plugin_ptr,
            params_ext,
            state_ext,
            gui_ext,
            render_ext,
            offline_render: false,
            gui_created: false,
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            native_ui: None,
            activated: false,
            processing: false,
            max_block_frames: 512,
            params: Vec::new(),
            param_cookies: BTreeMap::new(),
            pending_params: BTreeMap::new(),
            in_left: vec![0.0; 2_048],
            in_right: vec![0.0; 2_048],
            out_left: vec![0.0; 2_048],
            out_right: vec![0.0; 2_048],
        };
        inst.discover_parameters();
        Ok(inst)
    }

    fn host_state(&self) -> &ClapHostState {
        // SAFETY: `self.host_state` stays valid for the lifetime of `self` and
        // is freed only in `Drop` after `plugin.destroy()`.
        unsafe { &*self.host_state }
    }

    fn queue_pending_param(&mut self, param_id: u32, value: f64) {
        if self.pending_params.contains_key(&param_id)
            || self.pending_params.len() < MAX_PENDING_PARAMS
        {
            self.pending_params.insert(param_id, value);
        }
    }

    fn flush_params_now(&mut self, extra: Option<(u32, f64)>) -> bool {
        if self.params_ext.is_null() {
            return false;
        }
        let ext = unsafe { &*self.params_ext };
        let Some(flush) = ext.flush else {
            return false;
        };
        if let Some((param_id, value)) = extra {
            self.queue_pending_param(param_id, value);
        }
        let queued = std::mem::take(&mut self.pending_params);
        let mut evs = Vec::with_capacity(queued.len());
        for (param_id, value) in queued {
            let cookie = self
                .param_cookies
                .get(&param_id)
                .copied()
                .unwrap_or(ptr::null_mut());
            evs.push(QueuedEvent::Param(clap_event_param_value_t {
                header: clap_event_header_t {
                    size: size_of::<clap_event_param_value_t>() as u32,
                    time: 0,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    type_: CLAP_EVENT_PARAM_VALUE,
                    flags: 0,
                },
                param_id,
                cookie,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
                value,
            }));
        }
        let in_events = clap_input_events_t {
            ctx: (&evs as *const Vec<QueuedEvent>) as *mut c_void,
            size: Some(input_events_size),
            get: Some(input_events_get),
        };
        let out_events = clap_output_events_t {
            ctx: ptr::null_mut(),
            try_push: Some(output_events_try_push),
        };
        unsafe { flush(self.plugin, &in_events, &out_events) };
        true
    }

    fn discover_parameters(&mut self) {
        self.params.clear();
        self.param_cookies.clear();
        if self.params_ext.is_null() {
            return;
        }
        let ext = unsafe { &*self.params_ext };
        let count = ext.count.map_or(0, |f| unsafe { f(self.plugin) });
        for idx in 0..count {
            let mut info: clap_param_info_t = unsafe { std::mem::zeroed() };
            let ok = ext
                .get_info
                .is_some_and(|f| unsafe { f(self.plugin, idx, &mut info) });
            if !ok {
                continue;
            }
            if (info.flags & (CLAP_PARAM_IS_READONLY | CLAP_PARAM_IS_HIDDEN)) != 0 {
                continue;
            }
            if !info.min_value.is_finite()
                || !info.max_value.is_finite()
                || info.max_value <= info.min_value
            {
                continue;
            }
            let name = cstr_fixed(&info.name);
            let min = info.min_value as f32;
            let max = info.max_value as f32;
            let default = (info.default_value as f32).clamp(min, max);
            self.param_cookies.insert(info.id, info.cookie);
            self.params.push(PluginParamDescriptor {
                id: info.id,
                name: if name.is_empty() {
                    format!("Param {}", info.id)
                } else {
                    name
                },
                unit_label: String::new(),
                min,
                max,
                default,
                logarithmic: false,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_clap_process_chunk(
        &mut self,
        start_frame: u64,
        tempo_bpm: f64,
        frames: usize,
        note_events: &[HostNoteEvent],
        cc_events: &[HostMidiCc],
        pitch_bends: &[super::HostMidiPitchBend],
        has_audio_in: bool,
    ) {
        if !self.activated || frames == 0 {
            return;
        }
        debug_assert!(frames <= self.max_block_frames);
        if self.out_left.len() < frames {
            self.out_left.resize(frames, 0.0);
            self.out_right.resize(frames, 0.0);
        }
        self.out_left[..frames].fill(0.0);
        self.out_right[..frames].fill(0.0);

        let queued_params = std::mem::take(&mut self.pending_params);
        let mut events = Vec::with_capacity(
            note_events.len() + cc_events.len() + pitch_bends.len() + queued_params.len(),
        );
        for (param_id, value) in queued_params {
            let cookie = self
                .param_cookies
                .get(&param_id)
                .copied()
                .unwrap_or(ptr::null_mut());
            events.push(QueuedEvent::Param(clap_event_param_value_t {
                header: clap_event_header_t {
                    size: size_of::<clap_event_param_value_t>() as u32,
                    time: 0,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    type_: CLAP_EVENT_PARAM_VALUE,
                    flags: 0,
                },
                param_id,
                cookie,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
                value,
            }));
        }
        let max_offset = frames.saturating_sub(1);
        for cc in cc_events {
            let clamped_time = u32::try_from(cc.frame_offset.min(max_offset)).unwrap_or(u32::MAX);
            events.push(QueuedEvent::Midi(clap_event_midi_t {
                header: clap_event_header_t {
                    size: size_of::<clap_event_midi_t>() as u32,
                    time: clamped_time,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    type_: CLAP_EVENT_MIDI,
                    flags: 0,
                },
                port_index: 0,
                data: [0xB0, cc.cc.min(127), cc.value.min(127)],
            }));
        }
        for pb in pitch_bends {
            let clamped_time = u32::try_from(pb.frame_offset.min(max_offset)).unwrap_or(u32::MAX);
            let val = pb.value.min(16383);
            events.push(QueuedEvent::Midi(clap_event_midi_t {
                header: clap_event_header_t {
                    size: size_of::<clap_event_midi_t>() as u32,
                    time: clamped_time,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    type_: CLAP_EVENT_MIDI,
                    flags: 0,
                },
                port_index: 0,
                data: [0xE0, (val & 0x7F) as u8, ((val >> 7) & 0x7F) as u8],
            }));
        }
        for ev in note_events {
            let clamped_time = u32::try_from(ev.frame_offset.min(max_offset)).unwrap_or(u32::MAX);
            let clamped_key = i16::from(ev.midi_note.min(127));
            let clamped_vel = if ev.velocity.is_finite() {
                f64::from(ev.velocity.clamp(0.0, 1.0))
            } else {
                0.0
            };
            events.push(QueuedEvent::Note(clap_event_note_t {
                header: clap_event_header_t {
                    size: size_of::<clap_event_note_t>() as u32,
                    time: clamped_time,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    type_: if ev.is_note_on {
                        CLAP_EVENT_NOTE_ON
                    } else {
                        CLAP_EVENT_NOTE_OFF
                    },
                    flags: 0,
                },
                note_id: -1,
                port_index: 0,
                channel: 0,
                key: clamped_key,
                velocity: clamped_vel,
            }));
        }
        events.sort_by_key(QueuedEvent::sort_key);

        let in_events = clap_input_events_t {
            ctx: (&events as *const Vec<QueuedEvent>) as *mut c_void,
            size: Some(input_events_size),
            get: Some(input_events_get),
        };
        let out_events = clap_output_events_t {
            ctx: ptr::null_mut(),
            try_push: Some(output_events_try_push),
        };
        let transport = clap_event_transport_t {
            header: clap_event_header_t {
                size: size_of::<clap_event_transport_t>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_TRANSPORT,
                flags: 0,
            },
            flags: CLAP_TRANSPORT_HAS_TEMPO | CLAP_TRANSPORT_IS_PLAYING,
            song_pos_beats: 0,
            song_pos_seconds: 0,
            tempo: tempo_bpm,
            tempo_inc: 0.0,
            loop_start_beats: 0,
            loop_end_beats: 0,
            loop_start_seconds: 0,
            loop_end_seconds: 0,
            bar_start: 0,
            bar_number: 0,
            tsig_num: 4,
            tsig_denom: 4,
        };

        let mut in_ptrs = [self.in_left.as_mut_ptr(), self.in_right.as_mut_ptr()];
        let mut out_ptrs = [self.out_left.as_mut_ptr(), self.out_right.as_mut_ptr()];
        let audio_in = clap_audio_buffer_t {
            data32: in_ptrs.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        };
        let mut audio_out = clap_audio_buffer_t {
            data32: out_ptrs.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        };
        let proc_data = clap_process_t {
            steady_time: start_frame as i64,
            frames_count: frames as u32,
            transport: &transport,
            audio_inputs: if has_audio_in { &audio_in } else { ptr::null() },
            audio_outputs: &mut audio_out,
            audio_inputs_count: u32::from(has_audio_in),
            audio_outputs_count: 1,
            in_events: &in_events,
            out_events: &out_events,
        };

        let plugin = unsafe { &*self.plugin };
        if let Some(process) = plugin.process {
            let _ = unsafe { process(self.plugin, &proc_data) };
        }
    }
}

impl PluginInstance for ClapInstance {
    fn descriptor(&self) -> &PluginDescriptor {
        &self.descriptor
    }

    fn activate(&mut self, sample_rate: f64, max_block_frames: usize) -> Result<(), String> {
        let plugin = unsafe { &*self.plugin };
        if self.processing {
            if let Some(stop) = plugin.stop_processing {
                unsafe { stop(self.plugin) };
            }
            self.processing = false;
        }
        if self.activated {
            if let Some(deact) = plugin.deactivate {
                unsafe { deact(self.plugin) };
            }
            self.activated = false;
        }
        let max_f = max_block_frames.max(64);
        if self.in_left.len() < max_f {
            self.in_left.resize(max_f, 0.0);
            self.in_right.resize(max_f, 0.0);
            self.out_left.resize(max_f, 0.0);
            self.out_right.resize(max_f, 0.0);
        }
        if let Some(act) = plugin.activate {
            if !unsafe { act(self.plugin, sample_rate, 1, max_f as u32) } {
                return Err(format!("CLAP activate failed for {}", self.descriptor.name));
            }
        }
        self.max_block_frames = max_f;
        self.activated = true;
        if self.offline_render && !self.render_ext.is_null() {
            let ext = unsafe { &*self.render_ext };
            if let Some(set) = ext.set {
                unsafe {
                    let _ = set(self.plugin, CLAP_RENDER_OFFLINE);
                }
            }
        }
        if let Some(start) = plugin.start_processing {
            self.processing = unsafe { start(self.plugin) };
        }
        Ok(())
    }

    fn set_offline_render(&mut self, offline: bool) {
        self.offline_render = offline;
        if self.render_ext.is_null() {
            return;
        }
        let plugin = unsafe { &*self.plugin };
        let was_processing = self.processing;
        if was_processing {
            if let Some(stop) = plugin.stop_processing {
                unsafe { stop(self.plugin) };
            }
            self.processing = false;
        }
        let ext = unsafe { &*self.render_ext };
        if let Some(set) = ext.set {
            let mode = if offline {
                CLAP_RENDER_OFFLINE
            } else {
                CLAP_RENDER_REALTIME
            };
            unsafe {
                let _ = set(self.plugin, mode);
            }
        }
        if was_processing {
            if let Some(start) = plugin.start_processing {
                self.processing = unsafe { start(self.plugin) };
            }
        }
    }

    fn reset(&mut self) {
        if !self.activated {
            return;
        }
        let plugin = unsafe { &*self.plugin };
        if let Some(reset) = plugin.reset {
            unsafe { reset(self.plugin) };
        }
    }

    fn params(&self) -> &[PluginParamDescriptor] {
        &self.params
    }

    fn get_param(&self, param_id: u32) -> Option<f32> {
        if let Some(&pending) = self.pending_params.get(&param_id) {
            if pending.is_finite() {
                return Some(pending as f32);
            }
        }
        if self.params_ext.is_null() {
            return None;
        }
        let ext = unsafe { &*self.params_ext };
        let mut val: f64 = 0.0;
        let ok = ext
            .get_value
            .is_some_and(|f| unsafe { f(self.plugin, param_id, &mut val) });
        (ok && val.is_finite()).then_some(val as f32)
    }

    fn set_param(&mut self, param_id: u32, value: f32) {
        if !value.is_finite() {
            return;
        }
        let val = f64::from(value);
        // Per CLAP 1.2 `ext/params.h`, `flush()` must NOT be invoked from the UI
        // thread while the plugin is active and processing; queue for `process()`.
        if (self.activated && self.processing) || !self.flush_params_now(Some((param_id, val))) {
            self.queue_pending_param(param_id, val);
        }
    }

    fn process_instrument(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        channels: usize,
        out: &mut [f64],
    ) {
        self.process_instrument_with_cc(ctx, events, &[], channels, out);
    }

    fn process_instrument_with_cc(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        cc_events: &[HostMidiCc],
        channels: usize,
        out: &mut [f64],
    ) {
        self.process_instrument_with_midi(ctx, events, cc_events, &[], channels, out);
    }

    fn process_instrument_with_midi(
        &mut self,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        cc_events: &[HostMidiCc],
        pitch_bends: &[super::HostMidiPitchBend],
        channels: usize,
        out: &mut [f64],
    ) {
        if channels == 0 || ctx.frames == 0 {
            return;
        }
        let total_frames = ctx.frames.min(out.len() / channels);
        if total_frames == 0 {
            return;
        }
        if !self.activated {
            out[..total_frames * channels].fill(0.0);
            return;
        }
        let max_chunk = self.max_block_frames.max(1);
        let max_offset = total_frames.saturating_sub(1);
        let mut offset = 0usize;
        let mut chunk_notes = Vec::new();
        let mut chunk_ccs = Vec::new();
        let mut chunk_pbs = Vec::new();
        while offset < total_frames {
            let chunk = (total_frames - offset).min(max_chunk);
            chunk_notes.clear();
            for ev in events {
                let clamped = ev.frame_offset.min(max_offset);
                if clamped >= offset && clamped < offset + chunk {
                    let mut shifted = *ev;
                    shifted.frame_offset = clamped - offset;
                    chunk_notes.push(shifted);
                }
            }
            chunk_ccs.clear();
            for cc in cc_events {
                let clamped = cc.frame_offset.min(max_offset);
                if clamped >= offset && clamped < offset + chunk {
                    let mut shifted = *cc;
                    shifted.frame_offset = clamped - offset;
                    chunk_ccs.push(shifted);
                }
            }
            chunk_pbs.clear();
            for pb in pitch_bends {
                let clamped = pb.frame_offset.min(max_offset);
                if clamped >= offset && clamped < offset + chunk {
                    let mut shifted = *pb;
                    shifted.frame_offset = clamped - offset;
                    chunk_pbs.push(shifted);
                }
            }
            self.run_clap_process_chunk(
                ctx.start_frame + offset as u64,
                ctx.tempo_bpm,
                chunk,
                &chunk_notes,
                &chunk_ccs,
                &chunk_pbs,
                false,
            );
            for i in 0..chunk {
                let l = sanitize_sample(f64::from(self.out_left[i]));
                let r = sanitize_sample(f64::from(self.out_right[i]));
                let dst_frame = offset + i;
                if channels == 1 {
                    out[dst_frame] = 0.5 * (l + r);
                } else {
                    out[dst_frame * channels] = l;
                    out[dst_frame * channels + 1] = r;
                    for c in 2..channels {
                        out[dst_frame * channels + c] = 0.0;
                    }
                }
            }
            offset += chunk;
        }
    }

    fn process_effect(&mut self, ctx: HostBlockContext, channels: usize, io: &mut [f64]) {
        if channels == 0 || ctx.frames == 0 {
            return;
        }
        let total_frames = ctx.frames.min(io.len() / channels);
        if total_frames == 0 || !self.activated {
            return;
        }
        let max_chunk = self.max_block_frames.max(1);
        if self.in_left.len() < max_chunk {
            self.in_left.resize(max_chunk, 0.0);
            self.in_right.resize(max_chunk, 0.0);
        }
        let mut offset = 0usize;
        while offset < total_frames {
            let chunk = (total_frames - offset).min(max_chunk);
            for i in 0..chunk {
                let src_frame = offset + i;
                let l = io[src_frame * channels] as f32;
                let r = if channels >= 2 {
                    io[src_frame * channels + 1] as f32
                } else {
                    l
                };
                self.in_left[i] = l;
                self.in_right[i] = r;
            }
            self.run_clap_process_chunk(
                ctx.start_frame + offset as u64,
                ctx.tempo_bpm,
                chunk,
                &[],
                &[],
                &[],
                true,
            );
            for i in 0..chunk {
                let l = sanitize_sample(f64::from(self.out_left[i]));
                let r = sanitize_sample(f64::from(self.out_right[i]));
                let dst_frame = offset + i;
                if channels == 1 {
                    io[dst_frame] = 0.5 * (l + r);
                } else {
                    io[dst_frame * channels] = l;
                    io[dst_frame * channels + 1] = r;
                }
            }
            offset += chunk;
        }
    }

    fn save_state(&self) -> Result<Vec<u8>, String> {
        if self.state_ext.is_null() {
            return Ok(Vec::new());
        }
        let ext = unsafe { &*self.state_ext };
        let Some(save) = ext.save else {
            return Ok(Vec::new());
        };
        let mut bytes = Vec::new();
        let ostream = clap_ostream_t {
            ctx: (&mut bytes as *mut Vec<u8>) as *mut c_void,
            write: Some(ostream_write),
        };
        if !unsafe { save(self.plugin, &ostream) } {
            return Err(format!(
                "CLAP state.save failed for {}",
                self.descriptor.name
            ));
        }
        Ok(bytes)
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() || self.state_ext.is_null() {
            return Ok(());
        }
        let ext = unsafe { &*self.state_ext };
        let Some(load) = ext.load else {
            return Ok(());
        };
        let mut cursor = ReadCursor { bytes, pos: 0 };
        let istream = clap_istream_t {
            ctx: (&mut cursor as *mut ReadCursor<'_>) as *mut c_void,
            read: Some(istream_read),
        };
        if !unsafe { load(self.plugin, &istream) } {
            return Err(format!(
                "CLAP state.load failed for {}",
                self.descriptor.name
            ));
        }
        self.pending_params.clear();
        Ok(())
    }

    fn has_native_ui(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            if self.gui_ext.is_null() {
                return false;
            }
            let api = platform_clap_window_api().as_ptr();
            let gui = unsafe { &*self.gui_ext };
            gui.is_api_supported
                .is_some_and(|f| unsafe { f(self.plugin, api, false) || f(self.plugin, api, true) })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            false
        }
    }

    fn is_native_ui_open(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            self.gui_created
                && self
                    .native_ui
                    .as_ref()
                    .is_none_or(NativePluginWindow::is_visible)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            false
        }
    }

    fn open_native_ui(&mut self, title: &str) -> Result<(), String> {
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = title;
            Err("CLAP native UI is supported on macOS, Windows, and Linux X11".into())
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            if self.gui_ext.is_null() {
                return Err(format!(
                    "{} does not expose a CLAP GUI extension",
                    self.descriptor.name
                ));
            }
            if self.gui_created {
                if let Some(win) = &self.native_ui {
                    if win.is_visible() {
                        win.show();
                        return Ok(());
                    }
                }
                self.close_native_ui();
            }

            let api = platform_clap_window_api().as_ptr();
            let gui = unsafe { &*self.gui_ext };
            let supports_embedded = gui
                .is_api_supported
                .is_some_and(|f| unsafe { f(self.plugin, api, false) });
            let supports_floating = !supports_embedded
                && gui
                    .is_api_supported
                    .is_some_and(|f| unsafe { f(self.plugin, api, true) });
            if !supports_embedded && !supports_floating {
                return Err(format!(
                    "{} does not support native CLAP GUI on this platform",
                    self.descriptor.name
                ));
            }

            let Some(create_fn) = gui.create else {
                return Err("CLAP GUI missing create()".into());
            };
            if !unsafe { create_fn(self.plugin, api, supports_floating) } {
                return Err(format!(
                    "CLAP gui.create failed for {}",
                    self.descriptor.name
                ));
            }
            self.gui_created = true;
            self.host_state().gui_closed.store(false, Ordering::Release);

            if supports_embedded {
                let mut w: u32 = 800;
                let mut h: u32 = 520;
                if let Some(get_size) = gui.get_size {
                    let mut gw = 0u32;
                    let mut gh = 0u32;
                    if unsafe { get_size(self.plugin, &mut gw, &mut gh) } && gw >= 100 && gh >= 80 {
                        w = gw;
                        h = gh;
                    }
                }
                let resizable = gui.can_resize.is_some_and(|f| unsafe { f(self.plugin) });
                let win =
                    match NativePluginWindow::new(title, f64::from(w), f64::from(h), resizable) {
                        Ok(win) => win,
                        Err(err) => {
                            self.close_native_ui();
                            return Err(err);
                        }
                    };
                let clap_win = clap_window_t {
                    api,
                    ptr: win.content_view(),
                };
                let attached = gui
                    .set_parent
                    .is_some_and(|f| unsafe { f(self.plugin, &clap_win) });
                if !attached {
                    self.close_native_ui();
                    return Err(format!(
                        "CLAP gui.set_parent failed for {}",
                        self.descriptor.name
                    ));
                }
                if let Some(show) = gui.show {
                    let _ = unsafe { show(self.plugin) };
                }
                win.show();
                self.native_ui = Some(win);
            } else {
                if let Some(suggest) = gui.suggest_title {
                    if let Ok(c_title) = CString::new(title) {
                        unsafe { suggest(self.plugin, c_title.as_ptr()) };
                    }
                }
                if let Some(show) = gui.show {
                    let _ = unsafe { show(self.plugin) };
                }
            }
            Ok(())
        }
    }

    fn close_native_ui(&mut self) {
        if self.gui_created && !self.gui_ext.is_null() {
            let gui = unsafe { &*self.gui_ext };
            if let Some(hide) = gui.hide {
                let _ = unsafe { hide(self.plugin) };
            }
            if let Some(destroy) = gui.destroy {
                unsafe { destroy(self.plugin) };
            }
            self.gui_created = false;
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if let Some(mut win) = self.native_ui.take() {
            win.close();
        }
        self.host_state().gui_closed.store(false, Ordering::Release);
    }

    fn poll_main_thread(&mut self) -> bool {
        let mut changed = false;
        if self
            .host_state()
            .callback_requested
            .swap(false, Ordering::AcqRel)
            && !self.plugin.is_null()
        {
            let plugin = unsafe { &*self.plugin };
            if let Some(on_main) = plugin.on_main_thread {
                unsafe { on_main(self.plugin) };
            }
        }
        if self
            .host_state()
            .flush_requested
            .swap(false, Ordering::AcqRel)
        {
            // Per CLAP 1.2 `ext/params.h`, only call `flush()` from the main thread
            // when the plugin is not actively processing on the audio thread.
            if !(self.activated && self.processing) {
                let _ = self.flush_params_now(None);
            }
            changed = true;
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            if let Some(win) = &mut self.native_ui {
                win.pump_events();
            }
            if let Ok(mut guard) = self.host_state().pending_resize.lock() {
                if let Some((w, h)) = guard.take() {
                    if let Some(win) = &self.native_ui {
                        win.set_content_size(f64::from(w), f64::from(h));
                        if !self.gui_ext.is_null() {
                            let gui = unsafe { &*self.gui_ext };
                            if let Some(set_size) = gui.set_size {
                                let _ = unsafe { set_size(self.plugin, w, h) };
                            }
                        }
                    }
                }
            }
            if self.gui_created {
                let closed_by_plugin = self.host_state().gui_closed.swap(false, Ordering::AcqRel);
                let closed_by_user = self.native_ui.as_ref().is_some_and(|w| !w.is_visible());
                if closed_by_plugin || closed_by_user {
                    self.close_native_ui();
                    changed = true;
                }
            }
        }
        changed
    }
}

impl Drop for ClapInstance {
    fn drop(&mut self) {
        self.close_native_ui();
        if !self.plugin.is_null() {
            let plugin = unsafe { &*self.plugin };
            if self.processing {
                if let Some(stop) = plugin.stop_processing {
                    unsafe { stop(self.plugin) };
                }
                self.processing = false;
            }
            if self.activated {
                if let Some(deact) = plugin.deactivate {
                    unsafe { deact(self.plugin) };
                }
                self.activated = false;
            }
            if let Some(destroy) = plugin.destroy {
                unsafe { destroy(self.plugin) };
            }
            self.plugin = ptr::null();
        }
        // Free `host` and `host_state` strictly AFTER `plugin.destroy()`.
        if !self.host.is_null() {
            unsafe {
                drop(Box::from_raw(self.host));
            }
            self.host = ptr::null_mut();
        }
        if !self.host_state.is_null() {
            unsafe {
                drop(Box::from_raw(self.host_state));
            }
            self.host_state = ptr::null_mut();
        }
        // Release the process-wide DSO lease last (`entry.deinit()` on 1->0, then dlclose).
        let _ = self.dso_lease.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockGainState {
        gain: f64,
    }

    struct SyncWrap<T>(T);
    unsafe impl<T> Sync for SyncWrap<T> {}

    static MOCK_FEATURES: SyncWrap<[*const c_char; 2]> =
        SyncWrap([c"audio-effect".as_ptr(), ptr::null()]);
    static MOCK_DESC: SyncWrap<clap_plugin_descriptor_t> = SyncWrap(clap_plugin_descriptor_t {
        clap_version: CLAP_VERSION_INIT,
        id: c"com.maac.test.gain".as_ptr(),
        name: c"Mock CLAP Gain".as_ptr(),
        vendor: c"MaaC Test".as_ptr(),
        url: ptr::null(),
        manual_url: ptr::null(),
        support_url: ptr::null(),
        version: c"1.0".as_ptr(),
        description: ptr::null(),
        features: MOCK_FEATURES.0.as_ptr(),
    });

    unsafe extern "C" fn mock_params_count(_: *const clap_plugin_t) -> u32 {
        1
    }
    unsafe extern "C" fn mock_params_info(
        _: *const clap_plugin_t,
        index: u32,
        out: *mut clap_param_info_t,
    ) -> bool {
        if index != 0 {
            return false;
        }
        let info = &mut *out;
        *info = std::mem::zeroed();
        info.id = 42;
        for (i, b) in b"Gain\0".iter().enumerate() {
            info.name[i] = *b as c_char;
        }
        info.min_value = 0.0;
        info.max_value = 2.0;
        info.default_value = 1.0;
        true
    }
    unsafe extern "C" fn mock_params_get(
        plugin: *const clap_plugin_t,
        id: clap_id,
        out: *mut f64,
    ) -> bool {
        if id != 42 {
            return false;
        }
        let st = &*((*plugin).plugin_data as *const MockGainState);
        *out = st.gain;
        true
    }
    unsafe extern "C" fn mock_params_flush(
        plugin: *const clap_plugin_t,
        in_events: *const clap_input_events_t,
        _: *const clap_output_events_t,
    ) {
        let st = &mut *((*plugin).plugin_data as *mut MockGainState);
        let n = ((*in_events).size.unwrap())(in_events);
        for i in 0..n {
            let hdr = ((*in_events).get.unwrap())(in_events, i);
            if (*hdr).type_ == CLAP_EVENT_PARAM_VALUE {
                let ev = &*(hdr as *const clap_event_param_value_t);
                if ev.param_id == 42 {
                    st.gain = ev.value;
                }
            }
        }
    }
    unsafe extern "C" fn mock_state_save(
        plugin: *const clap_plugin_t,
        stream: *const clap_ostream_t,
    ) -> bool {
        let st = &*((*plugin).plugin_data as *const MockGainState);
        let bytes = st.gain.to_le_bytes();
        ((*stream).write.unwrap())(stream, bytes.as_ptr() as *const c_void, 8) == 8
    }
    unsafe extern "C" fn mock_state_load(
        plugin: *const clap_plugin_t,
        stream: *const clap_istream_t,
    ) -> bool {
        let st = &mut *((*plugin).plugin_data as *mut MockGainState);
        let mut bytes = [0u8; 8];
        if ((*stream).read.unwrap())(stream, bytes.as_mut_ptr() as *mut c_void, 8) != 8 {
            return false;
        }
        st.gain = f64::from_le_bytes(bytes);
        true
    }

    static MOCK_PARAMS_EXT: clap_plugin_params_t = clap_plugin_params_t {
        count: Some(mock_params_count),
        get_info: Some(mock_params_info),
        get_value: Some(mock_params_get),
        value_to_text: None,
        text_to_value: None,
        flush: Some(mock_params_flush),
    };
    static MOCK_STATE_EXT: clap_plugin_state_t = clap_plugin_state_t {
        save: Some(mock_state_save),
        load: Some(mock_state_load),
    };

    unsafe extern "C" fn mock_init(_: *const clap_plugin_t) -> bool {
        true
    }
    unsafe extern "C" fn mock_destroy(plugin: *const clap_plugin_t) {
        let p = Box::from_raw(plugin as *mut clap_plugin_t);
        let _ = Box::from_raw(p.plugin_data as *mut MockGainState);
    }
    unsafe extern "C" fn mock_activate(_: *const clap_plugin_t, _: f64, _: u32, _: u32) -> bool {
        true
    }
    unsafe extern "C" fn mock_start(_: *const clap_plugin_t) -> bool {
        true
    }
    unsafe extern "C" fn mock_process(
        plugin: *const clap_plugin_t,
        proc: *const clap_process_t,
    ) -> i32 {
        let st = &mut *((*plugin).plugin_data as *mut MockGainState);
        mock_params_flush(plugin, (*proc).in_events, (*proc).out_events);
        let frames = (*proc).frames_count as usize;
        let in_buf = &*(*proc).audio_inputs;
        let out_buf = &mut *(*proc).audio_outputs;
        for ch in 0..2 {
            let src = std::slice::from_raw_parts(*in_buf.data32.add(ch), frames);
            let dst = std::slice::from_raw_parts_mut(*out_buf.data32.add(ch), frames);
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = (f64::from(s) * st.gain) as f32;
            }
        }
        CLAP_PROCESS_CONTINUE
    }
    unsafe extern "C" fn mock_get_ext(_: *const clap_plugin_t, id: *const c_char) -> *const c_void {
        let s = CStr::from_ptr(id);
        if s == CLAP_EXT_PARAMS {
            &MOCK_PARAMS_EXT as *const clap_plugin_params_t as *const c_void
        } else if s == CLAP_EXT_STATE {
            &MOCK_STATE_EXT as *const clap_plugin_state_t as *const c_void
        } else {
            ptr::null()
        }
    }

    unsafe extern "C" fn mock_factory_count(_: *const clap_plugin_factory_t) -> u32 {
        1
    }
    unsafe extern "C" fn mock_factory_desc(
        _: *const clap_plugin_factory_t,
        idx: u32,
    ) -> *const clap_plugin_descriptor_t {
        if idx == 0 {
            &MOCK_DESC.0
        } else {
            ptr::null()
        }
    }
    unsafe extern "C" fn mock_factory_create(
        _: *const clap_plugin_factory_t,
        _: *const clap_host_t,
        _: *const c_char,
    ) -> *const clap_plugin_t {
        let state = Box::into_raw(Box::new(MockGainState { gain: 1.0 }));
        let plugin = Box::new(clap_plugin_t {
            desc: &MOCK_DESC.0,
            plugin_data: state as *mut c_void,
            init: Some(mock_init),
            destroy: Some(mock_destroy),
            activate: Some(mock_activate),
            deactivate: None,
            start_processing: Some(mock_start),
            stop_processing: None,
            reset: None,
            process: Some(mock_process),
            get_extension: Some(mock_get_ext),
            on_main_thread: None,
        });
        Box::into_raw(plugin)
    }

    static MOCK_FACTORY: clap_plugin_factory_t = clap_plugin_factory_t {
        get_plugin_count: Some(mock_factory_count),
        get_plugin_descriptor: Some(mock_factory_desc),
        create_plugin: Some(mock_factory_create),
    };

    unsafe extern "C" fn mock_entry_factory(id: *const c_char) -> *const c_void {
        if CStr::from_ptr(id) == CLAP_PLUGIN_FACTORY_ID {
            &MOCK_FACTORY as *const clap_plugin_factory_t as *const c_void
        } else {
            ptr::null()
        }
    }

    #[test]
    fn clap_abi_lifecycle_params_audio_and_state_roundtrip() {
        let entry = clap_plugin_entry_t {
            clap_version: CLAP_VERSION_INIT,
            init: None,
            deinit: None,
            get_factory: Some(mock_entry_factory),
        };
        let desc = PluginDescriptor {
            id: "clap:com.maac.test.gain".into(),
            name: "Mock CLAP Gain".into(),
            vendor: "MaaC Test".into(),
            format: PluginFormat::Clap,
            kind: PluginKind::Effect,
            path: None,
        };
        let mut inst = ClapInstance::from_entry(&desc, None, &entry).expect("create CLAP");
        inst.activate(48_000.0, 512).expect("activate CLAP");
        assert_eq!(inst.params().len(), 1);
        assert_eq!(inst.params()[0].id, 42);
        assert_eq!(inst.get_param(42), Some(1.0));

        inst.set_param(42, 0.25);
        assert_eq!(inst.get_param(42), Some(0.25));

        let mut io = vec![0.8_f64; 64 * 2];
        let ctx = HostBlockContext {
            start_frame: 0,
            frames: 64,
            sample_rate_hz: 48_000.0,
            tempo_bpm: 120.0,
        };
        inst.process_effect(ctx, 2, &mut io);
        for s in &io {
            assert!(
                (*s - 0.2).abs() < 1e-5,
                "expected 0.8 * 0.25 = 0.2, got {s}"
            );
        }

        let state = inst.save_state().expect("save CLAP state");
        assert_eq!(state.len(), 8);
        let mut inst2 = ClapInstance::from_entry(&desc, None, &entry).expect("second CLAP");
        inst2.activate(48_000.0, 512).expect("activate second");
        inst2.load_state(&state).expect("load CLAP state");
        assert_eq!(inst2.get_param(42), Some(0.25));
    }

    #[test]
    fn classify_clap_features_guards_null_and_64_entry_cap() {
        assert_eq!(classify_clap_features(ptr::null()), PluginKind::Effect);

        let inst_feats = [
            c"audio-effect".as_ptr(),
            c"instrument".as_ptr(),
            ptr::null(),
        ];
        assert_eq!(
            classify_clap_features(inst_feats.as_ptr()),
            PluginKind::Instrument
        );

        // Exactly 64 non-NULL entries (no trailing NULL): must stop at i == 64 without OOB read.
        let full_effect = [c"audio-effect".as_ptr(); MAX_CLAP_FEATURES];
        assert_eq!(
            classify_clap_features(full_effect.as_ptr()),
            PluginKind::Effect
        );

        // Instrument in the 64th slot (index 63) is still detected.
        let mut last_slot_inst = [c"audio-effect".as_ptr(); MAX_CLAP_FEATURES];
        last_slot_inst[MAX_CLAP_FEATURES - 1] = c"synthesizer".as_ptr();
        assert_eq!(
            classify_clap_features(last_slot_inst.as_ptr()),
            PluginKind::Instrument
        );
    }

    #[test]
    fn dso_ref_table_inits_once_and_deinits_only_on_last_release() {
        let mut table: DsoRefTable<usize> = DsoRefTable::new();
        let path = PathBuf::from("/Library/Audio/Plug-Ins/CLAP/Mock.clap");
        let mut inits = 0usize;
        let mut deinits = 0usize;

        // Failed init leaves table empty and does not deinit.
        let err = table.acquire(path.clone(), |_| Err("init failed".into()), |&v| v);
        assert!(err.is_err());
        table.release(&path, |_| deinits += 1);
        assert_eq!(deinits, 0);

        // 0 -> 1 initializes once.
        let id1 = table
            .acquire(
                path.clone(),
                |_| {
                    inits += 1;
                    Ok(inits)
                },
                |&v| v,
            )
            .unwrap();
        assert_eq!(id1, 1);
        assert_eq!(inits, 1);

        // 1 -> 2 reuses existing DSO without calling init again.
        let id2 = table
            .acquire(
                path.clone(),
                |_| {
                    inits += 1;
                    Ok(inits)
                },
                |&v| v,
            )
            .unwrap();
        assert_eq!(id2, 1);
        assert_eq!(inits, 1);

        // 2 -> 1 must NOT deinit while live instance still holds ref.
        table.release(&path, |_| deinits += 1);
        assert_eq!(deinits, 0);

        // 1 -> 0 deinits exactly once.
        table.release(&path, |_| deinits += 1);
        assert_eq!(deinits, 1);

        // Re-acquiring after 1 -> 0 initializes fresh again.
        let id3 = table
            .acquire(
                path.clone(),
                |_| {
                    inits += 1;
                    Ok(inits)
                },
                |&v| v,
            )
            .unwrap();
        assert_eq!(id3, 2);
        assert_eq!(inits, 2);
    }

    #[test]
    fn clap_event_and_stream_callbacks_guard_null_ctx_and_oom() {
        // input_events null guards
        assert_eq!(unsafe { input_events_size(ptr::null()) }, 0);
        assert!(unsafe { input_events_get(ptr::null(), 0) }.is_null());
        let null_ctx_events = clap_input_events_t {
            ctx: ptr::null_mut(),
            size: Some(input_events_size),
            get: Some(input_events_get),
        };
        assert_eq!(unsafe { input_events_size(&null_ctx_events) }, 0);
        assert!(unsafe { input_events_get(&null_ctx_events, 0) }.is_null());

        // ostream_write null / zero / overflow / max-state-size guards
        let mut buf_vec: Vec<u8> = Vec::new();
        let valid_out = clap_ostream_t {
            ctx: (&mut buf_vec as *mut Vec<u8>) as *mut c_void,
            write: Some(ostream_write),
        };
        let null_ctx_out = clap_ostream_t {
            ctx: ptr::null_mut(),
            write: Some(ostream_write),
        };
        let payload = [1u8, 2, 3, 4];
        assert_eq!(
            unsafe { ostream_write(ptr::null(), payload.as_ptr() as *const c_void, 4) },
            -1
        );
        assert_eq!(
            unsafe { ostream_write(&null_ctx_out, payload.as_ptr() as *const c_void, 4) },
            -1
        );
        assert_eq!(unsafe { ostream_write(&valid_out, ptr::null(), 4) }, -1);
        assert_eq!(
            unsafe { ostream_write(&valid_out, payload.as_ptr() as *const c_void, 0) },
            0
        );
        assert_eq!(
            unsafe { ostream_write(&valid_out, payload.as_ptr() as *const c_void, u64::MAX) },
            -1
        );
        assert_eq!(
            unsafe {
                ostream_write(
                    &valid_out,
                    payload.as_ptr() as *const c_void,
                    (MAX_CLAP_STATE_BYTES + 1) as u64,
                )
            },
            -1
        );
        assert_eq!(
            unsafe { ostream_write(&valid_out, payload.as_ptr() as *const c_void, 4) },
            4
        );
        assert_eq!(buf_vec, payload);

        // istream_read null / zero / EOF guards
        let mut cursor = ReadCursor {
            bytes: &payload,
            pos: 0,
        };
        let valid_in = clap_istream_t {
            ctx: (&mut cursor as *mut ReadCursor<'_>) as *mut c_void,
            read: Some(istream_read),
        };
        let null_ctx_in = clap_istream_t {
            ctx: ptr::null_mut(),
            read: Some(istream_read),
        };
        let mut dst = [0u8; 8];
        assert_eq!(
            unsafe { istream_read(ptr::null(), dst.as_mut_ptr() as *mut c_void, 4) },
            -1
        );
        assert_eq!(
            unsafe { istream_read(&null_ctx_in, dst.as_mut_ptr() as *mut c_void, 4) },
            -1
        );
        assert_eq!(unsafe { istream_read(&valid_in, ptr::null_mut(), 4) }, -1);
        assert_eq!(
            unsafe { istream_read(&valid_in, dst.as_mut_ptr() as *mut c_void, 0) },
            0
        );
        assert_eq!(
            unsafe { istream_read(&valid_in, dst.as_mut_ptr() as *mut c_void, u64::MAX) },
            4
        );
        assert_eq!(&dst[..4], &payload);
        assert_eq!(
            unsafe { istream_read(&valid_in, dst.as_mut_ptr() as *mut c_void, 4) },
            0
        );
    }

    #[test]
    fn clap_chunking_transport_flag_clamping_nan_sanitization_and_flush_rules() {
        struct InspectState {
            host: *const clap_host_t,
            gain: f64,
            flush_calls: usize,
            param_events_in_process: usize,
            chunk_sizes: Vec<u32>,
            steady_times: Vec<i64>,
            transport_flags: Vec<u32>,
            received_notes: Vec<(u32, i16, f64)>,
            emit_non_finite: bool,
        }

        unsafe extern "C" fn insp_params_count(_: *const clap_plugin_t) -> u32 {
            1
        }
        unsafe extern "C" fn insp_params_info(
            _: *const clap_plugin_t,
            index: u32,
            out: *mut clap_param_info_t,
        ) -> bool {
            if index != 0 {
                return false;
            }
            let info = &mut *out;
            *info = std::mem::zeroed();
            info.id = 7;
            // Non-NUL 256-byte name to exercise bounded `cstr_fixed`.
            info.name = [b'P' as c_char; 256];
            info.min_value = 0.0;
            info.max_value = 2.0;
            info.default_value = 1.0;
            true
        }
        unsafe extern "C" fn insp_params_get(
            plugin: *const clap_plugin_t,
            id: clap_id,
            out: *mut f64,
        ) -> bool {
            if id != 7 {
                return false;
            }
            let st = &*((*plugin).plugin_data as *const InspectState);
            *out = st.gain;
            true
        }
        unsafe extern "C" fn insp_params_flush(
            plugin: *const clap_plugin_t,
            in_events: *const clap_input_events_t,
            _: *const clap_output_events_t,
        ) {
            let st = &mut *((*plugin).plugin_data as *mut InspectState);
            st.flush_calls += 1;
            let n = ((*in_events).size.unwrap())(in_events);
            for i in 0..n {
                let hdr = ((*in_events).get.unwrap())(in_events, i);
                if !hdr.is_null() && (*hdr).type_ == CLAP_EVENT_PARAM_VALUE {
                    let ev = &*(hdr as *const clap_event_param_value_t);
                    if ev.param_id == 7 {
                        st.gain = ev.value;
                    }
                }
            }
        }
        static INSP_PARAMS_EXT: clap_plugin_params_t = clap_plugin_params_t {
            count: Some(insp_params_count),
            get_info: Some(insp_params_info),
            get_value: Some(insp_params_get),
            value_to_text: None,
            text_to_value: None,
            flush: Some(insp_params_flush),
        };
        unsafe extern "C" fn insp_get_ext(
            _: *const clap_plugin_t,
            id: *const c_char,
        ) -> *const c_void {
            if CStr::from_ptr(id) == CLAP_EXT_PARAMS {
                &INSP_PARAMS_EXT as *const clap_plugin_params_t as *const c_void
            } else {
                ptr::null()
            }
        }
        unsafe extern "C" fn insp_process(
            plugin: *const clap_plugin_t,
            proc: *const clap_process_t,
        ) -> i32 {
            let st = &mut *((*plugin).plugin_data as *mut InspectState);
            // Exercise raw `host` pointer callback stability after `ClapInstance` moved.
            if let Some(req_cb) = (*st.host).request_callback {
                req_cb(st.host);
            }
            st.chunk_sizes.push((*proc).frames_count);
            st.steady_times.push((*proc).steady_time);
            if !(*proc).transport.is_null() {
                st.transport_flags.push((*(*proc).transport).flags);
            }
            let in_ev = (*proc).in_events;
            let n = ((*in_ev).size.unwrap())(in_ev);
            for i in 0..n {
                let hdr = ((*in_ev).get.unwrap())(in_ev, i);
                if hdr.is_null() {
                    continue;
                }
                if (*hdr).type_ == CLAP_EVENT_PARAM_VALUE {
                    let ev = &*(hdr as *const clap_event_param_value_t);
                    st.param_events_in_process += 1;
                    if ev.param_id == 7 {
                        st.gain = ev.value;
                    }
                } else if (*hdr).type_ == CLAP_EVENT_NOTE_ON || (*hdr).type_ == CLAP_EVENT_NOTE_OFF
                {
                    let ev = &*(hdr as *const clap_event_note_t);
                    st.received_notes
                        .push((ev.header.time, ev.key, ev.velocity));
                }
            }
            let frames = (*proc).frames_count as usize;
            let out_buf = &mut *(*proc).audio_outputs;
            for ch in 0..2 {
                let dst = std::slice::from_raw_parts_mut(*out_buf.data32.add(ch), frames);
                for (i, sample) in dst.iter_mut().enumerate() {
                    if st.emit_non_finite && i == 0 {
                        *sample = if ch == 0 { f32::NAN } else { f32::INFINITY };
                    } else if st.emit_non_finite && i == 1 {
                        *sample = f32::NEG_INFINITY;
                    } else {
                        *sample = st.gain as f32;
                    }
                }
            }
            CLAP_PROCESS_CONTINUE
        }
        unsafe extern "C" fn insp_destroy(plugin: *const clap_plugin_t) {
            let p = Box::from_raw(plugin as *mut clap_plugin_t);
            let st = Box::from_raw(p.plugin_data as *mut InspectState);
            // `host` must still be alive during `plugin.destroy()`.
            if let Some(req_cb) = (*st.host).request_callback {
                req_cb(st.host);
            }
        }
        unsafe extern "C" fn insp_create(
            _: *const clap_plugin_factory_t,
            host: *const clap_host_t,
            _: *const c_char,
        ) -> *const clap_plugin_t {
            let state = Box::into_raw(Box::new(InspectState {
                host,
                gain: 1.0,
                flush_calls: 0,
                param_events_in_process: 0,
                chunk_sizes: Vec::new(),
                steady_times: Vec::new(),
                transport_flags: Vec::new(),
                received_notes: Vec::new(),
                emit_non_finite: true,
            }));
            Box::into_raw(Box::new(clap_plugin_t {
                desc: &MOCK_DESC.0,
                plugin_data: state as *mut c_void,
                init: Some(mock_init),
                destroy: Some(insp_destroy),
                activate: Some(mock_activate),
                deactivate: None,
                start_processing: Some(mock_start),
                stop_processing: None,
                reset: None,
                process: Some(insp_process),
                get_extension: Some(insp_get_ext),
                on_main_thread: None,
            }))
        }
        static INSP_FACTORY: clap_plugin_factory_t = clap_plugin_factory_t {
            get_plugin_count: Some(mock_factory_count),
            get_plugin_descriptor: Some(mock_factory_desc),
            create_plugin: Some(insp_create),
        };
        unsafe extern "C" fn insp_entry_factory(id: *const c_char) -> *const c_void {
            if CStr::from_ptr(id) == CLAP_PLUGIN_FACTORY_ID {
                &INSP_FACTORY as *const clap_plugin_factory_t as *const c_void
            } else {
                ptr::null()
            }
        }

        let entry = clap_plugin_entry_t {
            clap_version: CLAP_VERSION_INIT,
            init: None,
            deinit: None,
            get_factory: Some(insp_entry_factory),
        };
        let desc = PluginDescriptor {
            id: "clap:com.maac.test.inspect".into(),
            name: "Inspect CLAP".into(),
            vendor: "MaaC Test".into(),
            format: PluginFormat::Clap,
            kind: PluginKind::Instrument,
            path: None,
        };
        let mut inst = ClapInstance::from_entry(&desc, None, &entry).expect("create inspect CLAP");
        assert_eq!(inst.params()[0].name.len(), 256);

        // 1) Before activate(): deactivated process_instrument returns silence even for 4096 frames
        //    (> default out_left capacity of 2048), and process_effect passes through safely.
        let mut big_inst_out = vec![1.0_f64; 4_096 * 2];
        inst.process_instrument(
            HostBlockContext {
                start_frame: 0,
                frames: 4_096,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 120.0,
            },
            &[],
            2,
            &mut big_inst_out,
        );
        assert!(big_inst_out.iter().all(|&s| s == 0.0));

        let mut big_fx_io = vec![0.42_f64; 4_096 * 2];
        inst.process_effect(
            HostBlockContext {
                start_frame: 0,
                frames: 4_096,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 120.0,
            },
            2,
            &mut big_fx_io,
        );
        assert!(big_fx_io.iter().all(|&s| (s - 0.42).abs() < 1e-12));

        // 2) Before activate(): set_param may flush immediately and must NOT queue a duplicate.
        inst.set_param(7, 0.5);
        assert_eq!(inst.get_param(7), Some(0.5));
        assert!(inst.pending_params.is_empty());
        let st_ref = unsafe { &*((*inst.plugin).plugin_data as *const InspectState) };
        assert_eq!(st_ref.flush_calls, 1);

        // 3) Activate with max_block_frames = 64 -> now activated && processing.
        inst.activate(48_000.0, 64).expect("activate 64");

        // Repeated set_param while active+processing must NOT call flush() and must deduplicate.
        inst.set_param(7, 0.3);
        inst.set_param(7, 0.75);
        assert_eq!(inst.get_param(7), Some(0.75));
        assert_eq!(inst.pending_params.len(), 1);
        // Even if plugin requested a flush, poll_main_thread must NOT call flush() while active+processing.
        inst.host_state()
            .flush_requested
            .store(true, Ordering::Release);
        assert!(inst.poll_main_thread());
        let st_ref = unsafe { &*((*inst.plugin).plugin_data as *const InspectState) };
        assert_eq!(
            st_ref.flush_calls, 1,
            "must not flush on UI thread while active+processing"
        );

        // 4) Process 150 frames (> max_block_frames 64) with out-of-range note & offset.
        let mut out = vec![0.0_f64; 150 * 2];
        let notes = [HostNoteEvent {
            frame_offset: 999, // clamps to 149 -> chunk 2 relative offset 149 - 128 = 21
            is_note_on: true,
            midi_note: 200, // clamps to 127
            velocity: 1.5,  // clamps to 1.0
            pitch_hz: 440.0,
        }];
        inst.process_instrument(
            HostBlockContext {
                start_frame: 10,
                frames: 150,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 120.0,
            },
            &notes,
            2,
            &mut out,
        );

        let st_ref = unsafe { &*((*inst.plugin).plugin_data as *const InspectState) };
        assert_eq!(st_ref.chunk_sizes, vec![64, 64, 22]);
        assert_eq!(st_ref.steady_times, vec![10, 74, 138]);
        assert_eq!(st_ref.param_events_in_process, 1);
        assert_eq!(st_ref.received_notes, vec![(21, 127, 1.0)]);
        for &flags in &st_ref.transport_flags {
            assert_ne!(flags & CLAP_TRANSPORT_IS_PLAYING, 0);
            assert_eq!(flags & CLAP_TRANSPORT_IS_RECORDING, 0);
        }

        // Non-finite samples (NaN, +Inf, -Inf) emitted by plugin at chunk frames 0..2 are sanitized to 0.0.
        assert!(out.iter().all(|s| s.is_finite()));
        assert_eq!(out[0], 0.0);
        assert_eq!(out[1], 0.0);
        assert_eq!(out[2], 0.0);
        assert_eq!(out[3], 0.0);
        assert!((out[4] - 0.75).abs() < 1e-5);
    }
}
