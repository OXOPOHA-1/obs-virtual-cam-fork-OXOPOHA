# Changelog

## 4.0.0

A complete rewrite of the plugin in Rust. It installs over the original C++ plugin (2.x) and keeps
its device names, class identifiers and filter settings, so scene collections and applications that
already use "OBS-Camera" carry on without reconfiguration.

- Works with OBS Studio 33; declares compatibility with OBS 30 and newer.
- No FFmpeg and no Qt: three small self-contained DLLs instead of 18 MB of libraries.
- OBS sends NV12 straight into shared memory. When an application asks for the size OBS is
  producing, a frame reaches it with two memory copies and no conversion at all.
- Cameras offer NV12, I420 and YUY2 (the original offered YUY2 only) in the size and frame rate OBS
  is running at, plus 1080p, 720p, 540p and 360p.
- Frames are published through a lock-free queue, so an application can no longer receive a frame
  that is half old and half new.
- The camera times its delivery to the moment OBS publishes a frame instead of polling every 5 ms:
  lower delay, no duplicated or skipped frames when both run at the same rate.
- The source filter reads the GPU back asynchronously and converts with AVX2 (0.3 ms per 1080p
  frame); the original stalled OBS's render pipeline on every frame.
- A "camera is off" picture (a line-drawn cat with a caption in English, Russian or Ukrainian,
  following the Windows language) instead of a grey frame while OBS is not sending. If OBS is closed or
  crashes, the camera notices within two seconds and reconnects by itself when OBS returns.
- Audio device runs at 48 kHz stereo.
- "Buffered frames" now defaults to 0 (lowest delay).
- The source filter auto-starts after a scene collection switch, not only at OBS start-up.
- New setup program: finds OBS, replaces the old plugin, lets you choose 1 to 4 cameras and
  whether to add the audio device, updates DLLs that are in use, has a silent mode and a proper
  uninstaller. English, Russian and Ukrainian.
- Plugin interface in English, Russian, Ukrainian, French and Chinese (Simplified, Traditional).
- 31 automated tests, including one that runs the camera inside a real DirectShow filter graph;
  the whole suite also passes as a 32-bit build.
