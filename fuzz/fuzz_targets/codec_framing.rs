#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use rskit_codec::framing::{read_frame, write_frame};

const MAX_BYTES: usize = 4096;

fuzz_target!(|data: &[u8]| {
    let mut reader = Cursor::new(data);
    while let Ok(Some(frame)) = read_frame(&mut reader, MAX_BYTES) {
        assert!(frame.len() <= MAX_BYTES);
        let mut encoded = Vec::new();
        write_frame(&mut encoded, &frame, MAX_BYTES).expect("a read frame can be written");
        let reread =
            read_frame(&mut Cursor::new(encoded), MAX_BYTES).expect("a written frame can be read");
        assert_eq!(reread.as_deref(), Some(frame.as_slice()));
    }
});
