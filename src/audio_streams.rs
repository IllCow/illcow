//!
//! Audio stream node definitions and the recursive rendering logic for
//! [`RenderGraph`].
//!
//! Nodes are value-based and own their own running state (phase, clip sample
//! counter, etc.). They are moved between the control thread and the audio
//! thread over a bounded command queue, so no shared-memory synchronization is
//! needed while rendering.

use std::f64::consts::TAU;

use crate::engine::PlaybackConstants;
use crate::graph_handler::RenderGraph;

/// A handle to a registered stream: `(slot index, generation)`.
///
/// The generation makes it possible to detect a stale handle after its slot has
/// been freed and reused for a different stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisteredStream(pub(crate) usize, pub(crate) u64);

/// A single node in the audio graph.
pub enum AudioStream {
    /// Outputs silence (all zero samples).
    Silence,
    /// A continuous sine wave.
    Sine {
        freq: f32,
        gain: f32,
        /// The phase the wave starts at. `curr_phase` should be initialized to
        /// this value.
        init_phase: f64,
        /// The running phase, advanced every rendered sample.
        curr_phase: f64,
    },
    /// Forwards `stream` only while this node's sample counter is within
    /// `[start_time, end_time)` (times in seconds, relative to this node's first
    /// rendered sample). Outside that window it outputs silence.
    ClipBox {
        stream: RegisteredStream,
        start_time: f64,
        end_time: f64,
        /// Reserved for future "offset into child" semantics. Currently unused.
        offset_time: f64,
        current_sample: u64,
    },
    /// Delays `stream` by `offset_time` seconds, outputting silence first.
    Offset {
        stream: RegisteredStream,
        offset_time: f64,
        current_sample: u64,
    },
    /// Mixes the outputs of its child streams.
    Sum { streams: Vec<RegisteredStream> },
    /// Renders `stream` and then applies `effects` to the resulting frame.
    LayeredEffect {
        stream: RegisteredStream,
        effects: Vec<StreamEffect>,
    },
}

/// A boxed, `Send` effect closure.
pub type BoxedEffectProcess = Box<dyn FnMut(&mut [f32], &PlaybackConstants) + Send>;

/// A per-frame effect applied to a rendered frame.
pub enum StreamEffect {
    StatelessEffect {
        process: fn(&mut [f32], &PlaybackConstants),
    },
    InlineEffect {
        state: [f32; 8],
        process: fn(&mut [f32], &mut [f32; 8], &PlaybackConstants),
    },
    BoxedEffect {
        process: BoxedEffectProcess,
    },
}

impl StreamEffect {
    fn process(&mut self, frame: &mut [f32], constants: &PlaybackConstants) {
        match self {
            StreamEffect::StatelessEffect { process } => process(frame, constants),
            StreamEffect::InlineEffect { state, process } => process(frame, state, constants),
            StreamEffect::BoxedEffect { process } => process(frame, constants),
        }
    }
}

impl RenderGraph {
    /// Converts seconds to a sample count.
    fn time_to_sample(&self, time: f64) -> u64 {
        (time * f64::from(self.playback_constants.sample_rate)) as u64
    }

    /// Recursively renders `stream` into `frame`.
    ///
    /// `scratch` is a caller-provided pool of temporary per-channel buffers, one
    /// entry per recursion level, so no allocation happens while rendering.
    fn audio_stream_forward(
        &mut self,
        stream: &RegisteredStream,
        frame: &mut [f32],
        scratch: &mut [Vec<f32>],
        depth: usize,
    ) {
        if depth > self.playback_parameters.max_recursion_depth {
            frame.fill(0.0);
            return;
        }

        let Some(mut audio_stream) = self.take_audio_stream(stream) else {
            // Missing or stale reference: render silence without mutating the slot.
            frame.fill(0.0);
            return;
        };

        match &mut audio_stream {
            AudioStream::Silence => {
                frame.fill(0.0);
            }
            AudioStream::Sine {
                freq,
                gain,
                curr_phase,
                ..
            } => {
                let sample = (curr_phase.sin() * f64::from(*gain)) as f32;
                frame.fill(sample);
                *curr_phase += f64::from(*freq) * TAU * self.inv_sample_rate;
            }
            AudioStream::ClipBox {
                stream: inner_stream,
                start_time,
                end_time,
                current_sample,
                ..
            } => {
                if *current_sample >= self.time_to_sample(*start_time)
                    && *current_sample < self.time_to_sample(*end_time)
                {
                    self.audio_stream_forward(inner_stream, frame, scratch, depth + 1);
                } else {
                    frame.fill(0.0);
                }
                *current_sample += 1;
            }
            AudioStream::Offset {
                stream: inner_stream,
                offset_time,
                current_sample,
            } => {
                let delay = self.time_to_sample(*offset_time);
                if *current_sample < delay {
                    frame.fill(0.0);
                } else {
                    self.audio_stream_forward(inner_stream, frame, scratch, depth + 1);
                }
                *current_sample += 1;
            }
            AudioStream::Sum { streams } => {
                frame.fill(0.0);

                if let Some((child_frame, rest_scratch)) = scratch.split_first_mut() {
                    for child in streams {
                        let child_slice = &mut child_frame[..frame.len()];
                        self.audio_stream_forward(child, child_slice, rest_scratch, depth + 1);
                        for (out, &value) in frame.iter_mut().zip(child_slice.iter()) {
                            *out += value;
                        }
                    }
                }
                // If no scratch is left (max depth reached), keep this node's
                // state and leave the frame silent instead of dropping it.
            }
            AudioStream::LayeredEffect {
                stream: inner_stream,
                effects,
            } => {
                self.audio_stream_forward(inner_stream, frame, scratch, depth + 1);
                for effect in effects {
                    effect.process(frame, &self.playback_constants);
                }
            }
        }

        self.return_audio_stream(stream, audio_stream);
    }

    /// Renders one frame (a single sample across all channels) from the current
    /// playback source.
    pub fn forward(&mut self, frame: &mut [f32], scratch: &mut [Vec<f32>]) {
        let Some(source) = self.playback_source else {
            frame.fill(0.0);
            return;
        };
        self.audio_stream_forward(&source, frame, scratch, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{PlaybackConstants, PlaybackParameters};

    fn test_graph() -> RenderGraph {
        RenderGraph {
            registered_streams: vec![
                Some(AudioStream::Sine {
                    freq: 440.0,
                    gain: 0.5,
                    init_phase: 0.0,
                    curr_phase: 0.0,
                }),
                Some(AudioStream::Sum {
                    streams: vec![RegisteredStream(0, 0)],
                }),
            ],
            slot_generations: vec![0, 0],
            playback_source: Some(RegisteredStream(1, 0)),
            playback_parameters: PlaybackParameters {
                max_recursion_depth: 8,
            },
            playback_constants: PlaybackConstants {
                sample_rate: 48_000,
                channels: 2,
                sample_format: cpal::SampleFormat::F32,
            },
            inv_sample_rate: 1.0 / 48_000.0,
        }
    }

    #[test]
    fn sum_preserves_its_state_across_frames() {
        let mut graph = test_graph();
        let mut scratch = vec![vec![0.0; 2]; 9];
        let mut frame = [0.0_f32; 2];

        for _ in 0..3 {
            graph.forward(&mut frame, &mut scratch);
            assert!(
                graph.registered_streams[1].is_some(),
                "the Sum node must not be dropped after rendering"
            );
        }
    }

    #[test]
    fn stale_handle_renders_silence_without_polluting_the_slot() {
        let mut graph = test_graph();
        // Point playback at a generation that does not exist.
        graph.playback_source = Some(RegisteredStream(0, 999));

        let mut scratch = vec![vec![0.0; 2]; 9];
        let mut frame = [1.0_f32; 2];
        graph.forward(&mut frame, &mut scratch);

        assert_eq!(frame, [0.0, 0.0]);
        // The slot must still contain its original stream.
        assert!(graph.registered_streams[0].is_some());
    }
}
