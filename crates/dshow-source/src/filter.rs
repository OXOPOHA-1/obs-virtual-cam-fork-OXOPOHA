//! The source filter: state machine, clock and the list of its single pin.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::core::{implement, Interface, Ref, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, E_POINTER, S_FALSE, S_OK};
use windows::Win32::Media::DirectShow::{
    IAMFilterMiscFlags, IAMFilterMiscFlags_Impl, IBaseFilter, IBaseFilter_Impl, IEnumPins, IEnumPins_Impl, IFilterGraph, IMediaFilter_Impl,
    IMemAllocator, IMemInputPin, IPin, State_Paused, State_Running, State_Stopped, ALLOCATOR_PROPERTIES, AM_FILTER_MISC_FLAGS_IS_SOURCE,
    FILTER_INFO, FILTER_STATE, VFW_E_NOT_FOUND, VFW_E_NO_CLOCK,
};
use windows::Win32::Media::IReferenceClock;
use windows::Win32::System::Com::IPersist_Impl;

use vcam_core::clock;
use vcam_core::convert::PixelFormat;
use vcam_core::video::VideoReader;

use crate::device::Device;
use crate::media_type::{Format, VideoFormat, DEFAULT_INTERVAL};
use crate::pin::OutputPin;
use crate::stream::Worker;
use crate::{ComSend, ObjectCount};

/// Resolutions always on offer, besides whatever OBS is sending right now.
const STANDARD_SIZES: [(u32, u32); 4] = [(1920, 1080), (1280, 720), (960, 540), (640, 360)];

/// A live connection to a downstream input pin.
pub(crate) struct Connection {
    pub peer: IPin,
    pub input: IMemInputPin,
    pub allocator: IMemAllocator,
}

/// Everything guarded by the filter lock.
pub(crate) struct Shared {
    pub state: FILTER_STATE,
    pub clock: Option<IReferenceClock>,
    /// The graph we were added to. Deliberately not reference-counted: the graph owns us.
    pub graph: *mut c_void,
    /// The filter object itself, so the pin can hand it out. Cleared when the filter dies.
    pub filter: *mut c_void,
    pub name: [u16; 128],
    /// Formats listed by `IAMStreamConfig`, most preferred first.
    pub formats: Vec<Format>,
    /// The connected format, or the one a connection would try first.
    pub current: Format,
    pub connection: Option<Connection>,
    /// Buffer size an application asked for through `IAMBufferNegotiation` (audio only).
    pub suggested: ALLOCATOR_PROPERTIES,
    pub worker: Option<Worker>,
}

// The raw pointers are only dereferenced while the lock is held; see the field comments.
unsafe impl Send for Shared {}

/// State shared by the filter object, its pin and the streaming thread.
pub(crate) struct Core {
    pub device: Device,
    shared: Mutex<Shared>,
    /// Mirrors `state == State_Running` for the streaming thread, which must not take the lock.
    pub running: AtomicBool,
    /// Reference time at which stream time zero occurs, as passed to `Run`.
    pub run_start: AtomicI64,
    /// Our own clock's reading when `Run` was called, used when the graph has no clock.
    pub run_clock: AtomicU64,
    /// Bumped on every `Run`, so the streaming thread can mark a discontinuity.
    pub run_generation: AtomicU32,
}

impl Core {
    fn new(device: Device) -> Self {
        let formats = match device {
            Device::Camera(index) => video_formats(index),
            Device::Audio => vec![Format::Audio],
        };
        Core {
            device,
            shared: Mutex::new(Shared {
                state: State_Stopped,
                clock: None,
                graph: std::ptr::null_mut(),
                filter: std::ptr::null_mut(),
                name: [0; 128],
                current: formats[0],
                formats,
                connection: None,
                suggested: ALLOCATOR_PROPERTIES { cBuffers: -1, cbBuffer: -1, cbAlign: -1, cbPrefix: -1 },
                worker: None,
            }),
            running: AtomicBool::new(false),
            run_start: AtomicI64::new(0),
            run_clock: AtomicU64::new(0),
            run_generation: AtomicU32::new(0),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Shared> {
        // A panic while holding the lock cannot leave the plain data inside inconsistent enough
        // to justify taking the host application down with us.
        self.shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Stopped -> Paused: commit the allocator and start the streaming thread.
    fn activate(self: &Arc<Self>, shared: &mut Shared) -> windows::core::Result<()> {
        if shared.worker.is_some() {
            return Ok(());
        }
        let Some(connection) = &shared.connection else {
            return Ok(()); // An unconnected source has nothing to stream.
        };
        unsafe { connection.allocator.Commit()? };
        shared.worker = Some(Worker::start(
            self.clone(),
            shared.current,
            connection.input.clone(),
            connection.allocator.clone(),
            shared.clock.clone(),
            shared.suggested,
        ));
        Ok(())
    }

    fn pause(self: &Arc<Self>) -> windows::core::Result<()> {
        let mut shared = self.lock();
        if shared.state == State_Stopped {
            self.activate(&mut shared)?;
        }
        self.running.store(false, Ordering::SeqCst);
        shared.state = State_Paused;
        Ok(())
    }

    fn run(self: &Arc<Self>, start: i64) -> windows::core::Result<()> {
        let mut shared = self.lock();
        if shared.state == State_Stopped {
            self.activate(&mut shared)?;
        }
        self.run_start.store(start, Ordering::SeqCst);
        self.run_clock.store(clock::now(), Ordering::SeqCst);
        self.run_generation.fetch_add(1, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
        shared.state = State_Running;
        Ok(())
    }

    pub fn stop(&self) {
        let (worker, allocator) = {
            let mut shared = self.lock();
            self.running.store(false, Ordering::SeqCst);
            shared.state = State_Stopped;
            (shared.worker.take(), shared.connection.as_ref().map(|c| c.allocator.clone()))
        };
        // Outside the lock: decommitting wakes a thread blocked in GetBuffer, and joining it
        // must not deadlock with a downstream filter calling back into the pin.
        if let Some(worker) = &worker {
            worker.request_stop();
        }
        if let Some(allocator) = allocator {
            unsafe {
                let _ = allocator.Decommit();
            }
        }
        if let Some(worker) = worker {
            worker.join();
        }
    }
}

/// Formats a camera offers: what OBS is producing right now (if anything) first, then the
/// standard sizes, each in every pixel format.
fn video_formats(index: usize) -> Vec<Format> {
    let mut sizes: Vec<(u32, u32)> = Vec::new();
    let mut interval = DEFAULT_INTERVAL;
    if let Some(info) = VideoReader::peek(index) {
        let live = (info.frame_interval_ns / 100) as i64;
        if (83_333..=10_000_000).contains(&live) {
            interval = live;
        }
        if info.max_width >= 32 && info.max_height >= 32 {
            sizes.push((info.max_width, info.max_height));
        }
    }
    for size in STANDARD_SIZES {
        if !sizes.contains(&size) {
            sizes.push(size);
        }
    }
    let mut formats = Vec::with_capacity(sizes.len() * PixelFormat::ALL.len());
    for (width, height) in sizes {
        for pixel in PixelFormat::ALL {
            formats.push(Format::Video(VideoFormat { pixel, width, height, interval }));
        }
    }
    formats
}

#[implement(IBaseFilter, IAMFilterMiscFlags)]
pub(crate) struct SourceFilter {
    core: Arc<Core>,
    pin: ComSend<IPin>,
    _count: ObjectCount,
}

/// Creates a filter for `device`, ready to be added to a graph.
pub fn create_filter(device: Device) -> IBaseFilter {
    let core = Arc::new(Core::new(device));
    let pin: IPin = OutputPin::new(core.clone()).into();
    let filter: IBaseFilter = SourceFilter { core: core.clone(), pin: ComSend(pin), _count: ObjectCount::new() }.into();
    core.lock().filter = filter.as_raw();
    filter
}

impl Drop for SourceFilter {
    fn drop(&mut self) {
        self.core.stop();
        let mut shared = self.core.lock();
        shared.filter = std::ptr::null_mut();
        shared.graph = std::ptr::null_mut();
        shared.clock = None;
        // Break the connection so the downstream pin is not kept alive by a dead filter.
        shared.connection = None;
    }
}

impl IPersist_Impl for SourceFilter_Impl {
    fn GetClassID(&self) -> windows::core::Result<GUID> {
        Ok(self.core.device.clsid())
    }
}

impl IMediaFilter_Impl for SourceFilter_Impl {
    fn Stop(&self) -> windows::core::Result<()> {
        self.core.stop();
        Ok(())
    }

    fn Pause(&self) -> windows::core::Result<()> {
        self.core.pause()
    }

    fn Run(&self, start: i64) -> windows::core::Result<()> {
        self.core.run(start)
    }

    fn GetState(&self, _timeout: u32) -> windows::core::Result<FILTER_STATE> {
        Ok(self.core.lock().state)
    }

    fn SetSyncSource(&self, clock: Ref<IReferenceClock>) -> windows::core::Result<()> {
        self.core.lock().clock = clock.cloned();
        Ok(())
    }

    fn GetSyncSource(&self) -> windows::core::Result<IReferenceClock> {
        self.core.lock().clock.clone().ok_or_else(|| VFW_E_NO_CLOCK.into())
    }
}

impl IBaseFilter_Impl for SourceFilter_Impl {
    fn EnumPins(&self) -> windows::core::Result<IEnumPins> {
        Ok(PinEnum::new(self.pin.0.clone(), 0).into())
    }

    fn FindPin(&self, id: &PCWSTR) -> windows::core::Result<IPin> {
        if id.is_null() {
            return Err(E_POINTER.into());
        }
        let wanted = unsafe { id.to_string() }.map_err(|_| windows::core::Error::from(VFW_E_NOT_FOUND))?;
        if wanted == self.core.device.pin_name() {
            Ok(self.pin.0.clone())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }

    fn QueryFilterInfo(&self, info: *mut FILTER_INFO) -> windows::core::Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let shared = self.core.lock();
        let graph = unsafe { IFilterGraph::from_raw_borrowed(&shared.graph).cloned() };
        unsafe { info.write(FILTER_INFO { achName: shared.name, pGraph: ManuallyDrop::new(graph) }) };
        Ok(())
    }

    fn JoinFilterGraph(&self, graph: Ref<IFilterGraph>, name: &PCWSTR) -> windows::core::Result<()> {
        let mut shared = self.core.lock();
        shared.graph = graph.as_ref().map_or(std::ptr::null_mut(), |graph| graph.as_raw());
        shared.name = [0; 128];
        if !name.is_null() {
            let wide = unsafe { name.as_wide() };
            let length = wide.len().min(shared.name.len() - 1);
            shared.name[..length].copy_from_slice(&wide[..length]);
        }
        Ok(())
    }

    fn QueryVendorInfo(&self) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}

impl IAMFilterMiscFlags_Impl for SourceFilter_Impl {
    fn GetMiscFlags(&self) -> u32 {
        AM_FILTER_MISC_FLAGS_IS_SOURCE.0 as u32
    }
}

#[implement(IEnumPins)]
struct PinEnum {
    pin: ComSend<IPin>,
    position: AtomicU32,
    _count: ObjectCount,
}

impl PinEnum {
    fn new(pin: IPin, position: u32) -> Self {
        PinEnum { pin: ComSend(pin), position: AtomicU32::new(position), _count: ObjectCount::new() }
    }
}

impl IEnumPins_Impl for PinEnum_Impl {
    fn Next(&self, count: u32, pins: *mut Option<IPin>, fetched: *mut u32) -> HRESULT {
        if pins.is_null() || (count > 1 && fetched.is_null()) {
            return E_POINTER;
        }
        let mut delivered = 0;
        if count > 0 && self.position.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            unsafe { pins.write(Some(self.pin.0.clone())) };
            delivered = 1;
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
        let position = self.position.load(Ordering::SeqCst).saturating_add(count);
        self.position.store(position.min(1), Ordering::SeqCst);
        if position > 1 {
            // S_FALSE cannot travel through a Result; a failure code tells callers the same.
            return Err(E_FAIL.into());
        }
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.position.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumPins> {
        Ok(PinEnum::new(self.pin.0.clone(), self.position.load(Ordering::SeqCst)).into())
    }
}
