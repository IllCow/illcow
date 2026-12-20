use cpal::Stream;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::graph::{AudioGraph, StreamSlot};
use crate::source::{AudioStream, RegisteredStream};

pub struct Engine {
    graph: Arc<Mutex<AudioGraph>>,
    playback: Option<Stream>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            graph: Arc::new(Mutex::new(AudioGraph {
                registered_streams: Vec::new(),
                free_ids: Vec::new(),
                max_recursion_depth: 64,
                playback_source: None,
            })),
            playback: None,
        }
    }

    pub fn register_stream(&mut self, stream: AudioStream) -> RegisteredStream {
        let mut graph = self.graph.lock().expect("audio graph mutex poisoned");
        if let Some(id) = graph.free_ids.pop() {
            graph.registered_streams[id].stream = Some(stream);
            graph.registered_streams[id].generation += 1;
            RegisteredStream(id, graph.registered_streams[id].generation)
        } else {
            let id = graph.registered_streams.len();
            graph.registered_streams.push(StreamSlot {
                stream: Some(stream),
                generation: 0,
            });
            RegisteredStream(id, 0)
        }
    }

    fn confirm_registration_with_graph(
        &self,
        stream: &RegisteredStream,
        graph: MutexGuard<'_, AudioGraph>,
    ) -> bool {
        graph.registered_streams[stream.0].generation == stream.1
    }

    pub fn confirm_registration(&self, stream: &RegisteredStream) -> bool {
        let graph = self.graph.lock().expect("audio graph mutex poisoned");
        self.confirm_registration_with_graph(stream, graph)
    }

    pub fn free_stream(&mut self, stream: RegisteredStream) -> Option<AudioStream> {
        let mut graph = self.graph.lock().expect("audio graph mutex poisoned");
        let slot = graph.registered_streams.get_mut(stream.0)?;
        let removed = slot.stream.take()?;
        graph.free_ids.push(stream.0);
        Some(removed)
    }

    pub fn free_stream_deep(&mut self, stream: RegisteredStream) {
        let mut graph = self.graph.lock().expect("audio graph mutex poisoned");
        graph.free_stream_deep(stream);
    }

    pub fn get_audio_stream(&self, source: &RegisteredStream) -> Option<AudioStream> {
        let graph = self.graph.lock().expect("audio graph mutex poisoned");
        graph.registered_streams.get(source.0)?.stream.clone()
    }

    pub fn set_playback_source(
        &mut self,
        source: &RegisteredStream,
    ) -> Option<RegisteredStream> {
        let mut graph = self.graph.lock().expect("audio graph mutex poisoned");
        let current = graph.playback_source.take();
        graph.playback_source = Some(*source);
        current
    }

    pub fn clear_playback_source(&mut self) -> Option<RegisteredStream> {
        let mut graph = self.graph.lock().expect("audio graph mutex poisoned");
        graph.playback_source.take()
    }

    pub fn start_playback(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or("no default output device")?;

        let supported = device.default_output_config()?;
        let config: cpal::StreamConfig = supported.config();
        let sample_rate = config.sample_rate as f32;
        let channels = config.channels as usize;

        let inv_sample_rate = 1.0 / (sample_rate as f64);
        let mut time = 0.0_f64;

        let graph = Arc::clone(&self.graph);
        let max_depth = graph
            .lock()
            .expect("audio graph mutex poisoned")
            .max_recursion_depth;
        let mut scratch: Vec<Vec<f32>> = vec![vec![0.0; channels]; max_depth];

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    let Ok(mut graph) = graph.lock() else {
                        data.fill(0.0);
                        return;
                    };

                    for frame in data.chunks_mut(channels) {
                        time += inv_sample_rate;
                        if let Some(source) = graph.playback_source {
                            graph.forward(source, time, sample_rate, frame, &mut scratch);
                        } else {
                            frame.fill(0.0);
                        }
                    }
                },
                |err| eprintln!("audio stream error: {err}"),
                None,
            )?,
            format => return Err(format!("unsupported sample format: {format:?}").into()),
        };

        stream.play()?;
        self.playback = Some(stream);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_sum_and_clipbox_render() {
        let mut engine = Engine::new();
        let s1 = engine.register_stream(AudioStream::Sine {
            freq: 440.0,
            gain: 0.25,
            phase: 0.0,
        });
        let s2 = engine.register_stream(AudioStream::Sine {
            freq: 880.0,
            gain: 0.25,
            phase: 0.0,
        });
        let inner_sum = engine.register_stream(AudioStream::Sum {
            streams: vec![s1, s2],
        });
        let clipped = engine.register_stream(AudioStream::ClipBox {
            stream: inner_sum,
            start_time: 0.0,
            end_time: 1.0,
            offset_time: 0.0,
        });
        let outer_sum = engine.register_stream(AudioStream::Sum {
            streams: vec![clipped],
        });

        let mut graph = engine.graph.lock().unwrap();
        let mut scratch = vec![vec![0.0; 2]; graph.max_recursion_depth];
        let mut out = [0.0_f32; 2];
        graph.forward(outer_sum, 0.1, 48_000.0, &mut out, &mut scratch);
        assert!(out[0].is_finite() && out[1].is_finite());
    }
}
