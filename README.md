<div align="center">

<img src="docs/banner.png" alt="OBS Virtual Camera — rewritten in Rust" width="880">

A plugin for **[OBS Studio](https://obsproject.com)** that turns its output into ordinary webcams: up to four cameras and one microphone that any Windows application can pick.

**`EN`** · [`RU`](README.ru.md) · [`UKR`](README.uk.md)

[![release](https://img.shields.io/github/v/release/OXOPOHA-1/obs-virtual-cam-fork-OXOPOHA?style=flat-square&label=release&labelColor=16181b&color=4adb8b)](../../releases/latest)
[![build](https://img.shields.io/github/actions/workflow/status/OXOPOHA-1/obs-virtual-cam-fork-OXOPOHA/build.yml?style=flat-square&label=build&labelColor=16181b)](../../actions/workflows/build.yml)
[![OBS Studio](https://img.shields.io/badge/OBS%20Studio-30%20–%2033-c3cbd2?style=flat-square&labelColor=16181b)](https://obsproject.com)
[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-c3cbd2?style=flat-square&labelColor=16181b)](#-install)
[![Rust](https://img.shields.io/badge/100%25-Rust-f5bb45?style=flat-square&labelColor=16181b)](#-build-from-source)
[![license](https://img.shields.io/badge/license-GPL--3.0-c3cbd2?style=flat-square&labelColor=16181b)](LICENSE)

<img src="docs/filter.en.png" alt="The VirtualCam filter in the Filters window of a source" width="820">

</div>

## ◉ What it does

- **A single source as a camera.** Add the *VirtualCam* filter to a source or a scene and it gets a camera of its own, independent of what is on the program output.
- **The whole program output as a camera.** *Tools → VirtualCam* sends what OBS shows, with sound, to the camera `OBS-Camera`.
- **Up to four cameras at once**: `OBS-Camera`, `OBS-Camera2`, `OBS-Camera3`, `OBS-Camera4`, plus the `OBS-Audio` microphone.
- **Works next to OBS's built-in Virtual Camera.** It can even start and stop together with it.
- **Nothing to configure in the other application.** It sees a normal webcam offering 1080p, 720p, 540p and 360p in NV12, I420 or YUY2.

This is a fork of [obs-virtual-cam](https://github.com/miaulightouch/obs-virtual-cam), rewritten from scratch in Rust. It installs over the original and keeps its device names and settings, so nothing has to be set up again.

## ◉ Why a rewrite

| | Original 2.1.2 (C++) | This fork (Rust) |
|---|---|---|
| Download | 13.7 MB installer, ships six FFmpeg libraries | **1.5 MB**, no FFmpeg, no Qt, no runtime to install |
| A frame from OBS to an application | converted with swscale inside every application | **two memory copies**, no conversion when sizes match |
| Formats offered | YUY2 | **NV12, I420, YUY2**, at OBS's own size and frame rate first |
| Source filter | reads the GPU back synchronously: stalls OBS's renderer every frame | **asynchronous** read-back, AVX2 conversion in **0.3 ms** per 1080p frame |
| Hand-over between OBS and the camera | unsynchronised shared memory, polled every 5 ms | lock-free queue: **never a torn frame**; delivery timed to the moment OBS publishes |
| OBS not sending | grey picture | a friendly "camera is off" picture in your language; reconnects by itself when OBS returns |
| Setup | fixed steps | finds OBS, replaces older versions, updates files that are in use, silent mode, uninstaller |
| Tests | none | 31 automated tests, including a real DirectShow graph, in 64-bit and 32-bit |

Numbers are from this repository's benchmark (`cargo test --release -p vcam-core -- --ignored bench`) on a desktop CPU with AVX2; the original's sizes are those of its 2.1.2 release.

## ◉ Install

1. Close OBS Studio.
2. Download **`OBS-VirtualCam-Setup-4.0.0.exe`** from the [latest release](../../releases/latest) and run it.
3. Choose how many cameras you want and press **Install**. The setup program finds OBS by itself and replaces an older version of the plugin if there is one.

> [!NOTE]
> Windows may show a SmartScreen warning because the setup program is not code-signed: *More info → Run anyway*.
> Prefer to copy the files yourself, or use a portable OBS? Take the `.zip` from the same release and follow the `README.txt` inside.

To change the number of cameras later, run the setup program again. To remove everything, use *Apps & features* in Windows or run the setup program and press **Uninstall**.

<details>
<summary>Unattended installation</summary>

```powershell
OBS-VirtualCam-Setup-4.0.0.exe --silent --cameras 2            # install or update
OBS-VirtualCam-Setup-4.0.0.exe --silent --no-audio             # without the OBS-Audio device
OBS-VirtualCam-Setup-4.0.0.exe --silent --obs-dir "D:\obs"     # OBS in an unusual place
OBS-VirtualCam-Setup-4.0.0.exe --silent --uninstall
```

Exit codes: `0` done, `1` failed, `2` OBS Studio is running, `3` OBS Studio not found. A log is written to `%TEMP%\obs-virtualcam-setup.log`.

</details>

## ◉ Use

### One source or one scene

1. In OBS right-click the source (or the scene) and choose **Filters**.
2. Under *Effect Filters* press **+** and pick **VirtualCam**.
3. Choose the **Target camera** and press **Start**.

In the other application pick the camera with the same name, for example `OBS-Camera`. The source keeps looking the same in OBS; the filter only copies its picture out.

> [!TIP]
> **Where to put it in the list.** Keep *VirtualCam* at the very **top** or the very **bottom** of the filter list and the camera gets the source with all its effects (background removal, colour correction and so on). Placed in the middle, it sends only the effects *above* it, which is handy when one effect should stay inside OBS.

### The whole program output

Open *Tools → VirtualCam*, pick the target camera and press **Start**. Choose the microphone `OBS-Audio` in the other application if you also want OBS's sound.

<div align="center">
<img src="docs/settings.en.png" alt="The VirtualCam settings window" width="620">
</div>

Both windows are OBS's own dialogs, so they follow its theme and language.

### While OBS is not sending

<div align="center">
<img src="docs/camera-off.en.png" alt="The picture applications see while the camera is off" width="420"><br>
<sub>What an application sees while OBS is closed or sending is stopped. The caption follows the Windows language: English, Russian or Ukrainian.</sub>
</div>

## ◉ Settings worth knowing

| Setting | Notes |
|---|---|
| **Target camera** | Which of the four cameras to feed. One camera takes one sender at a time. |
| **Buffered frames** | How many frames the camera stays behind OBS. `0` is the lowest delay; raise it only to delay the picture on purpose. |
| **Horizontal flip** | Mirrors the picture, for applications that do not mirror your preview. |
| **Keep aspect ratio** | If an application asks for another shape (say 4:3), add black bars instead of stretching. |
| **Start automatically** | Start sending as soon as OBS has loaded. |
| **Follow the built-in Virtual Camera** | Start and stop together with OBS's own *Start Virtual Camera* button. |

## ◉ If something is wrong

| You see | Try |
|---|---|
| The "camera is off" cat | OBS is not sending. Press **Start** in *Tools → VirtualCam* (or in the filter), and check the target camera matches. |
| "This camera is already in use" | Another output or filter is feeding that camera. Pick a different target. |
| No `OBS-Camera` in the application's list | Restart the application: most read the camera list once. Windows Store apps and the Windows *Camera* app cannot see DirectShow cameras at all. |
| The picture is stretched | Turn on **Keep aspect ratio**, or pick a 16:9 resolution in the application. |
| No *VirtualCam* in the Tools menu | *Help → Log Files → View Current Log* and look for `[obs-virtualcam]`. |

`cargo run --release -p vcam-core --example probe` prints what OBS is sending to each camera right now, which settles whether a problem is on the OBS side or in the application.

## ◉ How it works

Two halves in two different processes, joined by shared memory:

```text
        OBS Studio                                        any application
┌──────────────────────────┐                        ┌──────────────────────────┐
│ program output ──▸ NV12  │                        │  obs-virtualsource.dll   │
│ source filter  ──▸ GPU   │    shared memory       │  (DirectShow source)     │
│   read-back ──▸ NV12     │ ──▸ lock-free ring ──▸ │  resize / repack only    │
│                          │      of frames         │  if the app asked for a  │
│   obs-virtualcam.dll     │                        │  different size / format │
└──────────────────────────┘                        └──────────────────────────┘
```

- **OBS side.** OBS is asked for NV12 at its output size, so with the default canvas format nothing is converted. The source filter renders its source to a texture, copies it to a staging surface and collects it one frame later, when the GPU has finished, so the render thread never waits.
- **The queue.** A small ring of frame slots, each guarded by a sequence number. The writer never blocks; a reader that was overtaken mid-copy notices and reads again.
- **Camera side.** A COM source filter loaded into the application. It wakes just after OBS publishes a frame and writes it straight into the application's buffer. If OBS stops publishing it shows the placeholder and lets go of the queue, so a restarted OBS can pick the camera up again.
- **Nothing leaves the machine.** No network code, no telemetry, no background service.

| Folder | Contents |
|---|---|
| `crates/vcam-core` | Shared-memory queues, pixel conversion and scaling, the clock both halves agree on |
| `crates/obs-plugin` | `obs-virtualcam.dll`: the output, the filter and the settings window |
| `crates/dshow-source` | `obs-virtualsource.dll`: the DirectShow cameras and the audio device |
| `crates/installer` | The setup program |
| `data/locale` | Translations of the plugin's interface |
| `tools` | Build and packaging script |

## ◉ Build from source

Requirements: Windows, [Rust](https://rustup.rs) stable with the MSVC toolchain. OBS does not need to be installed to build: the plugin links against it at load time.

```powershell
rustup target add i686-pc-windows-msvc     # once, for the 32-bit camera

cargo test --workspace --release           # all tests
.\tools\build.ps1                          # tests, DLLs, setup program and zip into dist\
```

## ◉ Status

Developed and tested with **OBS Studio 33.0.3 on Windows 11**, with FFmpeg and a DirectShow filter graph as consuming applications. It declares compatibility with OBS 30 and newer and uses only long-stable parts of the OBS API, but versions before 33 have not been tried yet; reports are welcome. The 32-bit camera passes the same test suite as the 64-bit one.

Not supported: macOS and Linux (OBS has its own virtual camera there), HDR canvases (the picture is sent as 8-bit SDR).

## ◉ License

[GNU GPL v3](LICENSE). Use the plugin however you like. You may change the code and reuse it as long as your version stays open under the same licence and credits the author of this rewrite, **OXOPOHA**, and the original authors (see [NOTICE](NOTICE)).

Based on [obs-virtual-cam](https://github.com/CatxFish/obs-virtual-cam) by **CatxFish**, continued by [Fenrirthviti](https://github.com/Fenrirthviti/obs-virtual-cam) and [Miau Lightouch](https://github.com/miaulightouch/obs-virtual-cam). If you find the plugin useful, consider supporting CatxFish, who started it.

OBS Studio is a project of the OBS Project. This plugin is not affiliated with or endorsed by it.
