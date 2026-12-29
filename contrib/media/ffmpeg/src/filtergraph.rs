//! Escaping and validation for values placed in FFmpeg filtergraphs.
//!
//! A filtergraph is parsed twice: the graph parser splits it at `[ ] , ;`, then each filter splits its options at `:`. Every caller-controlled value must be escaped for both levels, or it can add filters such as `movie=` that read arbitrary files.

use rskit_errors::{AppError, AppResult};

const OPTION_SPECIALS: [char; 3] = ['\\', '\'', ':'];
const GRAPH_SPECIALS: [char; 6] = ['\\', '\'', '[', ']', ',', ';'];

/// Escapes `value` so both filtergraph parsing levels read it back unchanged as a single option value.
pub(crate) fn escape_value(value: &str) -> AppResult<String> {
    if value.contains('\0') {
        return Err(AppError::invalid_input(
            "filter value",
            "must not contain NUL",
        ));
    }
    Ok(escape(&escape(value, &OPTION_SPECIALS), &GRAPH_SPECIALS))
}

/// Accepts a color name or `#RRGGBB[AA]` / `0xRRGGBB[AA]` value with an optional `@alpha`.
pub(crate) fn color(value: &str) -> AppResult<&str> {
    let (base, alpha) = value
        .split_once('@')
        .map_or((value, None), |(base, alpha)| (base, Some(alpha)));
    let hex = base.strip_prefix('#').or_else(|| base.strip_prefix("0x"));
    let base_ok = match hex {
        Some(hex) => matches!(hex.len(), 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !base.is_empty() && base.bytes().all(|b| b.is_ascii_alphabetic()),
    };
    let alpha_ok =
        alpha.is_none_or(|alpha| alpha.parse::<f64>().is_ok_and(|a| (0.0..=1.0).contains(&a)));
    if base_ok && alpha_ok {
        Ok(value)
    } else {
        Err(AppError::invalid_input(
            "color",
            format!("{value:?} is not a color name or hex color"),
        ))
    }
}

// The FFmpeg tokenizer strips unescaped leading and trailing whitespace, so those are escaped too.
fn escape(value: &str, specials: &[char]) -> String {
    let is_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let leading = value.len() - value.trim_start_matches(is_space).len();
    let trailing = value.trim_end_matches(is_space).len();
    let mut out = String::with_capacity(value.len());
    for (index, c) in value.char_indices() {
        if specials.contains(&c) || (is_space(c) && (index < leading || index >= trailing)) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{color, escape_value};

    #[test]
    fn escapes_both_parsing_levels() {
        assert_eq!(escape_value("a:b").unwrap(), r"a\\:b");
        assert_eq!(escape_value("it's").unwrap(), r"it\\\'s");
        assert_eq!(escape_value("[a];,").unwrap(), r"\[a\]\;\,");
        assert_eq!(escape_value(" x y ").unwrap(), r"\\ x y\\\ ");
        assert!(escape_value("a\0b").is_err());
    }

    #[test]
    fn colors_are_names_or_hex_with_optional_alpha() {
        for ok in ["red", "#ff0000", "0x00FF00AA", "white@0.5"] {
            assert_eq!(color(ok).unwrap(), ok);
        }
        for bad in ["", "#ff", "red,movie=x", "red@2", "red@x", "0xGG0000"] {
            assert!(color(bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn ffmpeg_reads_escaped_values_back_unchanged() {
        let Ok(probe) = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-filters"])
            .output()
        else {
            return;
        };
        if !String::from_utf8_lossy(&probe.stdout).contains(" metadata ") {
            return;
        }
        let value = " a'b\\c:d,e;f[g]=%{h} ";
        let escaped = escape_value(value).unwrap();
        let filter = format!("metadata=mode=add:key=k:value={escaped},metadata=mode=print:file=-");

        let output = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=16x16:duration=0.04",
            ])
            .args(["-vf", &filter, "-frames:v", "1", "-f", "null", "-"])
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(&format!("k={value}\n")),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
