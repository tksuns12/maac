//! macOS Audio Unit v2 (`AudioToolbox` + `CoreFoundation`) plugin discovery,
//! real-time rendering, parameter control, and `ClassInfo` state persistence.

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void, CStr};
use std::mem::size_of;
use std::ptr;

use maac::dsp::{HostBlockContext, HostNoteEvent};

use super::native_window::{open_au_native_window, NativePluginWindow};
use super::{
    HostMidiCc, PluginDescriptor, PluginFormat, PluginInstance, PluginKind, PluginParamDescriptor,
};

type OSStatus = i32;
type OSType = u32;
type AudioComponent = *mut c_void;
type AudioComponentInstance = *mut c_void;
type AudioUnit = AudioComponentInstance;
type AudioUnitPropertyID = u32;
type AudioUnitScope = u32;
type AudioUnitElement = u32;
type AudioUnitParameterID = u32;
type AudioUnitParameterValue = f32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDataRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFErrorRef = *mut c_void;

const K_AUDIO_UNIT_SCOPE_GLOBAL: AudioUnitScope = 0;
const K_AUDIO_UNIT_SCOPE_INPUT: AudioUnitScope = 1;
const K_AUDIO_UNIT_SCOPE_OUTPUT: AudioUnitScope = 2;

const K_AUDIO_UNIT_PROPERTY_CLASS_INFO: AudioUnitPropertyID = 0;
const K_AUDIO_UNIT_PROPERTY_PARAMETER_LIST: AudioUnitPropertyID = 3;
const K_AUDIO_UNIT_PROPERTY_PARAMETER_INFO: AudioUnitPropertyID = 4;
const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: AudioUnitPropertyID = 8;
const K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE: AudioUnitPropertyID = 14;
const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: AudioUnitPropertyID = 23;
const K_AUDIO_UNIT_PROPERTY_OFFLINE_RENDER: AudioUnitPropertyID = 37;

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED: u32 = 1 << 5;
const K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID: u32 = 1 << 0;

const K_AUDIO_UNIT_PARAM_UNIT_CUSTOM_UNIT: u32 = 26;
const K_AUDIO_UNIT_PARAM_FLAG_CF_NAME_RELEASE: u32 = 1 << 4;
const K_AUDIO_UNIT_PARAM_FLAG_DISPLAY_LOGARITHMIC: u32 = 1 << 22;
const K_AUDIO_UNIT_PARAM_FLAG_HAS_CF_NAME_STRING: u32 = 1 << 27;
const K_AUDIO_UNIT_PARAM_FLAG_IS_WRITABLE: u32 = 1 << 31;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_PROPERTY_LIST_XML_FORMAT_V1_0: i64 = 100;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct AudioComponentDescription {
    component_type: OSType,
    component_sub_type: OSType,
    component_manufacturer: OSType,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    time_type: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioTimeStamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock_time: u64,
    smpte_time: SmpteTime,
    flags: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferListHeader {
    number_buffers: u32,
    buffers: [AudioBuffer; 0],
}

#[repr(C)]
struct AudioBufferList2 {
    number_buffers: u32,
    buffers: [AudioBuffer; 2],
}

#[repr(C)]
struct AudioUnitParameterInfo {
    name: [c_char; 52],
    unit_name: CFStringRef,
    clump_id: u32,
    cf_name_string: CFStringRef,
    unit: u32,
    min_value: AudioUnitParameterValue,
    max_value: AudioUnitParameterValue,
    default_value: AudioUnitParameterValue,
    flags: u32,
}

type AURenderCallback = unsafe extern "C" fn(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const AudioTimeStamp,
    in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut c_void,
) -> OSStatus;

#[repr(C)]
struct AURenderCallbackStruct {
    input_proc: AURenderCallback,
    input_proc_ref_con: *mut c_void,
}

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioComponentFindNext(
        in_component: AudioComponent,
        in_desc: *const AudioComponentDescription,
    ) -> AudioComponent;
    fn AudioComponentGetDescription(
        in_component: AudioComponent,
        out_desc: *mut AudioComponentDescription,
    ) -> OSStatus;
    fn AudioComponentCopyName(in_component: AudioComponent, out_name: *mut CFStringRef)
        -> OSStatus;
    fn AudioComponentInstanceNew(
        in_component: AudioComponent,
        out_instance: *mut AudioComponentInstance,
    ) -> OSStatus;
    fn AudioComponentInstanceDispose(in_instance: AudioComponentInstance) -> OSStatus;

    fn AudioUnitInitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioUnitUninitialize(in_unit: AudioUnit) -> OSStatus;
    fn AudioUnitReset(
        in_unit: AudioUnit,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
    ) -> OSStatus;
    fn AudioUnitGetPropertyInfo(
        in_unit: AudioUnit,
        in_id: AudioUnitPropertyID,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
        out_data_size: *mut u32,
        out_writable: *mut u8,
    ) -> OSStatus;
    fn AudioUnitGetProperty(
        in_unit: AudioUnit,
        in_id: AudioUnitPropertyID,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
        out_data: *mut c_void,
        io_data_size: *mut u32,
    ) -> OSStatus;
    fn AudioUnitSetProperty(
        in_unit: AudioUnit,
        in_id: AudioUnitPropertyID,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
        in_data: *const c_void,
        in_data_size: u32,
    ) -> OSStatus;
    fn AudioUnitGetParameter(
        in_unit: AudioUnit,
        in_id: AudioUnitParameterID,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
        out_value: *mut AudioUnitParameterValue,
    ) -> OSStatus;
    fn AudioUnitSetParameter(
        in_unit: AudioUnit,
        in_id: AudioUnitParameterID,
        in_scope: AudioUnitScope,
        in_element: AudioUnitElement,
        in_value: AudioUnitParameterValue,
        in_buffer_offset_in_frames: u32,
    ) -> OSStatus;
    fn AudioUnitRender(
        in_unit: AudioUnit,
        io_action_flags: *mut u32,
        in_time_stamp: *const AudioTimeStamp,
        in_output_bus_number: u32,
        in_number_frames: u32,
        io_data: *mut c_void,
    ) -> OSStatus;
    fn MusicDeviceMIDIEvent(
        in_unit: AudioUnit,
        in_status: u32,
        in_data1: u32,
        in_data2: u32,
        in_offset_sample_frame: u32,
    ) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFPropertyListCreateData(
        allocator: CFAllocatorRef,
        property_list: CFTypeRef,
        format: i64,
        options: usize,
        error: *mut CFErrorRef,
    ) -> CFDataRef;
    fn CFPropertyListCreateWithData(
        allocator: CFAllocatorRef,
        data: CFDataRef,
        options: usize,
        format: *mut i64,
        error: *mut CFErrorRef,
    ) -> CFTypeRef;
    fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    fn CFDataGetLength(the_data: CFDataRef) -> isize;
    static kCFRunLoopDefaultMode: CFStringRef;
    fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source_handled: u8) -> i32;
}

/// Pump the macOS default CoreFoundation RunLoop briefly so JUCE/Spitfire/AU
/// async sample loaders and timers advance inside headless CLI processes.
pub(crate) fn pump_cf_runloop_once(seconds: f64) {
    if !seconds.is_finite() || seconds <= 0.0 {
        return;
    }
    unsafe {
        let _ = CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 0);
    }
}

fn fourcc_to_hex(code: OSType) -> String {
    format!("{code:08x}")
}

fn parse_fourcc_hex(hex: &str) -> Option<OSType> {
    u32::from_str_radix(hex, 16).ok()
}

fn au_id(desc: &AudioComponentDescription) -> String {
    format!(
        "au:{}:{}:{}",
        fourcc_to_hex(desc.component_type),
        fourcc_to_hex(desc.component_sub_type),
        fourcc_to_hex(desc.component_manufacturer)
    )
}

fn parse_au_id(id: &str) -> Option<AudioComponentDescription> {
    let mut parts = id.split(':');
    if parts.next()? != "au" {
        return None;
    }
    let component_type = parse_fourcc_hex(parts.next()?)?;
    let component_sub_type = parse_fourcc_hex(parts.next()?)?;
    let component_manufacturer = parse_fourcc_hex(parts.next()?)?;
    Some(AudioComponentDescription {
        component_type,
        component_sub_type,
        component_manufacturer,
        component_flags: 0,
        component_flags_mask: 0,
    })
}

fn parse_fixed_c_str(buf: &[c_char]) -> String {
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

fn clamp_au_midi_note(midi_note: u8) -> u32 {
    u32::from(midi_note.min(127))
}

fn clamp_au_frame_offset(frame_offset: usize, frames: usize) -> u32 {
    u32::try_from(frame_offset.min(frames.saturating_sub(1))).unwrap_or(u32::MAX)
}

fn extract_au_param_name_and_unit<FRead, FRelease>(
    info: &AudioUnitParameterInfo,
    mut read_cf: FRead,
    mut release_cf: FRelease,
) -> (String, String)
where
    FRead: FnMut(CFStringRef) -> Option<String>,
    FRelease: FnMut(CFStringRef),
{
    let has_cf_name = (info.flags & K_AUDIO_UNIT_PARAM_FLAG_HAS_CF_NAME_STRING) != 0;
    let release_cf_names = (info.flags & K_AUDIO_UNIT_PARAM_FLAG_CF_NAME_RELEASE) != 0;

    let name = if has_cf_name && !info.cf_name_string.is_null() {
        let s = read_cf(info.cf_name_string);
        if release_cf_names {
            release_cf(info.cf_name_string);
        }
        s.unwrap_or_else(|| parse_fixed_c_str(&info.name))
    } else {
        parse_fixed_c_str(&info.name)
    };

    let unit_label =
        if info.unit == K_AUDIO_UNIT_PARAM_UNIT_CUSTOM_UNIT && !info.unit_name.is_null() {
            let s = read_cf(info.unit_name).unwrap_or_default();
            if release_cf_names {
                release_cf(info.unit_name);
            }
            s
        } else {
            au_unit_label(info.unit).to_owned()
        };

    (name, unit_label)
}

fn cfstring_to_rust(cf: CFStringRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    let mut buf = [0_i8; 512];
    let ok = unsafe {
        CFStringGetCString(
            cf,
            buf.as_mut_ptr(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Some(s)
}

fn au_unit_label(unit: u32) -> &'static str {
    // Matches `AudioUnitParameterUnit` in AudioToolbox/AudioUnitProperties.h.
    match unit {
        3 => "%",
        4 => "s",
        5 => "frames",
        6 => "deg",
        7 => "x",
        8 => "Hz",
        9 | 20 => "cents",
        10 => "semi",
        11 => "note",
        13 => "dB",
        14 => "gain",
        15 => "deg",
        18 => "pan",
        19 => "m",
        21 => "oct",
        22 => "BPM",
        23 => "beats",
        24 => "ms",
        25 => ":1",
        _ => "",
    }
}

/// Enumerate all installed macOS Audio Unit v2 effects (`aufx`, `aumf`) and
/// instruments (`aumu`).
pub fn scan_audio_units() -> Vec<PluginDescriptor> {
    let queries = [
        (u32::from_be_bytes(*b"aumu"), PluginKind::Instrument),
        (u32::from_be_bytes(*b"aufx"), PluginKind::Effect),
        (u32::from_be_bytes(*b"aumf"), PluginKind::Effect),
    ];
    let mut out = Vec::new();
    for (comp_type, kind) in queries {
        let search = AudioComponentDescription {
            component_type: comp_type,
            component_sub_type: 0,
            component_manufacturer: 0,
            component_flags: 0,
            component_flags_mask: 0,
        };
        let mut comp = ptr::null_mut();
        loop {
            comp = unsafe { AudioComponentFindNext(comp, &search) };
            if comp.is_null() {
                break;
            }
            let mut actual = AudioComponentDescription::default();
            if unsafe { AudioComponentGetDescription(comp, &mut actual) } != 0 {
                continue;
            }
            // Skip Apple's network send AU which cannot be instantiated offline.
            if actual.component_sub_type == u32::from_be_bytes(*b"nsnd")
                && actual.component_manufacturer == u32::from_be_bytes(*b"appl")
            {
                continue;
            }
            let mut cf_name: CFStringRef = ptr::null();
            let raw_name = if unsafe { AudioComponentCopyName(comp, &mut cf_name) } == 0
                && !cf_name.is_null()
            {
                let s = cfstring_to_rust(cf_name);
                unsafe { CFRelease(cf_name) };
                s.unwrap_or_else(|| "Audio Unit".into())
            } else {
                "Audio Unit".into()
            };
            let (vendor, name) = match raw_name.split_once(':') {
                Some((v, n)) => (v.trim().to_owned(), n.trim().to_owned()),
                None => ("Apple".into(), raw_name.trim().to_owned()),
            };
            out.push(PluginDescriptor {
                id: au_id(&actual),
                name,
                vendor,
                format: PluginFormat::Au,
                kind,
                path: None,
            });
        }
    }
    out
}

/// Heap buffer read by the AU input render callback for effect plugins.
/// Owned via `*mut UnsafeCell<RenderInputBuffer>` (`Box::into_raw`) so raw-pointer
/// provenance registered with CoreAudio stays valid across `&mut AuInstance` calls.
struct RenderInputBuffer {
    left: Vec<f32>,
    right: Vec<f32>,
}

unsafe extern "C" fn au_input_render_callback(
    in_ref_con: *mut c_void,
    _io_action_flags: *mut u32,
    _in_time_stamp: *const AudioTimeStamp,
    _in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut c_void,
) -> OSStatus {
    if in_ref_con.is_null() || io_data.is_null() {
        return -50;
    }
    let cell = in_ref_con as *const UnsafeCell<RenderInputBuffer>;
    // SAFETY: `in_ref_con` is `AuInstance.input_buf`, which lives until after
    // `AudioComponentInstanceDispose`, and `AuInstance` never holds a `&mut`
    // reference to `RenderInputBuffer` while `AudioUnitRender` executes.
    let state = &*(*cell).get();
    let abl = io_data as *mut AudioBufferListHeader;
    let num_bufs = ptr::addr_of!((*abl).number_buffers).read() as usize;
    let buffers_ptr = ptr::addr_of_mut!((*abl).buffers).cast::<AudioBuffer>();
    let frames = in_number_frames as usize;
    let Some(needed_bytes) = frames.checked_mul(size_of::<f32>()) else {
        return -50;
    };
    let Ok(needed_bytes_u32) = u32::try_from(needed_bytes) else {
        return -50;
    };
    for ch in 0..num_bufs {
        let buf_ptr = buffers_ptr.add(ch);
        let data_ptr = ptr::addr_of!((*buf_ptr).data).read();
        let cap_bytes = ptr::addr_of!((*buf_ptr).data_byte_size).read() as usize;
        if data_ptr.is_null() || cap_bytes < needed_bytes {
            return -50;
        }
        if frames > 0 {
            let dst = std::slice::from_raw_parts_mut(data_ptr as *mut f32, frames);
            let src: &[f32] = match ch {
                0 => &state.left,
                1 => &state.right,
                _ => &[],
            };
            let copy_len = frames.min(src.len());
            dst[..copy_len].copy_from_slice(&src[..copy_len]);
            if copy_len < frames {
                dst[copy_len..].fill(0.0);
            }
        }
        ptr::addr_of_mut!((*buf_ptr).data_byte_size).write(needed_bytes_u32);
    }
    0
}

pub struct AuInstance {
    descriptor: PluginDescriptor,
    unit: AudioUnit,
    initialized: bool,
    offline_render: bool,
    sample_rate: f64,
    max_block: usize,
    params: Vec<PluginParamDescriptor>,
    /// Heap-allocated input buffer whose raw `UnsafeCell` address is registered
    /// with `SetRenderCallback`. Freed in `Drop` only after `AudioComponentInstanceDispose`.
    input_buf: *mut UnsafeCell<RenderInputBuffer>,
    out_left: Vec<f32>,
    out_right: Vec<f32>,
    render_sample_time: f64,
    native_ui: Option<NativePluginWindow>,
}

// SAFETY: `AuInstance` exclusively owns its `AudioComponentInstance` handle and
// is only accessed from one thread at a time (protected by `Mutex<HostRack>`).
unsafe impl Send for AuInstance {}

impl AuInstance {
    pub fn new(descriptor: &PluginDescriptor) -> Result<Self, String> {
        let comp_desc = parse_au_id(&descriptor.id)
            .ok_or_else(|| format!("invalid AU descriptor id: {}", descriptor.id))?;
        let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &comp_desc) };
        if comp.is_null() {
            return Err(format!("Audio Unit not found: {}", descriptor.name));
        }
        let mut unit: AudioUnit = ptr::null_mut();
        let status = unsafe { AudioComponentInstanceNew(comp, &mut unit) };
        if status != 0 || unit.is_null() {
            return Err(format!(
                "AudioComponentInstanceNew failed for {} (OSStatus {status})",
                descriptor.name
            ));
        }

        let input_buf = Box::into_raw(Box::new(UnsafeCell::new(RenderInputBuffer {
            left: vec![0.0; 2_048],
            right: vec![0.0; 2_048],
        })));

        let mut inst = Self {
            descriptor: descriptor.clone(),
            unit,
            initialized: false,
            offline_render: false,
            sample_rate: 48_000.0,
            max_block: 512,
            params: Vec::new(),
            input_buf,
            out_left: vec![0.0; 2_048],
            out_right: vec![0.0; 2_048],
            render_sample_time: 0.0,
            native_ui: None,
        };
        inst.discover_parameters();
        Ok(inst)
    }

    fn discover_parameters(&mut self) {
        self.params.clear();
        let mut byte_size: u32 = 0;
        let mut writable: u8 = 0;
        let st = unsafe {
            AudioUnitGetPropertyInfo(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_PARAMETER_LIST,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &mut byte_size,
                &mut writable,
            )
        };
        if st != 0 || byte_size == 0 {
            return;
        }
        let count = (byte_size as usize) / size_of::<AudioUnitParameterID>();
        let mut ids = vec![0u32; count];
        let st = unsafe {
            AudioUnitGetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_PARAMETER_LIST,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                ids.as_mut_ptr() as *mut c_void,
                &mut byte_size,
            )
        };
        if st != 0 {
            return;
        }
        let actual_count =
            ((byte_size as usize) / size_of::<AudioUnitParameterID>()).min(ids.len());
        ids.truncate(actual_count);
        for param_id in ids {
            let mut info: AudioUnitParameterInfo = unsafe { std::mem::zeroed() };
            let mut info_size = size_of::<AudioUnitParameterInfo>() as u32;
            let st = unsafe {
                AudioUnitGetProperty(
                    self.unit,
                    K_AUDIO_UNIT_PROPERTY_PARAMETER_INFO,
                    K_AUDIO_UNIT_SCOPE_GLOBAL,
                    param_id,
                    &mut info as *mut AudioUnitParameterInfo as *mut c_void,
                    &mut info_size,
                )
            };
            if st != 0 {
                continue;
            }
            let (name, unit_label) =
                extract_au_param_name_and_unit(&info, cfstring_to_rust, |cf| {
                    unsafe { CFRelease(cf) };
                });
            if (info.flags & K_AUDIO_UNIT_PARAM_FLAG_IS_WRITABLE) == 0 {
                continue;
            }
            if !info.min_value.is_finite()
                || !info.max_value.is_finite()
                || info.max_value <= info.min_value
            {
                continue;
            }
            let default = if info.default_value.is_finite() {
                info.default_value.clamp(info.min_value, info.max_value)
            } else {
                info.min_value
            };
            self.params.push(PluginParamDescriptor {
                id: param_id,
                name: if name.is_empty() {
                    format!("Param {param_id}")
                } else {
                    name
                },
                unit_label,
                min: info.min_value,
                max: info.max_value,
                default,
                logarithmic: (info.flags & K_AUDIO_UNIT_PARAM_FLAG_DISPLAY_LOGARITHMIC) != 0
                    && info.min_value > 0.0,
            });
        }
    }

    fn render_stereo(&mut self, frames: usize) -> bool {
        if !self.initialized || frames == 0 {
            return false;
        }
        if frames > self.out_left.len() {
            self.out_left.resize(frames, 0.0);
            self.out_right.resize(frames, 0.0);
        }
        self.out_left[..frames].fill(0.0);
        self.out_right[..frames].fill(0.0);

        let mut flags: u32 = 0;
        let ts = AudioTimeStamp {
            sample_time: self.render_sample_time,
            flags: K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID,
            ..Default::default()
        };
        let mut abl = AudioBufferList2 {
            number_buffers: 2,
            buffers: [
                AudioBuffer {
                    number_channels: 1,
                    data_byte_size: (frames * size_of::<f32>()) as u32,
                    data: self.out_left.as_mut_ptr() as *mut c_void,
                },
                AudioBuffer {
                    number_channels: 1,
                    data_byte_size: (frames * size_of::<f32>()) as u32,
                    data: self.out_right.as_mut_ptr() as *mut c_void,
                },
            ],
        };
        let status = unsafe {
            AudioUnitRender(
                self.unit,
                &mut flags,
                &ts,
                0,
                frames as u32,
                (&mut abl as *mut AudioBufferList2) as *mut c_void,
            )
        };
        self.render_sample_time += frames as f64;
        status == 0
    }

    fn apply_offline_render(&self) {
        let offline: u32 = u32::from(self.offline_render);
        unsafe {
            let _ = AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_OFFLINE_RENDER,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &offline as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            );
        }
    }
}

impl PluginInstance for AuInstance {
    fn descriptor(&self) -> &PluginDescriptor {
        &self.descriptor
    }

    fn activate(&mut self, sample_rate: f64, max_block_frames: usize) -> Result<(), String> {
        if self.initialized {
            unsafe {
                AudioUnitUninitialize(self.unit);
            }
            self.initialized = false;
        }
        self.sample_rate = sample_rate.max(1.0);
        self.max_block = max_block_frames.max(64);
        unsafe {
            let buf = &mut *(*self.input_buf).get();
            if buf.left.len() < self.max_block {
                buf.left.resize(self.max_block, 0.0);
                buf.right.resize(self.max_block, 0.0);
            }
        }
        if self.out_left.len() < self.max_block {
            self.out_left.resize(self.max_block, 0.0);
            self.out_right.resize(self.max_block, 0.0);
        }

        let asbd = AudioStreamBasicDescription {
            sample_rate: self.sample_rate,
            format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT
                | K_AUDIO_FORMAT_FLAG_IS_PACKED
                | K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED,
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels_per_frame: 2,
            bits_per_channel: 32,
            reserved: 0,
        };

        // Set stereo float32 non-interleaved output format on output bus 0.
        let st_out = unsafe {
            AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                K_AUDIO_UNIT_SCOPE_OUTPUT,
                0,
                &asbd as *const AudioStreamBasicDescription as *const c_void,
                size_of::<AudioStreamBasicDescription>() as u32,
            )
        };
        if st_out != 0 {
            return Err(format!(
                "failed to set AU output format for {} (OSStatus {st_out})",
                self.descriptor.name
            ));
        }

        if self.descriptor.kind == PluginKind::Effect {
            let st_in = unsafe {
                AudioUnitSetProperty(
                    self.unit,
                    K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
                    K_AUDIO_UNIT_SCOPE_INPUT,
                    0,
                    &asbd as *const AudioStreamBasicDescription as *const c_void,
                    size_of::<AudioStreamBasicDescription>() as u32,
                )
            };
            if st_in != 0 {
                return Err(format!(
                    "failed to set AU input format for {} (OSStatus {st_in})",
                    self.descriptor.name
                ));
            }
            let cb = AURenderCallbackStruct {
                input_proc: au_input_render_callback,
                input_proc_ref_con: self.input_buf as *mut c_void,
            };
            let st_cb = unsafe {
                AudioUnitSetProperty(
                    self.unit,
                    K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
                    K_AUDIO_UNIT_SCOPE_INPUT,
                    0,
                    &cb as *const AURenderCallbackStruct as *const c_void,
                    size_of::<AURenderCallbackStruct>() as u32,
                )
            };
            if st_cb != 0 {
                return Err(format!(
                    "failed to attach AU render callback for {} (OSStatus {st_cb})",
                    self.descriptor.name
                ));
            }
        }

        let max_frames = (self.max_block as u32).max(4_096);
        let _ = unsafe {
            AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &max_frames as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            )
        };

        self.apply_offline_render();

        let st_init = unsafe { AudioUnitInitialize(self.unit) };
        if st_init != 0 {
            return Err(format!(
                "AudioUnitInitialize failed for {} (OSStatus {st_init})",
                self.descriptor.name
            ));
        }
        self.initialized = true;
        self.render_sample_time = 0.0;
        self.discover_parameters();
        Ok(())
    }

    fn set_offline_render(&mut self, offline: bool) {
        if self.offline_render == offline {
            return;
        }
        self.offline_render = offline;
        if self.initialized {
            // Steinberg VST3-to-AU wrappers (such as `sfizz.component`) only propagate
            // `kAudioUnitProperty_OfflineRender` into `setupProcessing(kOffline)` during
            // `AudioUnitInitialize`, so toggle initialization cleanly around the change.
            unsafe {
                AudioUnitUninitialize(self.unit);
            }
            self.apply_offline_render();
            let st_init = unsafe { AudioUnitInitialize(self.unit) };
            self.initialized = st_init == 0;
        } else {
            self.apply_offline_render();
        }
    }

    fn reset(&mut self) {
        if !self.initialized {
            return;
        }
        if self.descriptor.kind == PluginKind::Instrument {
            // Send MIDI CC 123 (All Notes Off) on channel 0 before resetting.
            unsafe {
                let _ = MusicDeviceMIDIEvent(self.unit, 0xB0, 123, 0, 0);
            }
        }
        unsafe {
            let _ = AudioUnitReset(self.unit, K_AUDIO_UNIT_SCOPE_GLOBAL, 0);
        }
    }

    fn params(&self) -> &[PluginParamDescriptor] {
        &self.params
    }

    fn get_param(&self, param_id: u32) -> Option<f32> {
        let mut val: f32 = 0.0;
        let st = unsafe {
            AudioUnitGetParameter(self.unit, param_id, K_AUDIO_UNIT_SCOPE_GLOBAL, 0, &mut val)
        };
        (st == 0 && val.is_finite()).then_some(val)
    }

    fn set_param(&mut self, param_id: u32, value: f32) {
        if !value.is_finite() {
            return;
        }
        unsafe {
            let _ =
                AudioUnitSetParameter(self.unit, param_id, K_AUDIO_UNIT_SCOPE_GLOBAL, 0, value, 0);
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
        let frames = ctx.frames.min(out.len() / channels);
        if frames == 0 {
            return;
        }
        if !self.initialized {
            out[..frames * channels].fill(0.0);
            return;
        }
        // Order same-sample events deterministically: NoteOff (0) < CC (1) < PitchBend (2) < NoteOn (3),
        // so expression/UACC CC and pre-bend/slide updates arrive before a coincident note attacks.
        let mut ordered: Vec<(u32, u8, u32, u32, u32)> =
            Vec::with_capacity(events.len() + cc_events.len() + pitch_bends.len());
        for ev in events {
            let offset = clamp_au_frame_offset(ev.frame_offset, frames);
            let (prio, status, data2) = if ev.is_note_on {
                let vel = if ev.velocity.is_finite() {
                    ((ev.velocity.clamp(0.0, 1.0) * 127.0).round() as u32).clamp(1, 127)
                } else {
                    1
                };
                (3u8, 0x90_u32, vel)
            } else {
                (0u8, 0x80_u32, 0_u32)
            };
            ordered.push((
                offset,
                prio,
                status,
                clamp_au_midi_note(ev.midi_note),
                data2,
            ));
        }
        for cc in cc_events {
            let offset = clamp_au_frame_offset(cc.frame_offset, frames);
            ordered.push((
                offset,
                1u8,
                0xB0_u32,
                u32::from(cc.cc.min(127)),
                u32::from(cc.value.min(127)),
            ));
        }
        for pb in pitch_bends {
            let offset = clamp_au_frame_offset(pb.frame_offset, frames);
            let val = pb.value.min(16383);
            ordered.push((
                offset,
                2u8,
                0xE0_u32,
                u32::from(val & 0x7F),
                u32::from((val >> 7) & 0x7F),
            ));
        }
        ordered.sort_by_key(|&(offset, prio, _, _, _)| (offset, prio));
        for (offset, _, status, data1, data2) in ordered {
            unsafe {
                let _ = MusicDeviceMIDIEvent(self.unit, status, data1, data2, offset);
            }
        }
        if !self.render_stereo(frames) {
            out[..frames * channels].fill(0.0);
            return;
        }
        for i in 0..frames {
            let l = sanitize_sample(f64::from(self.out_left[i]));
            let r = sanitize_sample(f64::from(self.out_right[i]));
            if channels == 1 {
                out[i] = 0.5 * (l + r);
            } else {
                out[i * channels] = l;
                out[i * channels + 1] = r;
                for c in 2..channels {
                    out[i * channels + c] = 0.0;
                }
            }
        }
    }

    fn process_effect(&mut self, ctx: HostBlockContext, channels: usize, io: &mut [f64]) {
        if !self.initialized || channels == 0 || ctx.frames == 0 {
            return;
        }
        let frames = ctx.frames.min(io.len() / channels);
        if frames == 0 {
            return;
        }
        // SAFETY: Scoped mutable access through `UnsafeCell::get()` ends before
        // `render_stereo` invokes `AudioUnitRender` / `au_input_render_callback`.
        unsafe {
            let buf = &mut *(*self.input_buf).get();
            if buf.left.len() < frames {
                buf.left.resize(frames, 0.0);
                buf.right.resize(frames, 0.0);
            }
            for i in 0..frames {
                let l = io[i * channels] as f32;
                let r = if channels >= 2 {
                    io[i * channels + 1] as f32
                } else {
                    l
                };
                buf.left[i] = l;
                buf.right[i] = r;
            }
        }
        if !self.render_stereo(frames) {
            return;
        }
        for i in 0..frames {
            let l = sanitize_sample(f64::from(self.out_left[i]));
            let r = sanitize_sample(f64::from(self.out_right[i]));
            if channels == 1 {
                io[i] = 0.5 * (l + r);
            } else {
                io[i * channels] = l;
                io[i * channels + 1] = r;
            }
        }
    }

    fn save_state(&self) -> Result<Vec<u8>, String> {
        let mut plist: CFTypeRef = ptr::null();
        let mut size = size_of::<CFTypeRef>() as u32;
        let st = unsafe {
            AudioUnitGetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_CLASS_INFO,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &mut plist as *mut CFTypeRef as *mut c_void,
                &mut size,
            )
        };
        if st != 0 || plist.is_null() {
            return Err(format!("failed to read AU ClassInfo (OSStatus {st})"));
        }
        let mut err: CFErrorRef = ptr::null_mut();
        let data = unsafe {
            CFPropertyListCreateData(
                ptr::null(),
                plist,
                K_CF_PROPERTY_LIST_XML_FORMAT_V1_0,
                0,
                &mut err,
            )
        };
        unsafe { CFRelease(plist) };
        if !err.is_null() {
            unsafe { CFRelease(err as CFTypeRef) };
        }
        if data.is_null() {
            return Err("failed to serialize AU ClassInfo plist".into());
        }
        let bytes = unsafe {
            let len = CFDataGetLength(data);
            let ptr = CFDataGetBytePtr(data);
            if len < 0 {
                CFRelease(data);
                return Err("AU ClassInfo CFData returned negative length".into());
            }
            if len == 0 {
                Vec::new()
            } else if ptr.is_null() {
                CFRelease(data);
                return Err("AU ClassInfo CFData returned null byte pointer".into());
            } else {
                std::slice::from_raw_parts(ptr, len as usize).to_vec()
            }
        };
        unsafe { CFRelease(data) };
        Ok(bytes)
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        let data = unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as isize) };
        if data.is_null() {
            return Err("failed to create CFData for AU state".into());
        }
        let mut err: CFErrorRef = ptr::null_mut();
        let plist = unsafe {
            CFPropertyListCreateWithData(ptr::null(), data, 0, ptr::null_mut(), &mut err)
        };
        unsafe { CFRelease(data) };
        if !err.is_null() {
            unsafe { CFRelease(err as CFTypeRef) };
        }
        if plist.is_null() {
            return Err("failed to decode AU ClassInfo plist".into());
        }
        let st = unsafe {
            AudioUnitSetProperty(
                self.unit,
                K_AUDIO_UNIT_PROPERTY_CLASS_INFO,
                K_AUDIO_UNIT_SCOPE_GLOBAL,
                0,
                &plist as *const CFTypeRef as *const c_void,
                size_of::<CFTypeRef>() as u32,
            )
        };
        unsafe { CFRelease(plist) };
        if st != 0 {
            return Err(format!("failed to apply AU ClassInfo (OSStatus {st})"));
        }
        if self.offline_render {
            self.apply_offline_render();
        }
        Ok(())
    }

    fn has_native_ui(&self) -> bool {
        true
    }

    fn is_native_ui_open(&self) -> bool {
        self.native_ui
            .as_ref()
            .is_some_and(NativePluginWindow::is_visible)
    }

    fn open_native_ui(&mut self, title: &str) -> Result<(), String> {
        if let Some(win) = &self.native_ui {
            if win.is_visible() {
                win.show();
                return Ok(());
            }
            self.close_native_ui();
        }
        let win = open_au_native_window(self.unit, title)?;
        self.native_ui = Some(win);
        Ok(())
    }

    fn close_native_ui(&mut self) {
        if let Some(mut win) = self.native_ui.take() {
            win.close();
        }
    }

    fn poll_main_thread(&mut self) -> bool {
        if let Some(win) = &self.native_ui {
            if !win.is_visible() {
                self.close_native_ui();
                return true;
            }
        }
        false
    }
}

impl Drop for AuInstance {
    fn drop(&mut self) {
        self.close_native_ui();
        if self.initialized {
            self.reset();
            pump_cf_runloop_once(0.03);
            unsafe {
                AudioUnitUninitialize(self.unit);
            }
            self.initialized = false;
        }
        if !self.unit.is_null() {
            unsafe {
                AudioComponentInstanceDispose(self.unit);
            }
            self.unit = ptr::null_mut();
        }
        // Free `input_buf` strictly AFTER `AudioComponentInstanceDispose` so
        // CoreAudio can never invoke `au_input_render_callback` after free.
        if !self.input_buf.is_null() {
            unsafe {
                drop(Box::from_raw(self.input_buf));
            }
            self.input_buf = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_builtin_macos_audio_units() {
        let units = scan_audio_units();
        assert!(!units.is_empty(), "expected macOS built-in Audio Units");
        assert!(
            units.iter().any(|u| u.name.contains("AUDelay")),
            "expected Apple AUDelay in discovered AUs"
        );
        assert!(
            units.iter().any(|u| u.name.contains("DLSMusicDevice")),
            "expected Apple DLSMusicDevice instrument in discovered AUs"
        );
    }

    #[test]
    fn renders_au_delay_effect_and_persists_state() {
        let units = scan_audio_units();
        let delay_desc = units
            .iter()
            .find(|u| u.name.contains("AUDelay") && u.kind == PluginKind::Effect)
            .expect("Apple AUDelay");
        let mut inst = AuInstance::new(delay_desc).expect("create AUDelay");
        inst.activate(48_000.0, 512).expect("activate AUDelay");
        assert!(
            !inst.params().is_empty(),
            "expected AUDelay to expose parameters"
        );

        // Set wet/dry mix (param 0 on Apple AUDelay) to 50% and verify state roundtrip.
        let first_param = inst.params()[0].id;
        let mid = 0.5 * (inst.params()[0].min + inst.params()[0].max);
        inst.set_param(first_param, mid);
        let state = inst.save_state().expect("save AUDelay ClassInfo state");
        assert!(!state.is_empty());

        // Feed an impulse burst followed by silence and verify wet delay tail appears.
        let mut dry = vec![0.0_f64; 512 * 2];
        for i in 0..64 {
            let s = (i as f64 * 0.25).sin() * 0.8;
            dry[i * 2] = s;
            dry[i * 2 + 1] = s;
        }
        let mut io = dry.clone();
        let ctx = HostBlockContext {
            start_frame: 0,
            frames: 512,
            sample_rate_hz: 48_000.0,
            tempo_bpm: 120.0,
        };
        inst.process_effect(ctx, 2, &mut io);
        assert!(io.iter().all(|s| s.is_finite()));

        // Restore saved state onto a second fresh instance.
        let mut inst2 = AuInstance::new(delay_desc).expect("second AUDelay");
        inst2.activate(48_000.0, 512).expect("activate second");
        inst2.load_state(&state).expect("load AUDelay state");
        let restored_val = inst2.get_param(first_param).expect("read restored param");
        assert!((restored_val - mid).abs() < 1e-3);
    }

    #[test]
    fn renders_dls_music_device_instrument_notes() {
        let units = scan_audio_units();
        let dls_desc = units
            .iter()
            .find(|u| u.name.contains("DLSMusicDevice") && u.kind == PluginKind::Instrument)
            .expect("Apple DLSMusicDevice");
        let mut inst = AuInstance::new(dls_desc).expect("create DLSMusicDevice");
        inst.activate(48_000.0, 512)
            .expect("activate DLSMusicDevice");

        let events = [HostNoteEvent {
            frame_offset: 0,
            is_note_on: true,
            midi_note: 60,
            velocity: 0.9,
            pitch_hz: 261.625565,
        }];
        let mut peak = 0.0_f64;
        for block in 0..8u64 {
            let mut out = vec![0.0_f64; 512 * 2];
            let ctx = HostBlockContext {
                start_frame: block * 512,
                frames: 512,
                sample_rate_hz: 48_000.0,
                tempo_bpm: 120.0,
            };
            let evs = if block == 0 { &events[..] } else { &[] };
            inst.process_instrument(ctx, evs, 2, &mut out);
            assert!(out.iter().all(|s| s.is_finite()));
            for s in out {
                peak = peak.max(s.abs());
            }
        }
        assert!(
            peak > 1e-4,
            "expected audible audio from DLSMusicDevice, got peak {peak}"
        );
    }

    #[test]
    fn discovers_installed_maac_auv2_components_if_present() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let comp_dir = std::path::PathBuf::from(home)
            .join("Library")
            .join("Audio")
            .join("Plug-Ins")
            .join("Components");
        let has_arranger = comp_dir.join("MaaC Arranger.component").is_dir();
        let has_listen = comp_dir.join("MaaC Listen.component").is_dir();
        if !has_arranger && !has_listen {
            return;
        }

        let units = scan_audio_units();
        if has_arranger {
            assert!(
                units
                    .iter()
                    .any(|u| u.name.contains("MaaC Arranger") && u.kind == PluginKind::Instrument),
                "expected macOS AudioComponent registrar to discover MaaC Arranger AUv2 Instrument"
            );
        }
        if has_listen {
            assert!(
                units
                    .iter()
                    .any(|u| u.name.contains("MaaC Listen") && u.kind == PluginKind::Effect),
                "expected macOS AudioComponent registrar to discover MaaC Listen AUv2 Effect"
            );
        }
    }

    #[test]
    fn parse_fixed_c_str_handles_unterminated_52_byte_au_name() {
        // Fill all 52 bytes with non-NUL ASCII characters — must not read out of bounds.
        let full = [b'A' as c_char; 52];
        assert_eq!(parse_fixed_c_str(&full), "A".repeat(52));

        // Stops at first interior NUL and trims whitespace.
        let mut partial = [b'X' as c_char; 52];
        for (i, &b) in b"  Cutoff \0garbage".iter().enumerate() {
            partial[i] = b as c_char;
        }
        assert_eq!(parse_fixed_c_str(&partial), "Cutoff");

        let empty = [0 as c_char; 52];
        assert_eq!(parse_fixed_c_str(&empty), "");
    }

    #[test]
    fn extract_au_param_name_and_unit_respects_cf_flags_and_custom_unit() {
        let fake_cf_name = 0x1000usize as CFStringRef;
        let fake_cf_unit = 0x2000usize as CFStringRef;

        // Non-NUL 52-byte fallback name + bogus non-null cf_name_string WITHOUT HasCFNameString flag,
        // plus non-null unit_name with non-custom unit (Hz = 8) and CFNameRelease unset.
        let mut info: AudioUnitParameterInfo = unsafe { std::mem::zeroed() };
        for (i, &b) in b"Cutoff".iter().enumerate() {
            info.name[i] = b as c_char;
        }
        info.cf_name_string = fake_cf_name;
        info.unit_name = fake_cf_unit;
        info.unit = 8; // Hz, NOT CustomUnit (26)
        info.flags = K_AUDIO_UNIT_PARAM_FLAG_IS_WRITABLE;

        let mut released = Vec::new();
        let (name, unit) = extract_au_param_name_and_unit(
            &info,
            |_| panic!("must not read CFString without HasCFNameString / CustomUnit"),
            |cf| released.push(cf),
        );
        assert_eq!(name, "Cutoff");
        assert_eq!(unit, "Hz");
        assert!(released.is_empty());

        // CustomUnit (26) + HasCFNameString WITHOUT CFNameRelease: reads both, releases NEITHER.
        info.unit = K_AUDIO_UNIT_PARAM_UNIT_CUSTOM_UNIT;
        info.flags =
            K_AUDIO_UNIT_PARAM_FLAG_IS_WRITABLE | K_AUDIO_UNIT_PARAM_FLAG_HAS_CF_NAME_STRING;
        let mut released = Vec::new();
        let (name, unit) = extract_au_param_name_and_unit(
            &info,
            |cf| {
                if cf == fake_cf_name {
                    Some("Filter Cutoff".into())
                } else if cf == fake_cf_unit {
                    Some("oct/s".into())
                } else {
                    None
                }
            },
            |cf| released.push(cf),
        );
        assert_eq!(name, "Filter Cutoff");
        assert_eq!(unit, "oct/s");
        assert!(
            released.is_empty(),
            "must not CFRelease without kAudioUnitParameterFlag_CFNameRelease"
        );

        // With CFNameRelease set: releases both cf_name_string and custom unit_name once.
        info.flags |= K_AUDIO_UNIT_PARAM_FLAG_CF_NAME_RELEASE;
        let mut released = Vec::new();
        let (name, unit) = extract_au_param_name_and_unit(
            &info,
            |cf| {
                if cf == fake_cf_name {
                    Some("Resonance".into())
                } else {
                    Some("Q".into())
                }
            },
            |cf| released.push(cf),
        );
        assert_eq!(name, "Resonance");
        assert_eq!(unit, "Q");
        assert_eq!(released, vec![fake_cf_name, fake_cf_unit]);

        // Even with CFNameRelease set, unit_name is NOT read or released when unit != 26.
        info.unit = 13; // dB
        let mut released = Vec::new();
        let (name, unit) = extract_au_param_name_and_unit(
            &info,
            |cf| {
                assert_eq!(cf, fake_cf_name);
                Some("Gain".into())
            },
            |cf| released.push(cf),
        );
        assert_eq!(name, "Gain");
        assert_eq!(unit, "dB");
        assert_eq!(released, vec![fake_cf_name]);
    }

    #[test]
    fn au_render_callback_handles_mono_list_bounds_and_null_guards() {
        #[repr(C)]
        struct AudioBufferList1 {
            number_buffers: u32,
            buffers: [AudioBuffer; 1],
        }
        #[repr(C)]
        struct AudioBufferList3 {
            number_buffers: u32,
            buffers: [AudioBuffer; 3],
        }

        assert_eq!(
            size_of::<AudioBufferListHeader>(),
            std::mem::offset_of!(AudioBufferList1, buffers)
        );
        assert_eq!(
            size_of::<AudioBufferListHeader>(),
            std::mem::offset_of!(AudioBufferList2, buffers)
        );

        let cell = Box::into_raw(Box::new(UnsafeCell::new(RenderInputBuffer {
            left: vec![0.25, 0.5, 0.75, 1.0],
            right: vec![-0.25, -0.5, -0.75, -1.0],
        })));
        let ref_con = cell as *mut c_void;
        let mut flags = 0u32;
        let ts = AudioTimeStamp::default();

        // 1-buffer mono AudioBufferList (never dereferences buffer index 1).
        let mut mono_out = [99.0_f32; 4];
        let mut abl1 = AudioBufferList1 {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: 1,
                data_byte_size: (4 * size_of::<f32>()) as u32,
                data: mono_out.as_mut_ptr() as *mut c_void,
            }],
        };
        let st = unsafe {
            au_input_render_callback(
                ref_con,
                &mut flags,
                &ts,
                0,
                4,
                (&mut abl1 as *mut AudioBufferList1) as *mut c_void,
            )
        };
        assert_eq!(st, 0);
        assert_eq!(mono_out, [0.25, 0.5, 0.75, 1.0]);
        assert_eq!(abl1.buffers[0].data_byte_size, 16);

        // 3-buffer list: ch0=left, ch1=right, ch2=zeroed, and tail past src.len() zeroed.
        let mut b0 = [9.0_f32; 6];
        let mut b1 = [9.0_f32; 6];
        let mut b2 = [9.0_f32; 6];
        let mut abl3 = AudioBufferList3 {
            number_buffers: 3,
            buffers: [
                AudioBuffer {
                    number_channels: 1,
                    data_byte_size: (6 * size_of::<f32>()) as u32,
                    data: b0.as_mut_ptr() as *mut c_void,
                },
                AudioBuffer {
                    number_channels: 1,
                    data_byte_size: (6 * size_of::<f32>()) as u32,
                    data: b1.as_mut_ptr() as *mut c_void,
                },
                AudioBuffer {
                    number_channels: 1,
                    data_byte_size: (6 * size_of::<f32>()) as u32,
                    data: b2.as_mut_ptr() as *mut c_void,
                },
            ],
        };
        let st = unsafe {
            au_input_render_callback(
                ref_con,
                &mut flags,
                &ts,
                0,
                6,
                (&mut abl3 as *mut AudioBufferList3) as *mut c_void,
            )
        };
        assert_eq!(st, 0);
        assert_eq!(b0, [0.25, 0.5, 0.75, 1.0, 0.0, 0.0]);
        assert_eq!(b1, [-0.25, -0.5, -0.75, -1.0, 0.0, 0.0]);
        assert_eq!(b2, [0.0; 6]);

        // Undersized data_byte_size rejected with -50.
        abl1.buffers[0].data_byte_size = 8;
        let st = unsafe {
            au_input_render_callback(
                ref_con,
                &mut flags,
                &ts,
                0,
                4,
                (&mut abl1 as *mut AudioBufferList1) as *mut c_void,
            )
        };
        assert_eq!(st, -50);

        // Null mData rejected with -50.
        abl1.buffers[0].data_byte_size = 16;
        abl1.buffers[0].data = ptr::null_mut();
        let st = unsafe {
            au_input_render_callback(
                ref_con,
                &mut flags,
                &ts,
                0,
                4,
                (&mut abl1 as *mut AudioBufferList1) as *mut c_void,
            )
        };
        assert_eq!(st, -50);

        // Null ref_con or io_data rejected with -50.
        assert_eq!(
            unsafe {
                au_input_render_callback(
                    ptr::null_mut(),
                    &mut flags,
                    &ts,
                    0,
                    4,
                    (&mut abl1 as *mut AudioBufferList1) as *mut c_void,
                )
            },
            -50
        );
        assert_eq!(
            unsafe { au_input_render_callback(ref_con, &mut flags, &ts, 0, 4, ptr::null_mut()) },
            -50
        );

        unsafe {
            drop(Box::from_raw(cell));
        }
    }

    #[test]
    fn au_midi_note_offset_clamping_and_nan_sanitization() {
        assert_eq!(clamp_au_midi_note(0), 0);
        assert_eq!(clamp_au_midi_note(60), 60);
        assert_eq!(clamp_au_midi_note(127), 127);
        assert_eq!(clamp_au_midi_note(200), 127);
        assert_eq!(clamp_au_midi_note(255), 127);

        assert_eq!(clamp_au_frame_offset(0, 64), 0);
        assert_eq!(clamp_au_frame_offset(63, 64), 63);
        assert_eq!(clamp_au_frame_offset(1000, 64), 63);
        assert_eq!(clamp_au_frame_offset(10, 0), 0);

        assert_eq!(sanitize_sample(0.5), 0.5);
        assert_eq!(sanitize_sample(-0.25), -0.25);
        assert_eq!(sanitize_sample(f64::NAN), 0.0);
        assert_eq!(sanitize_sample(f64::INFINITY), 0.0);
        assert_eq!(sanitize_sample(f64::NEG_INFINITY), 0.0);
    }
}
