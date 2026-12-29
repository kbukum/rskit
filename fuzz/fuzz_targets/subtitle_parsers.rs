#![no_main]

use libfuzzer_sys::fuzz_target;
use rskit_media::SubtitleTrack;

fuzz_target!(|data: &[u8]| {
    let Ok(content) = std::str::from_utf8(data) else {
        return;
    };

    if let Ok(track) = SubtitleTrack::from_srt(content) {
        let _ = track.to_srt();
    }
    if let Ok(track) = SubtitleTrack::from_vtt(content) {
        let _ = track.to_vtt();
    }
});
