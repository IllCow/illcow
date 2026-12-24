//! Audio engine for discrete and continuous audio. See `docs/` for details.

mod audio_streams;
mod engine;
mod graph_handler;

pub use audio_streams::{
    AudioStream, BoxedEffectProcess, ListMutation, RegisteredStream, StreamEffect, StreamMutation,
    TrackClip,
};
pub use engine::{Engine, PlaybackConstants, PlaybackParameters};
