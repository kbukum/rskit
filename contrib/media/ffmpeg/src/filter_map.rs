//! Filter name → FFmpeg filter string mapping.
//!
//! String parameters are escaped with [`crate::filtergraph`], so they stay a single option value. Names outside this catalog are raw filtergraph text and run only when the config allows raw passthrough.

use rskit_errors::{AppError, AppResult};
use rskit_media::filter::{Filter, FilterTarget, ParamValue, Params};

use crate::config::FfmpegConfig;
use crate::filtergraph::{color, escape_value};

/// Convert a [`Filter`] into an FFmpeg filter string.
pub(crate) fn to_ffmpeg_filter(filter: &Filter, config: &FfmpegConfig) -> AppResult<String> {
    let p = &filter.params;
    let mapped = match filter.target {
        FilterTarget::Video => video_filter(&filter.name, p, config)?,
        FilterTarget::Audio => audio_filter(&filter.name, p)?,
    };
    match mapped {
        Some(mapped) => Ok(mapped),
        None if config.raw_passthrough => Ok(filter.name.clone()),
        None => Err(AppError::invalid_input(
            "filter",
            format!(
                "unknown filter {:?}; raw filters require Config::with_raw_passthrough",
                filter.name
            ),
        )),
    }
}

fn video_filter(name: &str, p: &Params, config: &FfmpegConfig) -> AppResult<Option<String>> {
    Ok(Some(match name {
        // Noise / cleanup
        "denoise" => format!("hqdn3d={}", integer(p, "strength")?),
        "deinterlace" => "yadif".into(),
        "stabilize" => "vidstabdetect,vidstabtransform".into(),
        "deshake" => "deshake".into(),
        "removegrain" => format!("removegrain=m={}", integer(p, "mode")?),
        "deflicker" => format!("deflicker=s={}", integer(p, "size")?.max(1)),

        // Sharpness / blur
        "sharpen" => format!("unsharp=5:5:{}", number(p, "amount")?),
        "blur" => format!("boxblur={}", number(p, "radius")?),

        // Color / tone
        "brightness" => format!("eq=brightness={}", number(p, "value")?),
        "contrast" => format!("eq=contrast={}", number(p, "value")?),
        "saturation" => format!("eq=saturation={}", number(p, "value")?),
        "gamma" => format!("eq=gamma={}", number(p, "value")?),
        "hue" => format!("hue=h={}", number(p, "degrees")?),
        "grayscale" => "format=gray".into(),
        "sepia" => "colorchannelmixer=.393:.769:.189:0:.349:.686:.168:0:.272:.534:.131".into(),
        "invert" => "negate".into(),
        "colorbalance" => format!(
            "colorbalance=rs={}:gs={}:bs={}",
            number(p, "rs")?,
            number(p, "gs")?,
            number(p, "bs")?,
        ),
        "curves" => match text(p, "preset")? {
            Some(preset) => format!("curves=preset={}", escape_value(&preset)?),
            None => "curves".into(),
        },
        "normalize" => "normalize".into(),
        "lut3d" => format!("lut3d=file={}", escape_value(&lut_file(p, config)?)?),

        // Keying
        "chromakey" | "colorkey" => format!(
            "{name}={}:{}:{}",
            color_param(p, "color", "")?,
            number(p, "similarity")?,
            number(p, "blend")?,
        ),

        // Geometry / effects
        "vignette" => {
            let angle = number(p, "angle")?;
            if angle > 0.0 {
                format!("vignette=a={angle}")
            } else {
                "vignette".into()
            }
        }
        "lenscorrection" => format!(
            "lenscorrection=k1={}:k2={}",
            number(p, "k1")?,
            number(p, "k2")?,
        ),
        "perspective" => {
            let mut corners = Vec::with_capacity(8);
            for key in ["x0", "y0", "x1", "y1", "x2", "y2", "x3", "y3"] {
                corners.push(format!("{key}={}", option(p, key, "")?));
            }
            format!("perspective={}", corners.join(":"))
        }

        // Overlay / text / drawing
        "drawtext" => format!(
            "drawtext=text={}:expansion=none:x={}:y={}:fontsize={}:fontcolor={}",
            option(p, "text", "")?,
            option(p, "x", "(w-text_w)/2")?,
            option(p, "y", "(h-text_h)/2")?,
            integer(p, "fontsize")?,
            color_param(p, "fontcolor", "white")?,
        ),
        "drawbox" => format!(
            "drawbox=x={}:y={}:w={}:h={}:color={}:t={}",
            integer(p, "x")?,
            integer(p, "y")?,
            integer(p, "w")?,
            integer(p, "h")?,
            color_param(p, "color", "red")?,
            option(p, "thickness", "3")?,
        ),

        // Fading
        "fade" => format!(
            "fade=t={}:st={}:d={}",
            option(p, "type", "in")?,
            number(p, "start")?,
            number(p, "duration")?,
        ),

        // Frame rate / timing
        "fps" => format!("fps={}", integer(p, "rate")?),
        "minterpolate" => format!(
            "minterpolate=fps={}:mi_mode={}",
            integer(p, "fps")?,
            option(p, "mi_mode", "mci")?,
        ),

        // Tiling / splitting
        "tile" => format!("tile={}x{}", integer(p, "cols")?, integer(p, "rows")?),
        _ => return Ok(None),
    }))
}

fn audio_filter(name: &str, p: &Params) -> AppResult<Option<String>> {
    Ok(Some(match name {
        // EQ / frequency
        "high_pass" => format!("highpass=f={}", integer(p, "frequency")?),
        "low_pass" => format!("lowpass=f={}", integer(p, "frequency")?),
        "equalizer" => format!(
            "equalizer=f={}:width_type=h:width={}:gain={}",
            integer(p, "frequency")?,
            number(p, "width")?,
            number(p, "gain")?,
        ),

        // Dynamics
        "compressor" => format!(
            "acompressor=threshold={}:ratio={}",
            number(p, "threshold")?,
            number(p, "ratio")?,
        ),
        "limiter" => format!("alimiter=limit={}", number(p, "limit")?),
        "gate" => format!(
            "agate=threshold={}:ratio={}",
            number(p, "threshold")?,
            number(p, "ratio")?,
        ),

        // Noise
        "noise_reduction" => format!("afftdn=nf=-{}", (number(p, "amount")? * 25.0) as i64),
        "silenceremove" => format!(
            "silenceremove=start_periods=1:start_silence={}:start_threshold={}",
            number(p, "duration")?,
            option(p, "threshold", "-50dB")?,
        ),
        "silencedetect" => format!(
            "silencedetect=noise={}:d={}",
            option(p, "noise", "-50dB")?,
            number(p, "duration")?,
        ),

        // Loudness
        "loudnorm" => {
            let i = number(p, "I")?;
            let tp = number(p, "TP")?;
            let lra = number(p, "LRA")?;
            if i != 0.0 || tp != 0.0 || lra != 0.0 {
                format!(
                    "loudnorm=I={}:TP={}:LRA={}",
                    if i != 0.0 { i } else { -24.0 },
                    if tp != 0.0 { tp } else { -2.0 },
                    if lra != 0.0 { lra } else { 7.0 },
                )
            } else {
                "loudnorm".into()
            }
        }

        // Effects
        "echo" => format!(
            "aecho={}:{}:{}:{}",
            number(p, "in_gain")?,
            number(p, "out_gain")?,
            number(p, "delays")?,
            number(p, "decays")?,
        ),
        "delay" => {
            let ms = integer(p, "ms")?;
            format!("adelay={ms}|{ms}")
        }

        // Format / channel
        "aformat" => format!(
            "aformat=sample_rates={}:channel_layouts={}",
            option(p, "sample_rate", "")?,
            option(p, "channel_layout", "")?,
        ),
        "aresample" => format!("aresample={}", integer(p, "rate")?),
        "channelmap" => format!("channelmap=map={}", option(p, "map", "")?),

        // Stereo tools
        "stereotools" => format!("stereotools=balance_out={}", number(p, "balance")?),

        // Analysis (detect-only filters)
        "volumedetect" => "volumedetect".into(),
        "astats" => "astats".into(),
        _ => return Ok(None),
    }))
}

fn invalid(key: &str, expected: &str) -> AppError {
    AppError::invalid_input(key, format!("filter parameter must be {expected}"))
}

fn number(params: &Params, key: &str) -> AppResult<f64> {
    match params.get(key) {
        None => Ok(0.0),
        Some(ParamValue::Int(i)) => Ok(*i as f64),
        Some(ParamValue::Float(f)) if f.is_finite() => Ok(*f),
        Some(_) => Err(invalid(key, "a finite number")),
    }
}

fn integer(params: &Params, key: &str) -> AppResult<i64> {
    match params.get(key) {
        Some(ParamValue::Int(i)) => Ok(*i),
        _ => number(params, key).map(|f| f as i64),
    }
}

/// Non-empty string value of a parameter; numbers are formatted.
fn text(params: &Params, key: &str) -> AppResult<Option<String>> {
    Ok(match params.get(key) {
        None => None,
        Some(ParamValue::Str(s)) => Some(s.clone()).filter(|s| !s.is_empty()),
        Some(ParamValue::Int(i)) => Some(i.to_string()),
        Some(ParamValue::Float(f)) if f.is_finite() => Some(f.to_string()),
        Some(_) => return Err(invalid(key, "a string or finite number")),
    })
}

fn option(params: &Params, key: &str, default: &str) -> AppResult<String> {
    escape_value(text(params, key)?.as_deref().unwrap_or(default))
}

fn color_param(params: &Params, key: &str, default: &str) -> AppResult<String> {
    let value = text(params, key)?;
    escape_value(color(value.as_deref().unwrap_or(default))?)
}

fn lut_file(params: &Params, config: &FfmpegConfig) -> AppResult<String> {
    let file = text(params, "file")?.ok_or_else(|| invalid("file", "a LUT file path"))?;
    let path = crate::paths::confine_source_path(config, std::path::Path::new(&file))?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(target: FilterTarget, name: &str, params: Params) -> Filter {
        Filter {
            name: name.into(),
            target,
            params,
        }
    }

    fn map(target: FilterTarget, name: &str, params: Params) -> String {
        to_ffmpeg_filter(&filter(target, name, params), &FfmpegConfig::default()).unwrap()
    }

    #[test]
    fn video_filter_catalog_maps_color_geometry_text_and_timing_filters() {
        let cases = [
            (
                "denoise",
                Params::new().set("strength", ParamValue::Int(5)),
                "hqdn3d=5",
            ),
            (
                "sharpen",
                Params::new().set("amount", ParamValue::Float(1.5)),
                "unsharp=5:5:1.5",
            ),
            (
                "blur",
                Params::new().set("radius", ParamValue::Float(3.0)),
                "boxblur=3",
            ),
            (
                "brightness",
                Params::new().set("value", ParamValue::Float(0.2)),
                "eq=brightness=0.2",
            ),
            ("grayscale", Params::new(), "format=gray"),
            ("deinterlace", Params::new(), "yadif"),
            (
                "removegrain",
                Params::new().set("mode", ParamValue::Int(2)),
                "removegrain=m=2",
            ),
            (
                "deflicker",
                Params::new().set("size", ParamValue::Int(0)),
                "deflicker=s=1",
            ),
            (
                "contrast",
                Params::new().set("value", ParamValue::Float(1.25)),
                "eq=contrast=1.25",
            ),
            (
                "saturation",
                Params::new().set("value", ParamValue::Float(0.8)),
                "eq=saturation=0.8",
            ),
            (
                "gamma",
                Params::new().set("value", ParamValue::Float(1.1)),
                "eq=gamma=1.1",
            ),
            (
                "hue",
                Params::new().set("degrees", ParamValue::Int(15)),
                "hue=h=15",
            ),
            ("invert", Params::new(), "negate"),
            (
                "colorbalance",
                Params::new()
                    .set("rs", ParamValue::Float(0.1))
                    .set("gs", ParamValue::Float(0.2))
                    .set("bs", ParamValue::Float(0.3)),
                "colorbalance=rs=0.1:gs=0.2:bs=0.3",
            ),
            (
                "curves",
                Params::new().set("preset", ParamValue::Str("strong_contrast".into())),
                "curves=preset=strong_contrast",
            ),
            ("curves", Params::new(), "curves"),
            ("normalize", Params::new(), "normalize"),
            (
                "lut3d",
                Params::new().set("file", ParamValue::Str("look.cube".into())),
                "lut3d=file=look.cube",
            ),
            (
                "chromakey",
                Params::new()
                    .set("color", ParamValue::Str("green".into()))
                    .set("similarity", ParamValue::Float(0.2))
                    .set("blend", ParamValue::Float(0.1)),
                "chromakey=green:0.2:0.1",
            ),
            (
                "colorkey",
                Params::new()
                    .set("color", ParamValue::Str("blue".into()))
                    .set("similarity", ParamValue::Float(0.3))
                    .set("blend", ParamValue::Float(0.4)),
                "colorkey=blue:0.3:0.4",
            ),
            (
                "vignette",
                Params::new().set("angle", ParamValue::Float(0.7)),
                "vignette=a=0.7",
            ),
            ("vignette", Params::new(), "vignette"),
            (
                "lenscorrection",
                Params::new()
                    .set("k1", ParamValue::Float(0.01))
                    .set("k2", ParamValue::Float(-0.02)),
                "lenscorrection=k1=0.01:k2=-0.02",
            ),
            (
                "drawtext",
                Params::new()
                    .set("text", ParamValue::Str("hello".into()))
                    .set("x", ParamValue::Str("10".into()))
                    .set("y", ParamValue::Int(20))
                    .set("fontsize", ParamValue::Float(24.9))
                    .set("fontcolor", ParamValue::Str("yellow".into())),
                "drawtext=text=hello:expansion=none:x=10:y=20:fontsize=24:fontcolor=yellow",
            ),
            (
                "drawbox",
                Params::new()
                    .set("x", ParamValue::Int(1))
                    .set("y", ParamValue::Int(2))
                    .set("w", ParamValue::Int(3))
                    .set("h", ParamValue::Int(4))
                    .set("color", ParamValue::Str("white".into()))
                    .set("thickness", ParamValue::Str("fill".into())),
                "drawbox=x=1:y=2:w=3:h=4:color=white:t=fill",
            ),
            (
                "fade",
                Params::new()
                    .set("type", ParamValue::Str("out".into()))
                    .set("start", ParamValue::Float(2.0))
                    .set("duration", ParamValue::Float(0.5)),
                "fade=t=out:st=2:d=0.5",
            ),
            (
                "fps",
                Params::new().set("rate", ParamValue::Int(30)),
                "fps=30",
            ),
            (
                "minterpolate",
                Params::new()
                    .set("fps", ParamValue::Int(60))
                    .set("mi_mode", ParamValue::Str("blend".into())),
                "minterpolate=fps=60:mi_mode=blend",
            ),
            (
                "tile",
                Params::new()
                    .set("cols", ParamValue::Int(3))
                    .set("rows", ParamValue::Int(2)),
                "tile=3x2",
            ),
        ];

        for (name, params, expected) in cases {
            assert_eq!(map(FilterTarget::Video, name, params), expected);
        }
    }

    #[test]
    fn audio_filter_catalog_maps_eq_dynamics_noise_loudness_and_format_filters() {
        let cases = [
            (
                "high_pass",
                Params::new().set("frequency", ParamValue::Int(200)),
                "highpass=f=200",
            ),
            (
                "low_pass",
                Params::new().set("frequency", ParamValue::Int(3000)),
                "lowpass=f=3000",
            ),
            (
                "compressor",
                Params::new()
                    .set("threshold", ParamValue::Float(-20.0))
                    .set("ratio", ParamValue::Float(4.0)),
                "acompressor=threshold=-20:ratio=4",
            ),
            (
                "equalizer",
                Params::new()
                    .set("frequency", ParamValue::Int(1000))
                    .set("width", ParamValue::Float(2.0))
                    .set("gain", ParamValue::Float(3.5)),
                "equalizer=f=1000:width_type=h:width=2:gain=3.5",
            ),
            (
                "limiter",
                Params::new().set("limit", ParamValue::Float(0.95)),
                "alimiter=limit=0.95",
            ),
            (
                "gate",
                Params::new()
                    .set("threshold", ParamValue::Float(-35.0))
                    .set("ratio", ParamValue::Float(2.0)),
                "agate=threshold=-35:ratio=2",
            ),
            (
                "noise_reduction",
                Params::new().set("amount", ParamValue::Float(0.4)),
                "afftdn=nf=-10",
            ),
            (
                "silenceremove",
                Params::new()
                    .set("threshold", ParamValue::Str("-45dB".into()))
                    .set("duration", ParamValue::Float(0.25)),
                "silenceremove=start_periods=1:start_silence=0.25:start_threshold=-45dB",
            ),
            (
                "silencedetect",
                Params::new()
                    .set("noise", ParamValue::Str("-42dB".into()))
                    .set("duration", ParamValue::Float(0.5)),
                "silencedetect=noise=-42dB:d=0.5",
            ),
            (
                "loudnorm",
                Params::new()
                    .set("I", ParamValue::Float(-16.0))
                    .set("TP", ParamValue::Float(-1.5))
                    .set("LRA", ParamValue::Float(11.0)),
                "loudnorm=I=-16:TP=-1.5:LRA=11",
            ),
            ("loudnorm", Params::new(), "loudnorm"),
            (
                "echo",
                Params::new()
                    .set("in_gain", ParamValue::Float(0.8))
                    .set("out_gain", ParamValue::Float(0.9))
                    .set("delays", ParamValue::Int(60))
                    .set("decays", ParamValue::Float(0.4)),
                "aecho=0.8:0.9:60:0.4",
            ),
            (
                "delay",
                Params::new().set("ms", ParamValue::Int(250)),
                "adelay=250|250",
            ),
            (
                "aformat",
                Params::new()
                    .set("sample_rate", ParamValue::Str("48000".into()))
                    .set("channel_layout", ParamValue::Str("stereo".into())),
                "aformat=sample_rates=48000:channel_layouts=stereo",
            ),
            (
                "aresample",
                Params::new().set("rate", ParamValue::Int(48_000)),
                "aresample=48000",
            ),
            (
                "channelmap",
                Params::new().set("map", ParamValue::Str("0-1|1-0".into())),
                "channelmap=map=0-1|1-0",
            ),
            (
                "stereotools",
                Params::new().set("balance", ParamValue::Float(-0.2)),
                "stereotools=balance_out=-0.2",
            ),
            ("volumedetect", Params::new(), "volumedetect"),
            ("astats", Params::new(), "astats"),
        ];

        for (name, params, expected) in cases {
            assert_eq!(map(FilterTarget::Audio, name, params), expected);
        }
    }

    #[test]
    fn unknown_filters_pass_through_only_when_raw_passthrough_is_allowed() {
        for target in [FilterTarget::Video, FilterTarget::Audio] {
            let raw = filter(target, "custom_unknown", Params::new());
            assert!(to_ffmpeg_filter(&raw, &FfmpegConfig::default()).is_err());
            let trusted = FfmpegConfig::default().with_raw_passthrough();
            assert_eq!(to_ffmpeg_filter(&raw, &trusted).unwrap(), "custom_unknown");
        }
    }
}
