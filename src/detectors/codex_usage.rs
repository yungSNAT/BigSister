//! Timestamp provenance attached to an accounted usage observation.

/// Provenance of the timestamp attached to an accounted usage observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampProvenance {
    Event,
    StreamPrevious,
    SessionStart,
    FileMtime,
    Unknown,
}
