//!
//! # illcow
//!
//! A work-in-progress audio engine supporting both discrete audio (`.wav`,
//! `.mp3`, ...) and continuous, mathematically-defined audio with no built-in
//! sample rate.
//!
//! See the crate-level docs in `docs/` for architecture, API, and real-time
//! threading notes.

mod audio_streams;
mod engine;
mod graph_handler;

pub use audio_streams::{AudioStream, BoxedEffectProcess, RegisteredStream, StreamEffect};
pub use engine::{Engine, PlaybackConstants, PlaybackParameters};
