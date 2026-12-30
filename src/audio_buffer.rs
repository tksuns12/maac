//! Immutable decoded PCM and bounded, frame-oriented source views.

use crate::{audio_asset::AudioAsset, plan::PlanError};
#[cfg(feature = "native")]
use std::io::Write;
#[cfg(any(feature = "native", not(unix)))]
use std::io::{Seek, SeekFrom};
use std::{
    fs::File,
    sync::{Arc, Mutex},
};

const CACHE_PAGE_COUNT: usize = 32;
const TARGET_PAGE_PAYLOAD_BYTES: usize = 16 * 1024;

#[derive(Debug)]
pub(crate) struct AudioBuffer {
    rate_hz: u32,
    channels: u8,
    frames: u64,
    byte_len: usize,
    external_disk: bool,
    storage: SampleStorage,
}

#[derive(Debug)]
enum SampleStorage {
    Memory(Arc<[f32]>),
    Disk(DiskStorage),
}

#[derive(Debug)]
struct DiskStorage {
    asset_id: String,
    frames: u64,
    frame_bytes: usize,
    page_frames: u64,
    page_payload_bytes: usize,
    state: Mutex<DiskState>,
}

#[derive(Debug)]
struct DiskState {
    file: File,
    pages: Box<[CachePage]>,
    next_victim: usize,
    last_slot: usize,
}

#[derive(Debug)]
struct CachePage {
    start_frame: Option<u64>,
    valid_bytes: usize,
    bytes: Box<[u8]>,
}

impl AudioBuffer {
    pub(crate) fn from_asset(asset: &AudioAsset) -> Result<Self, PlanError> {
        let samples = asset.decode()?;
        let byte_len = samples.len() * std::mem::size_of::<f32>();
        Ok(Self {
            rate_hz: asset.rate_hz,
            channels: asset.channels,
            frames: asset.frames,
            byte_len,
            external_disk: false,
            storage: SampleStorage::Memory(samples),
        })
    }

    pub(crate) fn from_asset_disk(asset: &AudioAsset) -> Result<Self, PlanError> {
        asset.validate()?;
        let storage = match &asset.disk {
            Some(snapshot) => DiskStorage::from_snapshot(asset, snapshot)?,
            None => DiskStorage::new(asset)?,
        };
        Ok(Self {
            rate_hz: asset.rate_hz,
            channels: asset.channels,
            frames: asset.frames,
            byte_len: asset
                .disk
                .as_ref()
                .map_or(asset.bytes.len(), |disk| disk.bytes as usize),
            external_disk: asset.disk.is_some(),
            storage: SampleStorage::Disk(storage),
        })
    }

    pub(crate) fn rate_hz(&self) -> u32 {
        self.rate_hz
    }
    pub(crate) fn channels(&self) -> u8 {
        self.channels
    }
    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }
    pub(crate) fn byte_len(&self) -> usize {
        self.byte_len
    }
    pub(crate) fn is_external_disk(&self) -> bool {
        self.external_disk
    }

    pub(crate) fn slice(
        &self,
        start: u64,
        end: u64,
        reverse: bool,
    ) -> Result<AudioSlice<'_>, PlanError> {
        if start >= end || end > self.frames {
            return Err(PlanError {
                code: "E_RANGE".into(),
                path: "audio.source".into(),
                message: "source slice must satisfy 0 <= start < end <= asset frames".into(),
                span: None,
            });
        }
        Ok(AudioSlice {
            buffer: self,
            start,
            end,
            reverse,
        })
    }

    /// Own a validated view without copying or decoding the shared PCM again.
    pub(crate) fn owned_slice(
        self: &Arc<Self>,
        start: u64,
        end: u64,
        reverse: bool,
    ) -> Result<OwnedAudioSlice, PlanError> {
        self.slice(start, end, reverse)?;
        Ok(OwnedAudioSlice {
            buffer: Arc::clone(self),
            start,
            end,
            reverse,
        })
    }

    /// Whole-buffer sampling also supports the empty assets accepted by kits.
    pub(crate) fn interpolate(
        &self,
        index: u64,
        fraction: f64,
        channel: usize,
    ) -> Result<f64, PlanError> {
        AudioSlice {
            buffer: self,
            start: 0,
            end: self.frames,
            reverse: false,
        }
        .interpolate(index, fraction, channel)
    }

    pub(crate) fn sample(&self, frame: u64, channel: usize) -> Result<f64, PlanError> {
        debug_assert!(frame < self.frames);
        debug_assert!(channel < usize::from(self.channels));
        match &self.storage {
            SampleStorage::Memory(samples) => {
                let index = frame as usize * usize::from(self.channels) + channel;
                Ok(f64::from(samples[index]))
            }
            SampleStorage::Disk(storage) => storage.sample(frame, channel).map(f64::from),
        }
    }

    pub(crate) fn sample_pair(
        &self,
        left: Option<u64>,
        right: Option<u64>,
        channel: usize,
    ) -> Result<(f64, f64), PlanError> {
        debug_assert!(channel < usize::from(self.channels));
        match (left, right) {
            (None, None) => Ok((0.0, 0.0)),
            (Some(l), None) => Ok((self.sample(l, channel)?, 0.0)),
            (None, Some(r)) => Ok((0.0, self.sample(r, channel)?)),
            (Some(l), Some(r)) => {
                debug_assert!(l < self.frames);
                debug_assert!(r < self.frames);
                match &self.storage {
                    SampleStorage::Memory(samples) => {
                        let ch = usize::from(self.channels);
                        Ok((
                            f64::from(samples[l as usize * ch + channel]),
                            f64::from(samples[r as usize * ch + channel]),
                        ))
                    }
                    SampleStorage::Disk(storage) => storage
                        .sample_pair(l, r, channel)
                        .map(|(a, b)| (f64::from(a), f64::from(b))),
                }
            }
        }
    }

    /// Read up to `N` frames for one channel with a single disk-cache lock.
    /// `None` entries return `0.0`.
    pub(crate) fn sample_window<const N: usize>(
        &self,
        indices: [Option<u64>; N],
        channel: usize,
    ) -> Result<[f64; N], PlanError> {
        debug_assert!(channel < usize::from(self.channels));
        match &self.storage {
            SampleStorage::Memory(samples) => {
                let ch = usize::from(self.channels);
                let mut out = [0.0; N];
                for (slot, index) in out.iter_mut().zip(indices) {
                    if let Some(frame) = index {
                        debug_assert!(frame < self.frames);
                        *slot = f64::from(samples[frame as usize * ch + channel]);
                    }
                }
                Ok(out)
            }
            SampleStorage::Disk(storage) => storage.sample_window(indices, channel),
        }
    }

    /// Read an interleaved `f32` slice `[start, end)` from either memory or
    /// disk storage, validating bounds and finiteness.
    pub(crate) fn read_interleaved_f32(&self, start: u64, end: u64) -> Result<Vec<f32>, PlanError> {
        if start >= end || end > self.frames {
            return Err(PlanError {
                code: "E_RANGE".into(),
                path: "audio.source".into(),
                message: "source slice must satisfy 0 <= start < end <= asset frames".into(),
                span: None,
            });
        }
        let ch = usize::from(self.channels);
        let frames = usize::try_from(end - start).map_err(|_| PlanError {
            code: "E_RESOURCE_LIMIT".into(),
            path: "audio.source".into(),
            message: "audio slice length overflow".into(),
            span: None,
        })?;
        let count = frames.checked_mul(ch).ok_or_else(|| PlanError {
            code: "E_RESOURCE_LIMIT".into(),
            path: "audio.source".into(),
            message: "audio slice sample count overflow".into(),
            span: None,
        })?;
        match &self.storage {
            SampleStorage::Memory(samples) => {
                let first = (start as usize).checked_mul(ch).ok_or_else(|| PlanError {
                    code: "E_RESOURCE_LIMIT".into(),
                    path: "audio.source".into(),
                    message: "audio slice offset overflow".into(),
                    span: None,
                })?;
                Ok(samples[first..first + count].to_vec())
            }
            SampleStorage::Disk(storage) => {
                let mut out = Vec::new();
                out.try_reserve_exact(count).map_err(|_| PlanError {
                    code: "E_RESOURCE_LIMIT".into(),
                    path: "audio.source".into(),
                    message: "cannot allocate interleaved audio slice".into(),
                    span: None,
                })?;
                let mut state = storage
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for frame in start..end {
                    for channel in 0..ch {
                        out.push(storage.read_sample_locked(&mut state, frame, channel)?);
                    }
                }
                Ok(out)
            }
        }
    }
}

fn allocate_cache_pages(
    total_bytes: usize,
    page_payload_bytes: usize,
    asset_id: &str,
) -> Result<(usize, Box<[CachePage]>), PlanError> {
    let allocated_page_bytes = page_payload_bytes.min(total_bytes);
    let page_count = if total_bytes == 0 {
        1
    } else {
        total_bytes
            .div_ceil(page_payload_bytes)
            .clamp(1, CACHE_PAGE_COUNT)
    };
    let mut pages = Vec::new();
    pages.try_reserve_exact(page_count).map_err(|_| PlanError {
        code: "E_RESOURCE_LIMIT".into(),
        path: format!("audio_assets.{asset_id}"),
        message: format!("cannot allocate {page_count} PCM cache page slots"),
        span: None,
    })?;
    for _ in 0..page_count {
        pages.push(CachePage::new(allocated_page_bytes, asset_id)?);
    }
    Ok((allocated_page_bytes, pages.into_boxed_slice()))
}

impl DiskStorage {
    fn from_snapshot(
        asset: &AudioAsset,
        snapshot: &crate::disk_media::DiskAsset,
    ) -> Result<Self, PlanError> {
        let frame_bytes = usize::from(asset.channels) * std::mem::size_of::<f32>();
        let page_payload_bytes = (TARGET_PAGE_PAYLOAD_BYTES / frame_bytes) * frame_bytes;
        let page_frames = (page_payload_bytes / frame_bytes) as u64;
        let (allocated_page_bytes, pages) =
            allocate_cache_pages(snapshot.bytes as usize, page_payload_bytes, &asset.id)?;
        let file = snapshot.file.try_clone().map_err(|error| {
            disk_error(
                &asset.id,
                format!("cannot clone media snapshot handle: {error}"),
            )
        })?;
        Ok(Self {
            asset_id: asset.id.clone(),
            frames: asset.frames,
            frame_bytes,
            page_frames,
            page_payload_bytes: allocated_page_bytes,
            state: Mutex::new(DiskState {
                file,
                pages,
                next_victim: 0,
                last_slot: 0,
            }),
        })
    }

    #[cfg(feature = "native")]
    fn new(asset: &AudioAsset) -> Result<Self, PlanError> {
        let frame_bytes = usize::from(asset.channels) * std::mem::size_of::<f32>();
        let page_payload_bytes = (TARGET_PAGE_PAYLOAD_BYTES / frame_bytes) * frame_bytes;
        let page_frames = (page_payload_bytes / frame_bytes) as u64;
        let (allocated_page_bytes, pages) =
            allocate_cache_pages(asset.bytes.len(), page_payload_bytes, &asset.id)?;
        let mut file = tempfile::tempfile().map_err(|error| {
            disk_error(
                &asset.id,
                format!("cannot create private PCM snapshot: {error}"),
            )
        })?;
        file.write_all(&asset.bytes).map_err(|error| {
            disk_error(
                &asset.id,
                format!("cannot write exact PCM snapshot bytes: {error}"),
            )
        })?;
        file.flush().map_err(|error| {
            disk_error(
                &asset.id,
                format!("cannot flush exact PCM snapshot bytes: {error}"),
            )
        })?;
        file.seek(SeekFrom::Start(0)).map_err(|error| {
            disk_error(
                &asset.id,
                format!("cannot rewind private PCM snapshot: {error}"),
            )
        })?;
        Ok(Self {
            asset_id: asset.id.clone(),
            frames: asset.frames,
            frame_bytes,
            page_frames,
            page_payload_bytes: allocated_page_bytes,
            state: Mutex::new(DiskState {
                file,
                pages,
                next_victim: 0,
                last_slot: 0,
            }),
        })
    }

    #[cfg(not(feature = "native"))]
    fn new(asset: &AudioAsset) -> Result<Self, PlanError> {
        Err(disk_error(
            &asset.id,
            "disk audio storage requires the `native` feature",
        ))
    }

    fn read_sample_locked(
        &self,
        state: &mut DiskState,
        frame: u64,
        channel: usize,
    ) -> Result<f32, PlanError> {
        debug_assert!(frame < self.frames);
        let page_start = (frame / self.page_frames) * self.page_frames;
        let slot = if state.pages[state.last_slot].start_frame == Some(page_start) {
            state.last_slot
        } else if let Some(slot) = state
            .pages
            .iter()
            .position(|page| page.start_frame == Some(page_start))
        {
            state.last_slot = slot;
            slot
        } else {
            let slot = state
                .pages
                .iter()
                .position(|page| page.start_frame.is_none())
                .unwrap_or(state.next_victim);
            let frames_to_read = self.page_frames.min(self.frames - page_start);
            let bytes_to_read = frames_to_read as usize * self.frame_bytes;
            let byte_offset = page_start * self.frame_bytes as u64;
            let DiskState {
                file,
                pages,
                next_victim,
                last_slot,
            } = state;
            pages[slot].start_frame = None;
            pages[slot].valid_bytes = 0;
            #[cfg(unix)]
            let read_result = {
                use std::os::unix::fs::FileExt;
                file.read_exact_at(&mut pages[slot].bytes[..bytes_to_read], byte_offset)
            };
            #[cfg(not(unix))]
            let read_result = file.seek(SeekFrom::Start(byte_offset)).and_then(|_| {
                std::io::Read::read_exact(file, &mut pages[slot].bytes[..bytes_to_read])
            });
            read_result.map_err(|error| {
                disk_error(
                    &self.asset_id,
                    format!(
                        "cannot read PCM snapshot bytes {byte_offset}..{}: {error}",
                        byte_offset + bytes_to_read as u64
                    ),
                )
            })?;
            pages[slot].start_frame = Some(page_start);
            pages[slot].valid_bytes = bytes_to_read;
            *next_victim = (slot + 1) % pages.len();
            *last_slot = slot;
            slot
        };
        let byte_in_page =
            (frame - page_start) as usize * self.frame_bytes + channel * std::mem::size_of::<f32>();
        let page = &state.pages[slot];
        debug_assert_eq!(page.bytes.len(), self.page_payload_bytes);
        debug_assert!(byte_in_page + 4 <= page.valid_bytes);
        Ok(f32::from_le_bytes(
            page.bytes[byte_in_page..byte_in_page + 4]
                .try_into()
                .unwrap(),
        ))
    }

    fn sample(&self, frame: u64, channel: usize) -> Result<f32, PlanError> {
        let mut state = self.state.lock().map_err(|_| {
            disk_error(
                &self.asset_id,
                "cannot lock the private PCM page cache after poisoning",
            )
        })?;
        self.read_sample_locked(&mut state, frame, channel)
    }

    fn sample_pair(&self, left: u64, right: u64, channel: usize) -> Result<(f32, f32), PlanError> {
        let mut state = self.state.lock().map_err(|_| {
            disk_error(
                &self.asset_id,
                "cannot lock the private PCM page cache after poisoning",
            )
        })?;
        let left_val = self.read_sample_locked(&mut state, left, channel)?;
        let right_val = self.read_sample_locked(&mut state, right, channel)?;
        Ok((left_val, right_val))
    }

    fn sample_window<const N: usize>(
        &self,
        indices: [Option<u64>; N],
        channel: usize,
    ) -> Result<[f64; N], PlanError> {
        let mut state = self.state.lock().map_err(|_| {
            disk_error(
                &self.asset_id,
                "cannot lock the private PCM page cache after poisoning",
            )
        })?;
        let mut out = [0.0; N];
        for (slot, index) in out.iter_mut().zip(indices) {
            if let Some(frame) = index {
                *slot = f64::from(self.read_sample_locked(&mut state, frame, channel)?);
            }
        }
        Ok(out)
    }
}

impl CachePage {
    fn new(byte_len: usize, asset_id: &str) -> Result<Self, PlanError> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(byte_len).map_err(|_| PlanError {
            code: "E_RESOURCE_LIMIT".into(),
            path: format!("audio_assets.{asset_id}"),
            message: format!("cannot allocate {byte_len}-byte PCM cache page"),
            span: None,
        })?;
        bytes.resize(byte_len, 0);
        Ok(Self {
            start_frame: None,
            valid_bytes: 0,
            bytes: bytes.into_boxed_slice(),
        })
    }
}

fn disk_error(asset_id: &str, message: impl Into<String>) -> PlanError {
    PlanError {
        code: "E_IO".into(),
        path: format!("audio_assets.{asset_id}"),
        message: message.into(),
        span: None,
    }
}

#[derive(Debug)]
pub(crate) struct OwnedAudioSlice {
    buffer: Arc<AudioBuffer>,
    start: u64,
    end: u64,
    reverse: bool,
}
impl OwnedAudioSlice {
    pub(crate) fn channels(&self) -> u8 {
        self.buffer.channels
    }
    pub(crate) fn interpolate(
        &self,
        index: u64,
        fraction: f64,
        channel: usize,
    ) -> Result<f64, PlanError> {
        AudioSlice {
            buffer: &self.buffer,
            start: self.start,
            end: self.end,
            reverse: self.reverse,
        }
        .interpolate(index, fraction, channel)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioSlice<'a> {
    buffer: &'a AudioBuffer,
    start: u64,
    end: u64,
    reverse: bool,
}

impl AudioSlice<'_> {
    fn frame_at(&self, index: u64) -> Option<u64> {
        if index >= self.end - self.start {
            return None;
        }
        Some(if self.reverse {
            self.end - 1 - index
        } else {
            self.start + index
        })
    }

    /// The caller supplies a normalized fractional coordinate and valid channel.
    /// These are programmer invariants, not unchecked source-document input.
    pub(crate) fn interpolate(
        &self,
        index: u64,
        fraction: f64,
        channel: usize,
    ) -> Result<f64, PlanError> {
        assert!(fraction.is_finite() && (0.0..1.0).contains(&fraction));
        assert!(channel < self.buffer.channels as usize);
        let Some(left_frame) = self.frame_at(index) else {
            return Ok(0.);
        };
        let right_frame = self.frame_at(index + 1);
        let (left, right) = self
            .buffer
            .sample_pair(Some(left_frame), right_frame, channel)?;
        Ok((1. - fraction) * left + fraction * right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio_asset::{AudioAsset, CORE_AUDIO_FORMAT},
        bundle::sha256_digest,
    };

    fn asset(channels: u8, values: &[f32]) -> AudioAsset {
        let bytes: Vec<_> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        AudioAsset {
            id: "sample".into(),
            format: CORE_AUDIO_FORMAT.into(),
            rate_hz: 24000,
            channels,
            frames: (values.len() / channels as usize) as u64,
            hash: sha256_digest(&bytes),
            bytes,
            disk: None,
        }
    }

    fn buffer(channels: u8, values: &[f32]) -> AudioBuffer {
        AudioBuffer::from_asset(&asset(channels, values)).unwrap()
    }

    fn disk_buffer(channels: u8, values: &[f32]) -> AudioBuffer {
        AudioBuffer::from_asset_disk(&asset(channels, values)).unwrap()
    }

    #[test]
    fn owned_slices_share_one_decoded_buffer_and_validate_once() {
        let buffer = Arc::new(buffer(1, &[1., 2., 4.]));
        let first = buffer.owned_slice(0, 3, false).unwrap();
        let second = buffer.owned_slice(1, 3, true).unwrap();
        assert!(Arc::ptr_eq(&first.buffer, &buffer));
        assert!(Arc::ptr_eq(&second.buffer, &buffer));
        assert_eq!(Arc::strong_count(&buffer), 3);
        assert_eq!(second.interpolate(0, 0.5, 0).unwrap(), 3.);
        assert!(buffer.owned_slice(1, 4, false).is_err());
    }
    #[test]
    fn mono_slice_interpolation_has_zero_neighbors_in_both_directions() {
        let b = buffer(1, &[99., 2., 6., 88.]);
        for (reverse, expected) in [(false, [2., 4., 6., 3.]), (true, [6., 4., 2., 1.])] {
            let slice = b.slice(1, 3, reverse).unwrap();
            for ((index, fraction), value) in [(0, 0.), (0, 0.5), (1, 0.), (1, 0.5)]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(slice.interpolate(index, fraction, 0).unwrap(), value);
            }
            assert_eq!(slice.interpolate(2, 0.5, 0).unwrap(), 0.);
            assert_eq!(slice.interpolate(u64::MAX, 0.5, 0).unwrap(), 0.);
        }
    }
    #[test]
    fn stereo_reverse_preserves_channel_order_and_slice_edges() {
        let b = buffer(2, &[99., 98., 2., 20., 6., 60., 88., 87.]);
        for (reverse, first, last) in [(false, [2., 20.], [6., 60.]), (true, [6., 60.], [2., 20.])]
        {
            let slice = b.slice(1, 3, reverse).unwrap();
            for channel in 0..2 {
                assert_eq!(slice.interpolate(0, 0., channel).unwrap(), first[channel]);
                assert_eq!(
                    slice.interpolate(0, 0.5, channel).unwrap(),
                    [4., 40.][channel]
                );
                assert_eq!(
                    slice.interpolate(1, 0.5, channel).unwrap(),
                    last[channel] * 0.5
                );
            }
        }
    }

    #[test]
    fn disk_stereo_sampling_preserves_forward_reverse_and_metadata() {
        let buffer = disk_buffer(2, &[1., 10., 3., 30., 7., 70.]);
        assert_eq!(
            (
                buffer.rate_hz(),
                buffer.channels(),
                buffer.frames(),
                buffer.byte_len()
            ),
            (24000, 2, 3, 24)
        );
        assert!(matches!(buffer.storage, SampleStorage::Disk(_)));
        for (reverse, first, middle) in
            [(false, [1., 10.], [2., 20.]), (true, [7., 70.], [5., 50.])]
        {
            let slice = buffer.slice(0, 3, reverse).unwrap();
            for channel in 0..2 {
                assert_eq!(slice.interpolate(0, 0., channel).unwrap(), first[channel]);
                assert_eq!(slice.interpolate(0, 0.5, channel).unwrap(), middle[channel]);
            }
        }
    }

    #[test]
    fn disk_interpolation_crosses_a_frame_aligned_page_boundary() {
        let page_frames = TARGET_PAGE_PAYLOAD_BYTES / std::mem::size_of::<f32>();
        let mut values = vec![0.; page_frames + 1];
        values[page_frames - 1] = 2.;
        values[page_frames] = 6.;
        let buffer = disk_buffer(1, &values);
        assert_eq!(
            buffer
                .interpolate((page_frames - 1) as u64, 0.25, 0)
                .unwrap(),
            (1. - 0.25) * 2. + 0.25 * 6.
        );
        let SampleStorage::Disk(storage) = &buffer.storage else {
            unreachable!()
        };
        let state = storage.state.lock().unwrap();
        assert_eq!(storage.page_frames, page_frames as u64);
        assert_eq!(
            state
                .pages
                .iter()
                .filter_map(|page| page.start_frame)
                .collect::<Vec<_>>(),
            [0, page_frames as u64]
        );
    }

    #[test]
    fn disk_slice_right_endpoint_is_zero_before_following_asset_frames() {
        let buffer = disk_buffer(1, &[99., 2., 6., 88.]);
        let slice = buffer.slice(1, 3, false).unwrap();
        assert_eq!(slice.interpolate(1, 0.5, 0).unwrap(), 3.);
        assert_eq!(slice.interpolate(2, 0.5, 0).unwrap(), 0.);
    }

    #[test]
    fn disk_cache_is_fixed_bounded_shared_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AudioBuffer>();

        let page_frames = TARGET_PAGE_PAYLOAD_BYTES / std::mem::size_of::<f32>();
        let buffer = Arc::new(disk_buffer(
            1,
            &vec![1.; page_frames * (CACHE_PAGE_COUNT + 1) + 1],
        ));
        let first = buffer.owned_slice(0, buffer.frames(), false).unwrap();
        let second = buffer.owned_slice(0, buffer.frames(), true).unwrap();
        assert!(Arc::ptr_eq(&first.buffer, &second.buffer));
        for page in 0..=CACHE_PAGE_COUNT {
            assert_eq!(
                buffer
                    .interpolate((page * page_frames) as u64, 0., 0)
                    .unwrap(),
                1.
            );
        }
        let SampleStorage::Disk(storage) = &buffer.storage else {
            unreachable!()
        };
        let state = storage.state.lock().unwrap();
        assert_eq!(state.pages.len(), CACHE_PAGE_COUNT);
        assert_eq!(
            state
                .pages
                .iter()
                .map(|page| page.bytes.len())
                .sum::<usize>(),
            CACHE_PAGE_COUNT * TARGET_PAGE_PAYLOAD_BYTES
        );
        assert!(state.pages.iter().all(|page| page.start_frame.is_some()));
    }

    #[test]
    fn disk_read_failures_are_asset_qualified_errors_not_silence() {
        let buffer = disk_buffer(1, &[1., 2.]);
        let SampleStorage::Disk(storage) = &buffer.storage else {
            unreachable!()
        };
        storage.state.lock().unwrap().file.set_len(0).unwrap();
        let error = buffer.interpolate(0, 0., 0).unwrap_err();
        assert_eq!(error.code, "E_IO");
        assert_eq!(error.path, "audio_assets.sample");
        assert!(error.message.contains("cannot read PCM snapshot bytes"));
    }
    #[test]
    fn decoded_bits_and_metadata_are_preserved() {
        let bits = [
            0,
            0x80000000,
            1,
            0x80000001,
            2f32.to_bits(),
            (-3f32).to_bits(),
        ];
        let values: Vec<_> = bits.into_iter().map(f32::from_bits).collect();
        let b = buffer(2, &values);
        assert_eq!(
            (b.rate_hz(), b.channels(), b.frames(), b.byte_len()),
            (24000, 2, 3, 24)
        );
        let SampleStorage::Memory(samples) = &b.storage else {
            unreachable!()
        };
        assert_eq!(
            samples.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            bits
        );
    }
    #[test]
    fn rejects_empty_reversed_and_out_of_asset_slices() {
        let b = buffer(1, &[1., 2.]);
        for (a, z) in [(0, 0), (1, 1), (2, 1), (0, 3), (u64::MAX, u64::MAX)] {
            assert_eq!(b.slice(a, z, false).unwrap_err().code, "E_RANGE");
        }
        let empty = buffer(1, &[]);
        assert!(empty.slice(0, 1, false).is_err());
        assert_eq!(empty.interpolate(0, 0.5, 0).unwrap(), 0.);
        let empty_disk = disk_buffer(1, &[]);
        assert!(empty_disk.slice(0, 1, false).is_err());
        assert_eq!(empty_disk.interpolate(0, 0.5, 0).unwrap(), 0.);
    }

    #[test]
    fn disk_direct_sample_pair_and_enlarged_cache_match_memory_bit_for_bit() {
        const { assert!(CACHE_PAGE_COUNT >= 16) };
        let frame_bytes = 2 * std::mem::size_of::<f32>();
        let page_frames = TARGET_PAGE_PAYLOAD_BYTES / frame_bytes;
        let page_count = 24usize;
        let total_frames = page_frames * page_count + 7;
        let mut values = Vec::with_capacity(total_frames * 2);
        for f in 0..total_frames {
            let phase = (f as f32) * 0.001_37;
            values.push(phase.sin());
            values.push((phase * 1.3).cos());
        }
        let mem = buffer(2, &values);
        let disk = disk_buffer(2, &values);

        // Interleave polyphonic reads across 24 distinct pages (each crossing page boundaries too).
        for round in 0..3 {
            for p in 0..page_count {
                let frame = (p * page_frames + round * 13).min(total_frames - 1) as u64;
                let right = ((frame + 1) < total_frames as u64).then_some(frame + 1);
                for ch in 0..2 {
                    assert_eq!(
                        disk.sample(frame, ch).unwrap().to_bits(),
                        mem.sample(frame, ch).unwrap().to_bits()
                    );
                    let (dl, dr) = disk.sample_pair(Some(frame), right, ch).unwrap();
                    let (ml, mr) = mem.sample_pair(Some(frame), right, ch).unwrap();
                    assert_eq!(dl.to_bits(), ml.to_bits());
                    assert_eq!(dr.to_bits(), mr.to_bits());
                    assert_eq!(
                        disk.interpolate(frame, 0.375, ch).unwrap().to_bits(),
                        mem.interpolate(frame, 0.375, ch).unwrap().to_bits()
                    );
                }
            }
        }
        let SampleStorage::Disk(storage) = &disk.storage else {
            unreachable!()
        };
        let state = storage.state.lock().unwrap();
        let resident: std::collections::BTreeSet<u64> = state
            .pages
            .iter()
            .filter_map(|page| page.start_frame)
            .collect();
        assert_eq!(resident.len(), page_count);
    }
}
