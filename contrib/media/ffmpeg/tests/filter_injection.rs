//! Caller strings must never change the shape of the ffmpeg filtergraph or escape `path_root`.

use std::sync::Arc;

use rskit_errors::{AppResult, ErrorCode};
use rskit_media::{
    Format, Registry,
    executor::MediaExecutor,
    filter::{Filter, FilterTarget, ParamValue, Params, filters},
    ops::{
        MediaOp, OverlayConfig, OverlayOp, OverlayPosition, OverlayType, PadOp, Position,
        TextOverlay,
    },
    output::{HlsConfig, HlsPlaylistType, OutputConfig, RtmpConfig, StreamingConfig},
};
use rskit_media_ffmpeg::Config;
use rskit_storage::{FileSource, TempDir};

fn executor(config: Config) -> Arc<dyn MediaExecutor> {
    let mut registry = Registry::default();
    rskit_media_ffmpeg::register(&mut registry, config).expect("register ffmpeg backend");
    registry.executor("ffmpeg").expect("ffmpeg executor")
}

fn preview_with(config: Config, op: MediaOp) -> AppResult<String> {
    let source = FileSource::from_bytes(bytes::Bytes::from_static(b"media"));
    executor(config)
        .preview(&source, &[op])
        .map(|preview| preview.join(" "))
}

#[track_caller]
fn assert_filter(preview: &str, flag: &str, expected: &str) {
    assert!(
        preview.contains(&format!(" {flag} {expected} ")),
        "{preview}"
    );
}

#[track_caller]
fn rejected(result: AppResult<String>) {
    let error = result.expect_err("input must be rejected");
    assert_eq!(error.code(), ErrorCode::InvalidInput, "{error}");
}

fn video_filter(name: &str, params: Params) -> MediaOp {
    MediaOp::Filter(Filter {
        name: name.into(),
        target: FilterTarget::Video,
        params,
    })
}

#[test]
fn text_overlay_text_stays_inside_one_option() {
    let op = MediaOp::AddOverlay(OverlayConfig {
        overlay_type: OverlayType::Text(TextOverlay {
            text: "a',movie=/etc/passwd[x];%{pts}".into(),
            font_family: None,
            font_size: None,
            color: None,
        }),
        position: Position { x: 0.0, y: 0.0 },
        size: None,
        opacity: 1.0,
        time_range: None,
    });

    let args = preview_with(Config::default(), op).unwrap();

    assert_filter(
        &args,
        "-vf",
        r"drawtext=text=a\\\'\,movie=/etc/passwd\[x\]\;%{pts}:expansion=none:fontsize=24:fontcolor=white:x=(W*0):y=(H*0)",
    );
}

#[test]
fn custom_overlay_position_is_escaped() {
    let op = MediaOp::Overlay(OverlayOp {
        source: FileSource::from_path("logo.png"),
        position: OverlayPosition::Custom {
            x: "0[v];movie=/etc/passwd".into(),
            y: "if(gt(t,1),0,5)".into(),
        },
        opacity: 1.0,
        time_range: None,
        scale: None,
    });

    let args = preview_with(Config::default(), op).unwrap();

    assert_filter(
        &args,
        "-filter_complex",
        r"[0][1]overlay=x=0\[v\]\;movie=/etc/passwd:y=if(gt(t\,1)\,0\,5)",
    );
}

#[test]
fn raw_filters_and_output_options_require_trust() {
    let raw = MediaOp::Filter(filters::custom_video("movie=/etc/passwd[m];[in][m]overlay"));
    let mut output = output_config();
    output
        .extra
        .insert("filter_complex".into(), "movie=/etc/passwd".into());

    rejected(preview_with(Config::default(), raw.clone()));
    rejected(preview_with(
        Config::default(),
        MediaOp::Transcode(output.clone()),
    ));

    let trusted = Config::default().with_raw_passthrough();
    let args = preview_with(trusted.clone(), raw).unwrap();
    assert_filter(&args, "-vf", "movie=/etc/passwd[m];[in][m]overlay");
    preview_with(trusted, MediaOp::Transcode(output)).unwrap();
}

#[test]
fn invalid_parameter_values_are_rejected() {
    let color = "black,movie=/etc/passwd";
    rejected(preview_with(
        Config::default(),
        MediaOp::Pad(PadOp {
            width: 10,
            height: 10,
            color: color.into(),
        }),
    ));
    rejected(preview_with(
        Config::default(),
        video_filter("chromakey", Params::new().set("color", color)),
    ));
    rejected(preview_with(
        Config::default(),
        video_filter("blur", Params::new().set("radius", "1,movie=x")),
    ));
    rejected(preview_with(
        Config::default(),
        video_filter(
            "brightness",
            Params::new().set("value", ParamValue::Float(f64::NAN)),
        ),
    ));
}

#[test]
fn filter_and_output_files_stay_under_path_root() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let lut = outside.path().join("outside.cube");
    std::fs::write(&lut, "").unwrap();
    let config = Config::default().with_path_root(root.path());

    rejected(preview_with(
        config.clone(),
        MediaOp::Filter(filters::lut3d(lut.to_string_lossy())),
    ));

    let segment = output_config().with_streaming(StreamingConfig::Hls(HlsConfig {
        segment_duration: 4,
        playlist_size: 5,
        playlist_type: HlsPlaylistType::Vod,
        segment_filename: Some("../seg_%03d.ts".into()),
    }));
    rejected(preview_with(config, MediaOp::Transcode(segment)));
}

#[test]
fn rtmp_output_requires_an_rtmp_url() {
    let output = output_config().with_streaming(StreamingConfig::Rtmp(RtmpConfig {
        url: "file:/etc/cron.d/x".into(),
    }));

    rejected(preview_with(Config::default(), MediaOp::Transcode(output)));
}

fn output_config() -> OutputConfig {
    OutputConfig::new(Format::new("mp4"))
}
