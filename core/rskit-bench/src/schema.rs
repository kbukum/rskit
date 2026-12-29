//! Schema version constants for bench result serialization.
//!
//! Result JSON is a public wire contract: consumers compare runs by the identity, version, and
//! metric `direction` fields, so any change to them needs a new [`SCHEMA_VERSION`].

/// Schema version for `BenchRunResult` JSON format.
pub const SCHEMA_VERSION: &str = "1.0";

/// Schema URL for JSON validation; an identifier, not a fetch target.
pub const SCHEMA_URL: &str = "https://gokit.dev/bench/v1/schema.json";

/// Returns the schema version (for serde defaults).
pub fn version() -> String {
    SCHEMA_VERSION.to_string()
}

/// Returns the schema URL (for serde defaults).
pub fn schema_url() -> String {
    SCHEMA_URL.to_string()
}
