//! The filter's only pin: connection, format negotiation and capability reporting.

use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use windows::core::{implement, IUnknownImpl, Interface, OutRef, Ref, GUID, HRESULT, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, E_UNEXPECTED, SIZE, S_FALSE, S_OK};
use windows::Win32::Media::DirectShow::{
    IAMBufferNegotiation, IAMBufferNegotiation_Impl, IAMStreamConfig, IAMStreamConfig_Impl, IBaseFilter, IEnumMediaTypes,
    IEnumMediaTypes_Impl, IFilterGraph, IMemAllocator, IMemInputPin, IPin, IPin_Impl, State_Stopped, ALLOCATOR_PROPERTIES,
    AMPROPERTY_PIN_CATEGORY, AUDIO_STREAM_CONFIG_CAPS, E_PROP_ID_UNSUPPORTED, E_PROP_SET_UNSUPPORTED, PINDIR_OUTPUT, PIN_DIRECTION,
    PIN_INFO, VFW_E_ALREADY_CONNECTED, VFW_E_NOT_CONNECTED, VFW_E_NOT_STOPPED, VFW_E_NO_ACCEPTABLE_TYPES, VFW_E_TYPE_NOT_ACCEPTED,
    VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, CLSID_MemoryAllocator, FORMAT_VideoInfo, MEDIATYPE_Audio, AM_MEDIA_TYPE, PIN_CATEGORY_CAPTURE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemAlloc, CLSCTX_INPROC_SERVER};

use vcam_core::audio;

use crate::filter::{Connection, Core};
use crate::media_type::{is_partial, Format, OwnedMediaType};
use crate::stream::audio_chunk_bytes;
use crate::ObjectCount;

const KSPROPERTY_SUPPORT_GET: u32 = 1;

#[implement(IPin, IAMStreamConfig, IKsPropertySet, IAMBufferNegotiation)]
pub(crate) struct OutputPin {
    core: Arc<Core>,
    _count: ObjectCount,
}

impl OutputPin {
    pub fn new(core: Arc<Core>) -> Self {
        OutputPin { core, _count: ObjectCount::new() }
    }

    fn is_video(&self) -> bool {
        self.core.device.is_video()
    }

    /// Bytes one media sample must hold for `format`.
    fn sample_size(&self, format: &Format, suggested: &ALLOCATOR_PROPERTIES) -> usize {
        match format {
            Format::Video(video) => video.frame_size(),
            Format::Audio => audio_chunk_bytes(suggested),
        }
    }

    /// Agrees on an allocator with the downstream pin, the way `CBaseOutputPin` does.
    fn negotiate_allocator(&self, peer: &IPin, format: &Format, suggested: &ALLOCATOR_PROPERTIES) -> windows::core::Result<Connection> {
        let input: IMemInputPin = peer.cast()?;
        let wanted = unsafe { input.GetAllocatorRequirements() }.unwrap_or_default();
        let allocator: IMemAllocator = match unsafe { input.GetAllocator() } {
            Ok(allocator) => allocator,
            Err(_) => unsafe { CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)? },
        };

        let size = self.sample_size(format, suggested) as i32;
        let request = ALLOCATOR_PROPERTIES {
            cBuffers: suggested.cBuffers.max(wanted.cBuffers).max(1),
            cbBuffer: size.max(wanted.cbBuffer),
            cbAlign: suggested.cbAlign.max(wanted.cbAlign).max(1),
            cbPrefix: suggested.cbPrefix.max(wanted.cbPrefix).max(0),
        };
        let actual = unsafe { allocator.SetProperties(&request)? };
        if actual.cbBuffer < size || actual.cBuffers < 1 {
            return Err(E_FAIL.into());
        }
        unsafe { input.NotifyAllocator(&allocator, false)? };
        Ok(Connection { peer: peer.clone(), input, allocator })
    }

    /// Formats to try for a connection, most preferred first.
    fn candidates(&self, requested: *const AM_MEDIA_TYPE) -> windows::core::Result<Vec<Format>> {
        let shared = self.core.lock();
        let mut ours = vec![shared.current];
        ours.extend(shared.formats.iter().copied().filter(|format| *format != shared.current));
        drop(shared);

        let Some(requested_ref) = (unsafe { requested.as_ref() }) else {
            return Ok(ours);
        };
        if is_partial(requested_ref) {
            let matching: Vec<Format> = ours.into_iter().filter(|format| unsafe { format.matches_partial(requested_ref) }).collect();
            return if matching.is_empty() { Err(VFW_E_TYPE_NOT_ACCEPTED.into()) } else { Ok(matching) };
        }
        match unsafe { Format::parse(requested, self.is_video()) } {
            Some(format) => Ok(vec![format]),
            None => Err(VFW_E_TYPE_NOT_ACCEPTED.into()),
        }
    }
}

impl IPin_Impl for OutputPin_Impl {
    fn Connect(&self, receive_pin: Ref<IPin>, media_type: *const AM_MEDIA_TYPE) -> windows::core::Result<()> {
        let peer = receive_pin.ok()?.clone();
        let suggested = {
            let shared = self.core.lock();
            if shared.connection.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            if shared.state != State_Stopped {
                return Err(VFW_E_NOT_STOPPED.into());
            }
            shared.suggested
        };

        let me: IPin = self.to_interface();
        let mut last_error: windows::core::Error = VFW_E_NO_ACCEPTABLE_TYPES.into();
        // No lock is held while calling out: the other pin is free to call back into us.
        for format in self.candidates(media_type)? {
            let offer = OwnedMediaType::new(&format);
            if let Err(error) = unsafe { peer.ReceiveConnection(&me, &offer.0) } {
                last_error = error;
                continue;
            }
            match self.negotiate_allocator(&peer, &format, &suggested) {
                Ok(connection) => {
                    let mut shared = self.core.lock();
                    shared.current = format;
                    shared.connection = Some(connection);
                    return Ok(());
                }
                Err(error) => {
                    last_error = error;
                    unsafe {
                        let _ = peer.Disconnect();
                    }
                }
            }
        }
        Err(last_error)
    }

    fn ReceiveConnection(&self, _connector: Ref<IPin>, _media_type: *const AM_MEDIA_TYPE) -> windows::core::Result<()> {
        Err(E_UNEXPECTED.into()) // Output pins initiate connections; they never receive them.
    }

    fn Disconnect(&self) -> windows::core::Result<()> {
        let connection = {
            let mut shared = self.core.lock();
            if shared.state != State_Stopped {
                return Err(VFW_E_NOT_STOPPED.into());
            }
            shared.connection.take()
        };
        if let Some(connection) = connection {
            unsafe {
                let _ = connection.allocator.Decommit();
            }
        }
        Ok(())
    }

    fn ConnectedTo(&self) -> windows::core::Result<IPin> {
        self.core.lock().connection.as_ref().map(|c| c.peer.clone()).ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }

    fn ConnectionMediaType(&self, media_type: *mut AM_MEDIA_TYPE) -> windows::core::Result<()> {
        if media_type.is_null() {
            return Err(E_POINTER.into());
        }
        let shared = self.core.lock();
        if shared.connection.is_none() {
            unsafe { media_type.write(std::mem::zeroed()) };
            return Err(VFW_E_NOT_CONNECTED.into());
        }
        unsafe { media_type.write(shared.current.to_media_type()) };
        Ok(())
    }

    fn QueryPinInfo(&self, info: *mut PIN_INFO) -> windows::core::Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let filter = {
            let shared = self.core.lock();
            unsafe { IBaseFilter::from_raw_borrowed(&shared.filter).cloned() }
        };
        let mut name = [0u16; 128];
        for (slot, unit) in name.iter_mut().zip(self.core.device.pin_name().encode_utf16()) {
            *slot = unit;
        }
        unsafe { info.write(PIN_INFO { pFilter: ManuallyDrop::new(filter), dir: PINDIR_OUTPUT, achName: name }) };
        Ok(())
    }

    fn QueryDirection(&self) -> windows::core::Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }

    fn QueryId(&self) -> windows::core::Result<PWSTR> {
        let wide: Vec<u16> = self.core.device.pin_name().encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let block = CoTaskMemAlloc(wide.len() * size_of::<u16>()) as *mut u16;
            if block.is_null() {
                return Err(E_FAIL.into());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), block, wide.len());
            Ok(PWSTR(block))
        }
    }

    fn QueryAccept(&self, media_type: *const AM_MEDIA_TYPE) -> HRESULT {
        match unsafe { Format::parse(media_type, self.is_video()) } {
            Some(_) => S_OK,
            None => S_FALSE,
        }
    }

    fn EnumMediaTypes(&self) -> windows::core::Result<IEnumMediaTypes> {
        let formats = self.candidates(std::ptr::null())?;
        Ok(MediaTypeEnum::new(Arc::new(formats), 0).into())
    }

    fn QueryInternalConnections(&self, _pins: OutRef<IPin>, _count: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EndOfStream(&self) -> windows::core::Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn BeginFlush(&self) -> windows::core::Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn EndFlush(&self) -> windows::core::Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn NewSegment(&self, _start: i64, _stop: i64, _rate: f64) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for OutputPin_Impl {
    fn SetFormat(&self, media_type: *const AM_MEDIA_TYPE) -> windows::core::Result<()> {
        let (reconnect, graph) = {
            let mut shared = self.core.lock();
            if shared.state != State_Stopped {
                return Err(VFW_E_NOT_STOPPED.into());
            }
            // A null format means "back to the default".
            let format = if media_type.is_null() {
                shared.formats[0]
            } else {
                unsafe { Format::parse(media_type, self.is_video()) }.ok_or(windows::core::Error::from(VFW_E_TYPE_NOT_ACCEPTED))?
            };
            let changed = shared.current != format;
            shared.current = format;
            let graph = unsafe { IFilterGraph::from_raw_borrowed(&shared.graph).cloned() };
            (changed && shared.connection.is_some(), graph)
        };
        if reconnect {
            if let Some(graph) = graph {
                let me: IPin = self.to_interface();
                unsafe { graph.Reconnect(&me)? };
            }
        }
        Ok(())
    }

    fn GetFormat(&self) -> windows::core::Result<*mut AM_MEDIA_TYPE> {
        let format = self.core.lock().current;
        let media_type = format.to_heap();
        if media_type.is_null() {
            return Err(E_FAIL.into());
        }
        Ok(media_type)
    }

    fn GetNumberOfCapabilities(&self, count: *mut i32, size: *mut i32) -> windows::core::Result<()> {
        if count.is_null() || size.is_null() {
            return Err(E_POINTER.into());
        }
        let formats = self.core.lock().formats.len();
        let caps_size = if self.is_video() { size_of::<VIDEO_STREAM_CONFIG_CAPS>() } else { size_of::<AUDIO_STREAM_CONFIG_CAPS>() };
        unsafe {
            *count = formats as i32;
            *size = caps_size as i32;
        }
        Ok(())
    }

    fn GetStreamCaps(&self, index: i32, media_type: *mut *mut AM_MEDIA_TYPE, caps: *mut u8) -> windows::core::Result<()> {
        if media_type.is_null() || caps.is_null() {
            return Err(E_POINTER.into());
        }
        let format = {
            let shared = self.core.lock();
            match usize::try_from(index).ok().and_then(|i| shared.formats.get(i).copied()) {
                Some(format) => format,
                None => return Err(E_INVALIDARG.into()),
            }
        };
        let heap = format.to_heap();
        if heap.is_null() {
            return Err(E_FAIL.into());
        }
        unsafe {
            *media_type = heap;
            match format {
                Format::Video(video) => {
                    let size = SIZE { cx: video.width as i32, cy: video.height as i32 };
                    let bits = (video.frame_size() as u64 * 8 * (10_000_000 / video.interval.max(1) as u64)).min(i32::MAX as u64) as i32;
                    (caps as *mut VIDEO_STREAM_CONFIG_CAPS).write_unaligned(VIDEO_STREAM_CONFIG_CAPS {
                        guid: FORMAT_VideoInfo,
                        VideoStandard: 0,
                        InputSize: size,
                        MinCroppingSize: size,
                        MaxCroppingSize: size,
                        CropGranularityX: video.width as i32,
                        CropGranularityY: video.height as i32,
                        CropAlignX: 0,
                        CropAlignY: 0,
                        MinOutputSize: size,
                        MaxOutputSize: size,
                        OutputGranularityX: 0,
                        OutputGranularityY: 0,
                        StretchTapsX: 0,
                        StretchTapsY: 0,
                        ShrinkTapsX: 0,
                        ShrinkTapsY: 0,
                        MinFrameInterval: video.interval,
                        MaxFrameInterval: video.interval,
                        MinBitsPerSecond: bits,
                        MaxBitsPerSecond: bits,
                    });
                }
                Format::Audio => {
                    (caps as *mut AUDIO_STREAM_CONFIG_CAPS).write_unaligned(AUDIO_STREAM_CONFIG_CAPS {
                        guid: MEDIATYPE_Audio,
                        MinimumChannels: audio::CHANNELS,
                        MaximumChannels: audio::CHANNELS,
                        ChannelsGranularity: audio::CHANNELS,
                        MinimumBitsPerSample: audio::BITS_PER_SAMPLE,
                        MaximumBitsPerSample: audio::BITS_PER_SAMPLE,
                        BitsPerSampleGranularity: audio::BITS_PER_SAMPLE,
                        MinimumSampleFrequency: audio::SAMPLE_RATE,
                        MaximumSampleFrequency: audio::SAMPLE_RATE,
                        SampleFrequencyGranularity: audio::SAMPLE_RATE,
                    });
                }
            }
        }
        Ok(())
    }
}

impl IKsPropertySet_Impl for OutputPin_Impl {
    fn Set(
        &self,
        _set: *const GUID,
        _id: u32,
        _instance: *const c_void,
        _instance_size: u32,
        _data: *const c_void,
        _data_size: u32,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    /// The one property capture applications ask for: "which kind of pin is this?".
    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _instance: *const c_void,
        _instance_size: u32,
        data: *mut c_void,
        data_size: u32,
        returned: *mut u32,
    ) -> windows::core::Result<()> {
        if set.is_null() {
            return Err(E_POINTER.into());
        }
        if unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        if data.is_null() && returned.is_null() {
            return Err(E_POINTER.into());
        }
        if !returned.is_null() {
            unsafe { *returned = size_of::<GUID>() as u32 };
        }
        if data.is_null() {
            return Ok(());
        }
        if (data_size as usize) < size_of::<GUID>() {
            return Err(E_UNEXPECTED.into());
        }
        unsafe { (data as *mut GUID).write_unaligned(PIN_CATEGORY_CAPTURE) };
        Ok(())
    }

    fn QuerySupported(&self, set: *const GUID, id: u32) -> windows::core::Result<u32> {
        if set.is_null() {
            return Err(E_POINTER.into());
        }
        if unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        Ok(KSPROPERTY_SUPPORT_GET)
    }
}

impl IAMBufferNegotiation_Impl for OutputPin_Impl {
    fn SuggestAllocatorProperties(&self, properties: *const ALLOCATOR_PROPERTIES) -> windows::core::Result<()> {
        let Some(properties) = (unsafe { properties.as_ref() }) else {
            return Err(E_POINTER.into());
        };
        let mut shared = self.core.lock();
        if shared.connection.is_some() {
            return Err(VFW_E_ALREADY_CONNECTED.into());
        }
        shared.suggested = *properties;
        Ok(())
    }

    fn GetAllocatorProperties(&self) -> windows::core::Result<ALLOCATOR_PROPERTIES> {
        let allocator = self.core.lock().connection.as_ref().map(|c| c.allocator.clone());
        match allocator {
            Some(allocator) => unsafe { allocator.GetProperties() },
            None => Err(VFW_E_NOT_CONNECTED.into()),
        }
    }
}

#[implement(IEnumMediaTypes)]
struct MediaTypeEnum {
    formats: Arc<Vec<Format>>,
    position: AtomicUsize,
    _count: ObjectCount,
}

impl MediaTypeEnum {
    fn new(formats: Arc<Vec<Format>>, position: usize) -> Self {
        MediaTypeEnum { formats, position: AtomicUsize::new(position), _count: ObjectCount::new() }
    }
}

impl IEnumMediaTypes_Impl for MediaTypeEnum_Impl {
    fn Next(&self, count: u32, media_types: *mut *mut AM_MEDIA_TYPE, fetched: *mut u32) -> HRESULT {
        if media_types.is_null() || (count > 1 && fetched.is_null()) {
            return E_POINTER;
        }
        let mut delivered = 0u32;
        while delivered < count {
            let position = self.position.load(Ordering::SeqCst);
            let Some(format) = self.formats.get(position) else {
                break;
            };
            let heap = format.to_heap();
            if heap.is_null() {
                break;
            }
            unsafe { media_types.add(delivered as usize).write(heap) };
            self.position.store(position + 1, Ordering::SeqCst);
            delivered += 1;
        }
        if !fetched.is_null() {
            unsafe { *fetched = delivered };
        }
        if delivered == count {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, count: u32) -> windows::core::Result<()> {
        let target = self.position.load(Ordering::SeqCst).saturating_add(count as usize);
        self.position.store(target.min(self.formats.len()), Ordering::SeqCst);
        if target > self.formats.len() {
            return Err(E_FAIL.into());
        }
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.position.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumMediaTypes> {
        Ok(MediaTypeEnum::new(self.formats.clone(), self.position.load(Ordering::SeqCst)).into())
    }
}
