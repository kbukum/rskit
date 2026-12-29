//! Compiles the Rust examples in the repository's guides.

#[doc = include_str!("../../README.md")]
#[cfg(doctest)]
struct Readme;

#[doc = include_str!("../../docs/EXAMPLES.md")]
#[cfg(doctest)]
struct Examples;

#[doc = include_str!("../../INTEGRATION.md")]
#[cfg(doctest)]
struct Integration;
