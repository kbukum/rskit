fn normalized_prefix(prefix: Option<&str>) -> Option<&str> {
    prefix
        .map(str::trim)
        .map(|prefix| prefix.trim_matches('/'))
        .filter(|prefix| !prefix.is_empty())
}

/// Join an optional storage prefix and object key using normalized `/` separators.
#[must_use]
pub fn prefixed_key(prefix: Option<&str>, key: &str) -> String {
    let key = key.trim_start_matches('/');
    match normalized_prefix(prefix) {
        Some(prefix) if key.is_empty() => format!("{prefix}/"),
        Some(prefix) => format!("{prefix}/{key}"),
        None => key.to_string(),
    }
}

/// The caller-facing key of a stored object: `stored_key` with the [`prefixed_key`] prefix removed.
#[must_use]
pub fn unprefixed_key(prefix: Option<&str>, stored_key: &str) -> String {
    normalized_prefix(prefix)
        .and_then(|prefix| stored_key.strip_prefix(prefix))
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(stored_key)
        .to_string()
}
