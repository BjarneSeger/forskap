//! Mirrors the command tree: one module per group, one per subcommand inside
//! it. Each group exposes a `run(...)` that [`crate::main`] dispatches to.

pub mod activity;
pub mod auth;
pub mod config;
pub mod epic;
#[cfg(target_os = "linux")]
pub mod integration;
pub mod item;
pub mod project;
pub mod queue;
pub mod search;
pub mod status;
pub mod sync;
pub mod time;

use anyhow::Result;

/// A labelled line of a view, left out while its value is empty.
pub fn field(name: &str, value: &str) -> Result<()> {
    if !value.is_empty() {
        outln!("  {:<11} {value}", crate::style::muted(&format!("{name}:")))?;
    }
    Ok(())
}

fn utc_timestamp(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .map(|at| at.display_with_offset(jiff::tz::Offset::UTC).to_string())
        .unwrap_or_else(|_| seconds.to_string())
}

#[test]
fn utc_timestamp_keeps_the_numeric_offset_and_fallback() {
    assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00+00:00");
    assert_eq!(utc_timestamp(i64::MAX), i64::MAX.to_string());
}
