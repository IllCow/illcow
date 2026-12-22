use core::time;
use std::{f64::consts::TAU, thread::current};

use cpal::Stream;

use crate::{engine::PlaybackConstants, graph_handler::RenderGraph};

#[derive(Clone, Copy, Debug)]
pub struct RegisteredStream(pub(crate) usize, pub(crate) u64);

pub enum AudioStream {
    Silence,
    Sine {
        freq: f32,
        gain: f32,
        init_phase: f64,
        curr_phase: f64
    },
    ClipBox {
        stream: RegisteredStream,
        start_time: f64,
        end_time: f64,
        offset_time: f64,
        current_sample: u64
    },
    Offset {
        stream: RegisteredStream,
        offset_time: f64,
    },
    Sum {
        streams: Vec<RegisteredStream>,
    },
    LayeredEffect {
        streams: RegisteredStream,
        effects: Vec<StreamEffect>
    }
}

pub enum StreamEffect {
    StatelessEffect {
        process: fn(&mut [f32], &PlaybackConstants),
    },
    InlineEffect {
        state: [f32; 8],
        process: fn(&mut [f32], &mut [f32; 8], &PlaybackConstants),
    },
    BoxedEffect {
        process: Box<dyn FnMut(&mut [f32], &PlaybackConstants) + Send>,
    },
}
impl StreamEffect {
    fn process(&mut self, frame: &mut [f32], constants: &PlaybackConstants) {
        match (self) {
            StreamEffect::StatelessEffect { process } => {
                process(frame, constants);
            },
            StreamEffect::InlineEffect { state, process } => {
                process(frame, state, constants);
            },
            StreamEffect::BoxedEffect { process } => {
                process(frame, constants);
            },
        }
    }
}

impl RenderGraph {
    fn current_sample_to_time(&mut self, current_sample: u64) -> f64 {
        current_sample as f64 / self.playback_constants.sample_rate as f64
    }
    fn time_to_sample(&mut self, time: f64) -> u64 {
        (time * self.playback_constants.sample_rate as f64) as u64
    }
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

        let mut audio_stream = self.take_audio_stream(stream);

        match &mut audio_stream {
            AudioStream::Silence => {
                frame.fill(0.0);
            }
            AudioStream::Sine { freq, gain, curr_phase, .. } => {
                frame.fill((curr_phase.sin() * (*gain as f64)) as f32);
                *curr_phase += self.current_sample_to_time(1) * (*freq as f64) * TAU;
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
            AudioStream::Offset { stream: inner_stream, .. } => {
                self.audio_stream_forward(inner_stream, frame, scratch, depth + 1);
            }
            AudioStream::Sum { streams } => {
                frame.fill(0.0);

                let Some((child_frame, rest_scratch)) = scratch.split_first_mut() else {
                    return;
                };

                for child_stream in streams {
                    let child_slice = &mut child_frame[..frame.len()];

                    self.audio_stream_forward(child_stream, child_slice, rest_scratch, depth + 1);

                    for (out, &val) in frame.iter_mut().zip(child_slice.iter()) {
                        *out += val;
                    }
                }
            }
            AudioStream::LayeredEffect { streams: inner_stream, effects } => {
                self.audio_stream_forward(inner_stream, frame, scratch, depth + 1);
                for effect in effects {
                    effect.process(frame, &self.playback_constants);
                }
            }
        }

        self.return_audio_stream(stream, audio_stream);
    }
    pub fn forward(&mut self, frame: &mut [f32], scratch: &mut [Vec<f32>]) {
        let mut source = RegisteredStream(0,0);
        if let Some(playback) = &self.playback_source {
            source.0 = playback.0;
            source.1 = playback.1;
        } else {
            frame.fill(0.0);
            return;
        }
        self.audio_stream_forward(&source, frame, scratch, 0);
    }
}
