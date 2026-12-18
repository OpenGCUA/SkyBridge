//! Low-latency Bridge-side physical speaker playout for `24,000 Hz` mono `s16le` TTS audio.
//!
//! Lives inside the agent-independent `sky-bridge` daemon so any out-of-process Agent Server
//! (via `/bridge-sidecar/v1/tts-pcm24k`) shares instant Menu Bar mute/unmute and zero-stutter
//! barge-in flushing on the Mac host's physical speakers.

use sky_bridge_server_kit::TtsObserver;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

pub const LOCAL_AUDIO_SAMPLE_RATE_HZ: u32 = 24_000;
pub const BUFFER_FRAMES_10MS: usize = 240;
pub const AUDIO_QUEUE_BUFFER_COUNT: usize = 4;
const MAX_QUEUED_SAMPLES_24K: usize = 24_000 * 45;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputAudioDeviceInfo {
    pub id: u32,
    pub name: String,
    pub uid: String,
    pub is_default: bool,
    pub is_virtual_loopback: bool,
}

struct AudioRingState {
    samples: Mutex<VecDeque<i16>>,
    shutting_down: AtomicBool,
    played_samples: AtomicU64,
    pushed_samples: AtomicU64,
    flush_count: AtomicU64,
}

impl Default for AudioRingState {
    fn default() -> Self {
        Self {
            samples: Mutex::new(VecDeque::with_capacity(24_000 * 4)),
            shutting_down: AtomicBool::new(false),
            played_samples: AtomicU64::new(0),
            pushed_samples: AtomicU64::new(0),
            flush_count: AtomicU64::new(0),
        }
    }
}

pub fn is_virtual_loopback_device(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("blackhole")
        || lower.contains("soundflower")
        || lower.contains("loopback")
        || lower.contains("vb-cable")
}

pub struct LocalAudioPlayer {
    enabled: AtomicBool,
    preferred_device: Option<String>,
    selected_device: Option<OutputAudioDeviceInfo>,
    ring: Arc<AudioRingState>,
    #[cfg(target_os = "macos")]
    backend: Mutex<Option<macos::MacAudioQueueHandle>>,
}

impl LocalAudioPlayer {
    pub fn new(enabled: bool, preferred_device: Option<&str>) -> Arc<Self> {
        let preferred = preferred_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        #[cfg(target_os = "macos")]
        let selected_device = {
            let chosen = macos::select_output_device(preferred.as_deref());
            if let Some(ref dev) = chosen {
                info!(
                    stage = "local_audio_device_selected",
                    enabled,
                    device_name = %dev.name,
                    device_uid = %dev.uid,
                    is_system_default = dev.is_default,
                    bypassed_virtual_default = !dev.is_default,
                    sample_rate_hz = LOCAL_AUDIO_SAMPLE_RATE_HZ,
                    "configured Bridge CoreAudio physical speaker output"
                );
            }
            chosen
        };

        #[cfg(not(target_os = "macos"))]
        let selected_device = None;

        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            preferred_device: preferred,
            selected_device,
            ring: Arc::new(AudioRingState::default()),
            #[cfg(target_os = "macos")]
            backend: Mutex::new(None),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.flush();
        }
    }

    pub fn selected_device(&self) -> Option<&OutputAudioDeviceInfo> {
        self.selected_device.as_ref()
    }

    pub fn device_name(&self) -> String {
        #[cfg(target_os = "macos")]
        if let Some(dev) = macos::select_output_device(self.preferred_device.as_deref()) {
            return dev.name;
        }
        self.selected_device
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "System Default Speaker".to_owned())
    }

    pub fn pushed_samples(&self) -> u64 {
        self.ring.pushed_samples.load(Ordering::Relaxed)
    }

    pub fn played_samples(&self) -> u64 {
        self.ring.played_samples.load(Ordering::Relaxed)
    }

    pub fn flush_count(&self) -> u64 {
        self.ring.flush_count.load(Ordering::Relaxed)
    }

    pub fn queued_samples(&self) -> usize {
        self.ring.samples.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub fn push_pcm24k_mono(&self, samples: &[i16]) {
        if !self.is_enabled() || samples.is_empty() {
            return;
        }

        {
            let Ok(mut q) = self.ring.samples.lock() else {
                return;
            };
            let overflow = (q.len() + samples.len()).saturating_sub(MAX_QUEUED_SAMPLES_24K);
            if overflow > 0 {
                let drain_n = overflow.min(q.len());
                q.drain(..drain_n);
            }
            q.extend(samples.iter().copied());
        }
        self.ring
            .pushed_samples
            .fetch_add(samples.len() as u64, Ordering::Relaxed);

        #[cfg(target_os = "macos")]
        {
            let Ok(mut guard) = self.backend.lock() else {
                return;
            };
            if guard.is_none() {
                // Re-resolve active physical output device lazily each time playback starts so we
                // track live AirPods <-> MacBook Speaker route changes. Only pin `CurrentDevice`
                // when an explicit override was requested or when bypassing a virtual loopback
                // default (BlackHole/Soundflower); otherwise let CoreAudio follow the system
                // default output automatically.
                let resolved = macos::select_output_device(self.preferred_device.as_deref());
                let explicit_uid = resolved.as_ref().and_then(|dev| {
                    if self.preferred_device.is_some() || !dev.is_default {
                        Some(dev.uid.as_str())
                    } else {
                        None
                    }
                });
                self.ring.shutting_down.store(false, Ordering::Release);
                match macos::MacAudioQueueHandle::start(Arc::clone(&self.ring), explicit_uid) {
                    Ok(handle) => {
                        *guard = Some(handle);
                    }
                    Err(err) => {
                        warn!(error = %err, "failed starting macOS AudioQueue speaker output");
                    }
                }
            }
        }
    }

    pub fn flush(&self) {
        let cleared = if let Ok(mut q) = self.ring.samples.lock() {
            let len = q.len();
            q.clear();
            len
        } else {
            0
        };
        self.ring.flush_count.fetch_add(1, Ordering::Relaxed);

        // CRITICAL CoreAudio fix: NEVER call `AudioQueueReset` while buffers are live because
        // macOS rejects `AudioQueueEnqueueBuffer` inside callbacks during reset with `-66632`
        // (`kAudioQueueErr_EnqueueDuringReset`), permanently starving all 4 buffers until daemon
        // restart. Instead, drop and dispose the AudioQueue cleanly (instant 0 ms stop + frees
        // Bluetooth A2DP/HFP link while idle) and recreate it lazily on the next TTS burst.
        #[cfg(target_os = "macos")]
        {
            if let Ok(mut guard) = self.backend.lock() {
                let _ = guard.take();
            }
        }

        if cleared > 0 {
            debug!(
                cleared_samples_24k = cleared,
                "flushed and reset Bridge CoreAudio speaker queue"
            );
        }
    }
}

impl TtsObserver for LocalAudioPlayer {
    fn on_tts_pcm24k(&self, samples: &[i16]) {
        self.push_pcm24k_mono(samples);
    }

    fn on_tts_flush(&self) {
        self.flush();
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{
        is_virtual_loopback_device, AudioRingState, OutputAudioDeviceInfo,
        AUDIO_QUEUE_BUFFER_COUNT, BUFFER_FRAMES_10MS, LOCAL_AUDIO_SAMPLE_RATE_HZ,
    };
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    type OSStatus = i32;
    type AudioObjectID = u32;
    type CFIndex = isize;
    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    const K_AUDIO_DEVICE_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;

    const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
    const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");
    const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = u32::from_be_bytes(*b"lnam");
    const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = u32::from_be_bytes(*b"uid ");
    const K_AUDIO_DEVICE_PROPERTY_STREAMS: u32 = u32::from_be_bytes(*b"stm#");

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    const K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");

    #[repr(C)]
    struct AudioObjectPropertyAddress {
        m_selector: u32,
        m_scope: u32,
        m_element: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioStreamBasicDescription {
        m_sample_rate: f64,
        m_format_id: u32,
        m_format_flags: u32,
        m_bytes_per_packet: u32,
        m_frames_per_packet: u32,
        m_bytes_per_frame: u32,
        m_channels_per_frame: u32,
        m_bits_per_channel: u32,
        m_reserved: u32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        m_audio_data_bytes_capacity: u32,
        m_audio_data: *mut c_void,
        m_audio_data_byte_size: u32,
        m_user_data: *mut c_void,
        m_packet_description_capacity: u32,
        m_packet_descriptions: *mut c_void,
        m_packet_description_count: u32,
    }

    type AudioQueueOutputCallback = unsafe extern "C" fn(
        in_user_data: *mut c_void,
        in_aq: AudioQueueRef,
        in_buffer: AudioQueueBufferRef,
    );

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut i8,
            buffer_size: CFIndex,
            encoding: u32,
        ) -> u8;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyDataSize(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> OSStatus;

        fn AudioObjectGetPropertyData(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *mut c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> OSStatus;

        fn AudioQueueSetProperty(
            in_aq: AudioQueueRef,
            in_id: u32,
            in_data: *const c_void,
            in_data_size: u32,
        ) -> OSStatus;

        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OSStatus;

        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> OSStatus;

        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
    }

    unsafe fn cfstring_to_string_and_release(cf_str: CFStringRef) -> Option<String> {
        if cf_str.is_null() {
            return None;
        }
        let len = CFStringGetLength(cf_str);
        let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        let result = if max_bytes > 0 {
            let mut buf = vec![0u8; max_bytes as usize];
            let ok = CFStringGetCString(
                cf_str,
                buf.as_mut_ptr() as *mut i8,
                max_bytes,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok != 0 {
                let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                Some(String::from_utf8_lossy(&buf[..nul_pos]).into_owned())
            } else {
                None
            }
        } else {
            Some(String::new())
        };
        CFRelease(cf_str as CFTypeRef);
        result
    }

    fn device_cfstring_property(device_id: AudioObjectID, selector: u32) -> Option<String> {
        let addr = AudioObjectPropertyAddress {
            m_selector: selector,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut cf_str: CFStringRef = ptr::null();
        let mut size = std::mem::size_of::<CFStringRef>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                device_id,
                &addr,
                0,
                ptr::null(),
                &mut size,
                &mut cf_str as *mut CFStringRef as *mut c_void,
            )
        };
        if status != 0 || cf_str.is_null() {
            return None;
        }
        unsafe { cfstring_to_string_and_release(cf_str) }
    }

    fn device_has_output_streams(device_id: AudioObjectID) -> bool {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_STREAMS,
            m_scope: K_AUDIO_DEVICE_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size: u32 = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(device_id, &addr, 0, ptr::null(), &mut data_size)
        };
        status == 0 && data_size >= std::mem::size_of::<AudioObjectID>() as u32
    }

    fn default_output_device_id() -> Option<AudioObjectID> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut dev_id: AudioObjectID = 0;
        let mut size = std::mem::size_of::<AudioObjectID>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                ptr::null(),
                &mut size,
                &mut dev_id as *mut AudioObjectID as *mut c_void,
            )
        };
        if status == 0 && dev_id != 0 {
            Some(dev_id)
        } else {
            None
        }
    }

    pub fn enumerate_output_devices() -> Vec<OutputAudioDeviceInfo> {
        let default_id = default_output_device_id();
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size: u32 = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                ptr::null(),
                &mut data_size,
            )
        };
        if status != 0 || data_size == 0 {
            return Vec::new();
        }
        let count = data_size as usize / std::mem::size_of::<AudioObjectID>();
        let mut ids = vec![0u32; count];
        let status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                ptr::null(),
                &mut data_size,
                ids.as_mut_ptr() as *mut c_void,
            )
        };
        if status != 0 {
            return Vec::new();
        }

        let mut out = Vec::new();
        for id in ids {
            if id == 0 || !device_has_output_streams(id) {
                continue;
            }
            let Some(uid) = device_cfstring_property(id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID) else {
                continue;
            };
            let name = device_cfstring_property(id, K_AUDIO_OBJECT_PROPERTY_NAME)
                .unwrap_or_else(|| uid.clone());
            let is_virtual = is_virtual_loopback_device(&name) || is_virtual_loopback_device(&uid);
            out.push(OutputAudioDeviceInfo {
                id,
                name,
                uid,
                is_default: Some(id) == default_id,
                is_virtual_loopback: is_virtual,
            });
        }
        out
    }

    pub fn select_output_device(preferred: Option<&str>) -> Option<OutputAudioDeviceInfo> {
        let devices = enumerate_output_devices();
        select_from_device_list(&devices, preferred)
    }

    pub fn select_from_device_list(
        devices: &[OutputAudioDeviceInfo],
        preferred: Option<&str>,
    ) -> Option<OutputAudioDeviceInfo> {
        if devices.is_empty() {
            return None;
        }
        if let Some(pref) = preferred {
            let needle = pref.to_ascii_lowercase();
            if let Some(matched) = devices.iter().find(|d| {
                d.name.to_ascii_lowercase().contains(&needle)
                    || d.uid.to_ascii_lowercase().contains(&needle)
            }) {
                return Some(matched.clone());
            }
        }
        if let Some(def) = devices.iter().find(|d| d.is_default && !d.is_virtual_loopback) {
            return Some(def.clone());
        }
        if let Some(speaker) = devices.iter().find(|d| {
            if d.is_virtual_loopback {
                return false;
            }
            let lower = d.name.to_ascii_lowercase();
            d.name.contains("扬声器")
                || d.name.contains("耳机")
                || lower.contains("speaker")
                || lower.contains("headphone")
                || lower.contains("airpods")
        }) {
            return Some(speaker.clone());
        }
        devices
            .iter()
            .find(|d| !d.is_virtual_loopback)
            .or_else(|| devices.first())
            .cloned()
    }

    pub struct MacAudioQueueHandle {
        queue: AudioQueueRef,
        ring: Arc<AudioRingState>,
        raw_user_data: *const AudioRingState,
    }

    unsafe impl Send for MacAudioQueueHandle {}

    impl MacAudioQueueHandle {
        pub fn start(ring: Arc<AudioRingState>, device_uid: Option<&str>) -> Result<Self, String> {
            let format = AudioStreamBasicDescription {
                m_sample_rate: LOCAL_AUDIO_SAMPLE_RATE_HZ as f64,
                m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                m_format_flags: K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER
                    | K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED,
                m_bytes_per_packet: 2,
                m_frames_per_packet: 1,
                m_bytes_per_frame: 2,
                m_channels_per_frame: 1,
                m_bits_per_channel: 16,
                m_reserved: 0,
            };

            let raw_user_data = Arc::into_raw(Arc::clone(&ring));
            let mut queue: AudioQueueRef = ptr::null_mut();
            let status = unsafe {
                AudioQueueNewOutput(
                    &format,
                    audio_queue_output_callback,
                    raw_user_data as *mut c_void,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    &mut queue,
                )
            };
            if status != 0 || queue.is_null() {
                unsafe {
                    drop(Arc::from_raw(raw_user_data));
                }
                return Err(format!("AudioQueueNewOutput failed with OSStatus {status}"));
            }

            if let Some(uid) = device_uid.filter(|s| !s.is_empty()) {
                unsafe {
                    let cf_uid = CFStringCreateWithBytes(
                        ptr::null(),
                        uid.as_ptr(),
                        uid.len() as CFIndex,
                        K_CF_STRING_ENCODING_UTF8,
                        0,
                    );
                    if !cf_uid.is_null() {
                        let _ = AudioQueueSetProperty(
                            queue,
                            K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE,
                            &cf_uid as *const CFStringRef as *const c_void,
                            std::mem::size_of::<CFStringRef>() as u32,
                        );
                        CFRelease(cf_uid as CFTypeRef);
                    }
                }
            }

            let buffer_bytes = (BUFFER_FRAMES_10MS * std::mem::size_of::<i16>()) as u32;
            for _ in 0..AUDIO_QUEUE_BUFFER_COUNT {
                let mut buf_ref: AudioQueueBufferRef = ptr::null_mut();
                let alloc_status =
                    unsafe { AudioQueueAllocateBuffer(queue, buffer_bytes, &mut buf_ref) };
                if alloc_status != 0 || buf_ref.is_null() {
                    unsafe {
                        let _ = AudioQueueDispose(queue, 1);
                        drop(Arc::from_raw(raw_user_data));
                    }
                    return Err(format!(
                        "AudioQueueAllocateBuffer failed with OSStatus {alloc_status}"
                    ));
                }
                unsafe {
                    fill_audio_queue_buffer(&ring, buf_ref);
                    let enq_status = AudioQueueEnqueueBuffer(queue, buf_ref, 0, ptr::null());
                    if enq_status != 0 {
                        let _ = AudioQueueDispose(queue, 1);
                        drop(Arc::from_raw(raw_user_data));
                        return Err(format!(
                            "AudioQueueEnqueueBuffer failed with OSStatus {enq_status}"
                        ));
                    }
                }
            }

            let start_status = unsafe { AudioQueueStart(queue, ptr::null()) };
            if start_status != 0 {
                unsafe {
                    let _ = AudioQueueDispose(queue, 1);
                    drop(Arc::from_raw(raw_user_data));
                }
                return Err(format!("AudioQueueStart failed with OSStatus {start_status}"));
            }

            Ok(Self {
                queue,
                ring,
                raw_user_data,
            })
        }
    }

    impl Drop for MacAudioQueueHandle {
        fn drop(&mut self) {
            self.ring.shutting_down.store(true, Ordering::Release);
            if !self.queue.is_null() {
                unsafe {
                    let _ = AudioQueueStop(self.queue, 1);
                    let _ = AudioQueueDispose(self.queue, 1);
                }
                self.queue = ptr::null_mut();
            }
            if !self.raw_user_data.is_null() {
                unsafe {
                    drop(Arc::from_raw(self.raw_user_data));
                }
                self.raw_user_data = ptr::null();
            }
        }
    }

    unsafe fn fill_audio_queue_buffer(ring: &AudioRingState, buf_ref: AudioQueueBufferRef) {
        let buf = &mut *buf_ref;
        let cap_samples =
            (buf.m_audio_data_bytes_capacity as usize) / std::mem::size_of::<i16>();
        let target_samples = cap_samples.min(BUFFER_FRAMES_10MS);
        let out_slice =
            std::slice::from_raw_parts_mut(buf.m_audio_data as *mut i16, target_samples);

        let mut copied = 0usize;
        if let Ok(mut q) = ring.samples.try_lock() {
            while copied < target_samples {
                if let Some(sample) = q.pop_front() {
                    out_slice[copied] = sample;
                    copied += 1;
                } else {
                    break;
                }
            }
        }
        if copied > 0 {
            ring.played_samples
                .fetch_add(copied as u64, Ordering::Relaxed);
        }
        for s in &mut out_slice[copied..] {
            *s = 0;
        }
        buf.m_audio_data_byte_size = (target_samples * std::mem::size_of::<i16>()) as u32;
    }

    unsafe extern "C" fn audio_queue_output_callback(
        in_user_data: *mut c_void,
        in_aq: AudioQueueRef,
        in_buffer: AudioQueueBufferRef,
    ) {
        if in_user_data.is_null() || in_aq.is_null() || in_buffer.is_null() {
            return;
        }
        let ring = &*(in_user_data as *const AudioRingState);
        if ring.shutting_down.load(Ordering::Acquire) {
            return;
        }
        fill_audio_queue_buffer(ring, in_buffer);
        if !ring.shutting_down.load(Ordering::Acquire) {
            let _ = AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, ptr::null());
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn virtual_default_device_is_bypassed_for_physical_speakers() {
            let devices = vec![
                OutputAudioDeviceInfo {
                    id: 10,
                    name: "BlackHole 2ch".into(),
                    uid: "BlackHole2ch_UID".into(),
                    is_default: true,
                    is_virtual_loopback: true,
                },
                OutputAudioDeviceInfo {
                    id: 20,
                    name: "Mac mini扬声器".into(),
                    uid: "BuiltInSpeakerDevice".into(),
                    is_default: false,
                    is_virtual_loopback: false,
                },
            ];
            let selected = select_from_device_list(&devices, None).unwrap();
            assert_eq!(selected.uid, "BuiltInSpeakerDevice");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_mute_toggle_flushes_and_blocks_pushes() {
        let player = LocalAudioPlayer::new(true, None);
        assert!(player.is_enabled());
        player.set_enabled(false);
        assert!(!player.is_enabled());
        player.push_pcm24k_mono(&[100, -100]);
        assert_eq!(player.pushed_samples(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn audio_queue_continues_playing_cleanly_after_flush() {
        let player = LocalAudioPlayer::new(true, None);
        if player.selected_device().is_none() {
            return;
        }
        let silence = vec![0i16; 2400]; // 100 ms of silent 24 kHz PCM
        player.push_pcm24k_mono(&silence);
        std::thread::sleep(std::time::Duration::from_millis(120));
        player.flush();
        let after_flush = player.played_samples();

        // Pushing a second burst after flush MUST still be drained by CoreAudio (no -66632 stall)
        player.push_pcm24k_mono(&silence);
        std::thread::sleep(std::time::Duration::from_millis(220));
        assert!(
            player.played_samples() > after_flush,
            "AudioQueue stalled after flush (before={after_flush}, after={})",
            player.played_samples()
        );
        player.flush();
    }
}
