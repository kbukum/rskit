#![no_main]

use libfuzzer_sys::fuzz_target;
use rskit_database::{QueryConfig, parse_query_string};

fuzz_target!(|data: &[u8]| {
    let Ok(query) = std::str::from_utf8(data) else {
        return;
    };
    let config = QueryConfig {
        allowed_sorts: vec!["name".to_string()],
        allowed_filters: vec!["status".to_string()],
        ..QueryConfig::default()
    };

    let params = parse_query_string(query, &config);
    assert!(params.page >= 1);
    assert!((1..=config.max_page_size).contains(&params.page_size));
    assert!(params.offset() >= 0);
    assert!(params.sort_by.is_none_or(|column| column == "name"));
    assert!(params.filters.iter().all(|filter| filter.field == "status"));
});
