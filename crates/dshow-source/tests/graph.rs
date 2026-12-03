//! End-to-end tests of the DirectShow source without touching the registry.
//!
//! The test process plays both other roles: it writes frames into shared memory like OBS does,
//! and it connects a capturing input pin to the filter like an application's graph does.

#![cfg(windows)]
#![allow(non_snake_case)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{implement, Interface, OutRef, Ref, BOOL, GUID, HRESULT, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, S_OK};
use windows::Win32::Media::DirectShow::{
    IAMStreamConfig, IBaseFilter, IEnumMediaTypes, IGraphBuilder, IMediaControl, IMediaSample, IMemAllocator, IMemInputPin,
    IMemInputPin_Impl, IPin, IPin_Impl, State_Paused, State_Running, State_Stopped, ALLOCATOR_PROPERTIES, PINDIR_INPUT, PIN_DIRECTION,
    PIN_INFO, VFW_E_NOT_CONNECTED, VFW_E_NO_ALLOCATOR, VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_FilterGraph, MEDIATYPE_Audio, MEDIATYPE_Video, AM_MEDIA_TYPE, MEDIASUBTYPE_NV12, MEDIASUBTYPE_YUY2, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use obs_virtualsource::{create_filter, Device};
use vcam_core::audio::AudioWriter;
use vcam_core::video::VideoWriter;

struct Received {
    start: i64,
    end: i64,
    data: Vec<u8>,
    discontinuity: bool,
}

#[derive(Default)]
struct SinkState {
    peer: Option<IPin>,
    subtype: GUID,
    major: GUID,
    width: i32,
    height: i32,
    samples: Vec<Received>,
}
unsafe impl Send for SinkState {}

/// A minimal downstream input pin that remembers what it was given.
#[implement(IPin, IMemInputPin)]
struct Sink {
    state: Arc<Mutex<SinkState>>,
}

impl IPin_Impl for Sink_Impl {
    fn Connect(&self, _pin: Ref<IPin>, _mt: *const AM_MEDIA_TYPE) -> windows::core::Result<()> {
        Err(E_FAIL.into())
    }
    fn ReceiveConnection(&self, connector: Ref<IPin>, mt: *const AM_MEDIA_TYPE) -> windows::core::Result<()> {
        let mt = unsafe { &*mt };
        let mut state = self.state.lock().unwrap();
        state.peer = connector.cloned();
        state.major = mt.majortype;
        state.subtype = mt.subtype;
        if mt.majortype == MEDIATYPE_Video {
            let header = unsafe { (mt.pbFormat as *const VIDEOINFOHEADER).read_unaligned() };
            state.width = header.bmiHeader.biWidth;
            state.height = header.bmiHeader.biHeight;
        }
        Ok(())
    }
    fn Disconnect(&self) -> windows::core::Result<()> {
        self.state.lock().unwrap().peer = None;
        Ok(())
    }
    fn ConnectedTo(&self) -> windows::core::Result<IPin> {
        self.state.lock().unwrap().peer.clone().ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }
    fn ConnectionMediaType(&self, _mt: *mut AM_MEDIA_TYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryPinInfo(&self, _info: *mut PIN_INFO) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryDirection(&self) -> windows::core::Result<PIN_DIRECTION> {
        Ok(PINDIR_INPUT)
    }
    fn QueryId(&self) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn QueryAccept(&self, _mt: *const AM_MEDIA_TYPE) -> HRESULT {
        S_OK
    }
    fn EnumMediaTypes(&self) -> windows::core::Result<IEnumMediaTypes> {
        Err(E_NOTIMPL.into())
    }
    fn QueryInternalConnections(&self, _pins: OutRef<IPin>, _count: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EndOfStream(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn BeginFlush(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn EndFlush(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn NewSegment(&self, _start: i64, _stop: i64, _rate: f64) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IMemInputPin_Impl for Sink_Impl {
    fn GetAllocator(&self) -> windows::core::Result<IMemAllocator> {
        Err(VFW_E_NO_ALLOCATOR.into()) // make the source bring its own
    }
    fn NotifyAllocator(&self, _allocator: Ref<IMemAllocator>, _read_only: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetAllocatorRequirements(&self) -> windows::core::Result<ALLOCATOR_PROPERTIES> {
        Err(E_NOTIMPL.into())
    }
    fn Receive(&self, sample: Ref<IMediaSample>) -> windows::core::Result<()> {
        let sample = sample.ok()?;
        unsafe {
            let (mut start, mut end) = (0i64, 0i64);
            sample.GetTime(&mut start, &mut end)?;
            let length = sample.GetActualDataLength() as usize;
            let data = std::slice::from_raw_parts(sample.GetPointer()?, length).to_vec();
            let discontinuity = sample.IsDiscontinuity() == S_OK;
            self.state.lock().unwrap().samples.push(Received { start, end, data, discontinuity });
        }
        Ok(())
    }
    fn ReceiveMultiple(&self, _samples: *const Option<IMediaSample>, _count: i32) -> windows::core::Result<i32> {
        Err(E_NOTIMPL.into())
    }
    fn ReceiveCanBlock(&self) -> windows::core::Result<()> {
        Err(E_FAIL.into())
    }
}

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn output_pin(filter: &IBaseFilter) -> IPin {
    unsafe {
        let pins = filter.EnumPins().expect("EnumPins");
        let mut pin = [None];
        let mut fetched = 0;
        assert_eq!(pins.Next(&mut pin, Some(&mut fetched)), S_OK);
        assert_eq!(fetched, 1);
        let mut none = [None];
        assert_ne!(pins.Next(&mut none, Some(&mut fetched)), S_OK, "exactly one pin");
        pin[0].take().unwrap()
    }
}

fn wait_for_samples(state: &Arc<Mutex<SinkState>>, count: usize, timeout: Duration) -> usize {
    let begin = Instant::now();
    loop {
        let have = state.lock().unwrap().samples.len();
        if have >= count || begin.elapsed() > timeout {
            return have;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn new_sink() -> (IPin, Arc<Mutex<SinkState>>) {
    let state = Arc::new(Mutex::new(SinkState::default()));
    let sink: IPin = Sink { state: state.clone() }.into();
    (sink, state)
}

#[test]
fn placeholder_when_obs_is_not_sending() {
    com();
    let filter = create_filter(Device::Camera(2));
    let pin = output_pin(&filter);
    let (sink, state) = new_sink();
    unsafe {
        assert_eq!(filter.GetState(0).unwrap(), State_Stopped);
        pin.Connect(&sink, None).expect("connect");
        {
            let state = state.lock().unwrap();
            assert_eq!(state.subtype, MEDIASUBTYPE_NV12, "NV12 is the preferred format");
            assert_eq!((state.width, state.height), (1920, 1080));
        }
        assert!(pin.Connect(&sink, None).is_err(), "already connected");

        filter.Pause().expect("pause");
        assert_eq!(filter.GetState(0).unwrap(), State_Paused);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(state.lock().unwrap().samples.len(), 0, "a paused live source must not deliver");

        filter.Run(0).expect("run");
        assert_eq!(filter.GetState(0).unwrap(), State_Running);
        assert!(pin.Disconnect().is_err(), "cannot disconnect while running");
        assert!(wait_for_samples(&state, 6, Duration::from_secs(3)) >= 6);
        filter.Stop().expect("stop");
        assert_eq!(filter.GetState(0).unwrap(), State_Stopped);
    }

    let state = state.lock().unwrap();
    let frame = 1920 * 1080 * 3 / 2;
    assert!(state.samples[0].discontinuity);
    for pair in state.samples.windows(2) {
        assert_eq!(pair[1].data.len(), frame);
        assert!(pair[1].start > pair[0].start, "timestamps must increase");
        assert_eq!(pair[1].end - pair[1].start, 333_333);
        assert!(!pair[1].discontinuity);
    }
    let picture = &state.samples.last().unwrap().data;
    assert_eq!(picture[0], 28, "dark background");
    assert!(picture[..1920 * 1080].iter().any(|&v| v > 100), "the camera-off drawing is there");
    assert!(picture[1920 * 1080..].iter().all(|&v| v == 128), "neutral chroma");
    drop(state);

    unsafe { pin.Disconnect().expect("disconnect") };
    assert!(unsafe { pin.ConnectedTo() }.is_err());
}

/// Feeds camera 4 with 1280x720 frames whose luma is a frame counter, at roughly 60 fps.
fn feed(stop: Arc<AtomicBool>, ready: Arc<AtomicBool>) -> std::thread::JoinHandle<u32> {
    std::thread::spawn(move || {
        let mut writer = VideoWriter::create(3, 1280, 720, 16_666_667, 0).expect("create queue");
        let mut counter = 0u32;
        while !stop.load(Ordering::Relaxed) {
            let value = 40 + (counter % 180) as u8;
            writer.write(1280, 720, counter as u64 * 16_666_667, |luma, chroma| {
                luma.fill(value);
                chroma.fill(90);
            });
            counter += 1;
            ready.store(true, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(16));
        }
        counter
    })
}

#[test]
fn live_frames_formats_and_scaling() {
    com();
    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let feeder = feed(stop.clone(), ready.clone());
    while !ready.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(2));
    }

    // 1. Default connection: the filter offers what OBS is sending, so no scaling happens.
    let filter = create_filter(Device::Camera(3));
    let pin = output_pin(&filter);
    let (sink, state) = new_sink();
    unsafe {
        let config: IAMStreamConfig = pin.cast().expect("IAMStreamConfig");
        let (mut count, mut size) = (0, 0);
        config.GetNumberOfCapabilities(&mut count, &mut size).unwrap();
        assert_eq!(size as usize, std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>());
        assert_eq!(count, 12, "four sizes in three pixel formats (720p is both live and standard)");

        pin.Connect(&sink, None).expect("connect");
        {
            let negotiated = state.lock().unwrap();
            assert_eq!((negotiated.width, negotiated.height), (1280, 720));
        }
        filter.Run(0).expect("run");
        let begin = Instant::now();
        assert!(wait_for_samples(&state, 40, Duration::from_secs(4)) >= 40);
        let elapsed = begin.elapsed().as_secs_f64();
        filter.Stop().expect("stop");

        let mut captured = state.lock().unwrap();
        let rate = captured.samples.len() as f64 / elapsed;
        assert!((40.0..80.0).contains(&rate), "delivering at the source's 60 fps, measured {rate:.1}");
        let mut values = std::collections::BTreeSet::new();
        for sample in &captured.samples {
            let luma = &sample.data[..1280 * 720];
            assert!(luma.iter().all(|&v| v == luma[0]), "a torn frame reached the application");
            assert!(sample.data[1280 * 720..].iter().all(|&v| v == 90));
            values.insert(luma[0]);
        }
        assert!(values.len() >= 30, "frames keep changing, saw {} distinct", values.len());
        captured.samples.clear();
        drop(captured);
        pin.Disconnect().unwrap();

        // 2. An application picks 640x360 YUY2 through IAMStreamConfig: scaled and repacked.
        let mut chosen = None;
        for index in 0..count {
            let mut media_type: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
            let mut caps = std::mem::zeroed::<VIDEO_STREAM_CONFIG_CAPS>();
            config.GetStreamCaps(index, &mut media_type, &mut caps as *mut _ as *mut u8).unwrap();
            let wanted = (*media_type).subtype == MEDIASUBTYPE_YUY2 && caps.InputSize.cx == 640 && caps.InputSize.cy == 360;
            if wanted && chosen.is_none() {
                chosen = Some(media_type);
            } else {
                CoTaskMemFree(Some((*media_type).pbFormat as *const _));
                CoTaskMemFree(Some(media_type as *const _));
            }
        }
        let chosen = chosen.expect("640x360 YUY2 is offered");
        config.SetFormat(chosen).expect("SetFormat");
        CoTaskMemFree(Some((*chosen).pbFormat as *const _));
        CoTaskMemFree(Some(chosen as *const _));

        pin.Connect(&sink, None).expect("connect with chosen format");
        assert_eq!(state.lock().unwrap().subtype, MEDIASUBTYPE_YUY2);
        filter.Run(0).expect("run");
        assert!(wait_for_samples(&state, 10, Duration::from_secs(3)) >= 10);
        filter.Stop().expect("stop");
        let captured = state.lock().unwrap();
        for sample in &captured.samples {
            assert_eq!(sample.data.len(), 640 * 360 * 2);
            let first = sample.data[0];
            assert!((40..220).contains(&first));
            assert!(sample.data.chunks_exact(2).all(|p| p[0] == first && p[1] == 90), "scaled flat frame stays flat");
        }
        drop(captured);
        pin.Disconnect().unwrap();
    }

    // 3. When OBS stops, the camera falls back to the placeholder instead of freezing.
    let (sink, state) = new_sink();
    unsafe {
        pin.Connect(&sink, None).unwrap();
        filter.Run(0).unwrap();
        assert!(wait_for_samples(&state, 3, Duration::from_secs(3)) >= 3);
        stop.store(true, Ordering::Relaxed);
        assert!(feeder.join().unwrap() > 20, "the feeder kept writing the whole time");
        std::thread::sleep(Duration::from_millis(300));
        state.lock().unwrap().samples.clear();
        assert!(wait_for_samples(&state, 3, Duration::from_secs(3)) >= 3);
        filter.Stop().unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.samples.last().unwrap().data[0], 28, "placeholder after OBS stopped");
    }
    assert!(!vcam_core::video::in_use(3), "the camera let go of the queue so OBS can start again");
}

#[test]
fn audio_stream_is_gapless() {
    com();
    let stop = Arc::new(AtomicBool::new(false));
    let feeder_stop = stop.clone();
    let feeder = std::thread::spawn(move || {
        let mut writer = AudioWriter::create().expect("create audio queue");
        let mut value = 0u16;
        let begin = Instant::now();
        let mut written = 0u64;
        while !feeder_stop.load(Ordering::Relaxed) {
            // Keep pace with real time: 48 kHz stereo 16-bit.
            let due = (begin.elapsed().as_secs_f64() * 192_000.0) as u64 / 4 * 4;
            if due > written {
                let mut block = vec![0u8; (due - written) as usize];
                for frame in block.chunks_exact_mut(4) {
                    frame[..2].copy_from_slice(&value.to_le_bytes());
                    frame[2..].copy_from_slice(&value.to_le_bytes());
                    value = value.wrapping_add(1);
                }
                writer.push(&block);
                written = due;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    std::thread::sleep(Duration::from_millis(100));

    let filter = create_filter(Device::Audio);
    let pin = output_pin(&filter);
    let (sink, state) = new_sink();
    unsafe {
        pin.Connect(&sink, None).expect("connect");
        assert_eq!(state.lock().unwrap().major, MEDIATYPE_Audio);
        filter.Run(0).expect("run");
        assert!(wait_for_samples(&state, 60, Duration::from_secs(4)) >= 60);
        filter.Stop().expect("stop");
    }
    stop.store(true, Ordering::Relaxed);
    feeder.join().unwrap();

    let state = state.lock().unwrap();
    let mut expected: Option<u16> = None;
    let mut real_frames = 0usize;
    let mut gaps = 0;
    for pair in state.samples.windows(2) {
        assert_eq!(pair[0].end, pair[1].start, "audio timestamps are contiguous");
    }
    for sample in &state.samples {
        assert_eq!(sample.data.len(), 1920, "10 ms of 48 kHz stereo");
        for frame in sample.data.chunks_exact(4) {
            let (left, right) = (u16::from_le_bytes([frame[0], frame[1]]), u16::from_le_bytes([frame[2], frame[3]]));
            assert_eq!(left, right);
            if let Some(want) = expected {
                if left != want {
                    gaps += 1;
                }
            }
            expected = Some(left.wrapping_add(1));
            real_frames += 1;
        }
    }
    assert!(real_frames >= 60 * 480);
    // Silence is inserted while the reader builds up its latency; after that the ramp is unbroken.
    assert!(gaps <= 6, "too many discontinuities in the audio: {gaps}");
}

#[test]
fn runs_inside_a_real_filter_graph() {
    com();
    // The Null Renderer from qedit.dll: a stock downstream filter that accepts anything.
    const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);
    unsafe {
        let Ok(graph) = CoCreateInstance::<_, IGraphBuilder>(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER) else {
            eprintln!("DirectShow's filter graph manager is not available on this system; skipping");
            return;
        };
        let Ok(renderer) = CoCreateInstance::<_, IBaseFilter>(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER) else {
            eprintln!("Null Renderer is not available on this system; skipping");
            return;
        };
        let source = create_filter(Device::Camera(1));
        graph.AddFilter(&source, windows::core::w!("OBS-Camera2")).expect("add source");
        graph.AddFilter(&renderer, windows::core::w!("Null")).expect("add renderer");

        let source_pin = output_pin(&source);
        let renderer_pin = output_pin(&renderer); // its only pin is the input
        graph.ConnectDirect(&source_pin, &renderer_pin, None).expect("the graph connects the pins");
        assert_eq!(source_pin.ConnectedTo().unwrap(), renderer_pin);

        let mut info = std::mem::zeroed::<PIN_INFO>();
        source_pin.QueryPinInfo(&mut info).unwrap();
        assert_eq!(std::mem::ManuallyDrop::take(&mut info.pFilter).as_ref(), Some(&source));

        let control: IMediaControl = graph.cast().unwrap();
        control.Run().expect("run");
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(control.GetState(1000).unwrap(), State_Running.0);
        for _ in 0..3 {
            control.Pause().expect("pause");
            control.Run().expect("run again");
            std::thread::sleep(Duration::from_millis(60));
        }
        let begin = Instant::now();
        control.Stop().expect("stop");
        assert!(begin.elapsed() < Duration::from_secs(2), "stopping must not hang");
        assert_eq!(source.GetState(0).unwrap(), State_Stopped);

        graph.RemoveFilter(&source).unwrap();
        graph.RemoveFilter(&renderer).unwrap();
    }
}
