# rskit-media-ffmpeg — FFmpeg Backend

FFmpeg CLI backend for video/audio processing.

[![CI](https://github.com/kbukum/rskit/actions/workflows/ci.yml/badge.svg)](https://github.com/kbukum/rskit/actions/workflows/ci.yml) [![crates.io](https://img.shields.io/crates/v/rskit-media-ffmpeg.svg)](https://crates.io/crates/rskit-media-ffmpeg) [![docs.rs](https://docs.rs/rskit-media-ffmpeg/badge.svg)](https://docs.rs/rskit-media-ffmpeg) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/kbukum/rskit/blob/main/LICENSE) [![MSRV: 1.97](https://img.shields.io/badge/MSRV-1.97-orange.svg)](https://github.com/kbukum/rskit/blob/main/contrib/Cargo.toml)

## Features

- `register` — installs FFmpeg executor and probe factories into `rskit-media`
- Hardware acceleration support (`HwAccel`: CUDA, VAAPI, etc.)
- Real-time progress parsing from FFmpeg output
- Configurable log levels via `FfmpegLogLevel`
- Optional path-root confinement for user-provided local input/output paths
- Compiles `MediaPipeline` operations into FFmpeg CLI arguments

## Untrusted input

String parameters such as overlay text, positions, and LUT paths are escaped, so they cannot add filters. Colors are validated, LUT and HLS segment paths are confined to `path_root`, and RTMP outputs must use `rtmp://` or `rtmps://`.

Unknown filter names (including `filters::custom_video` / `custom_audio`) and `OutputConfig::extra` options beyond a small safe set are raw FFmpeg input that can read or write any file. They are rejected unless the config opts in with `Config::with_raw_passthrough`; only do that when operations come from trusted code.

## Usage

```toml
[dependencies]
rskit-media-ffmpeg = "0.2.0-alpha.5"
```

```rust
use rskit_media::registry::Registry;
use rskit_media_ffmpeg::{Config, register};

async fn example() -> rskit_errors::AppResult<()> {
    let mut registry = Registry::default();
    let config = Config::default().with_path_root("/srv/media");
    register(&mut registry, config)?;
    let executor = registry.executor("ffmpeg")?;

    // Probe a file for metadata
    let probe = registry.probe("ffmpeg")?;
    // let meta = probe.probe(&FileSource::from_path("video.mp4")).await?;

    // Execute a MediaPipeline via FFmpeg subprocess
    // let result = executor.execute(&pipeline, &sink, progress_cb).await?;
    Ok(())
}
```

## See Also

[Main repository README](https://github.com/kbukum/rskit)
