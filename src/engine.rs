//! Playback backend: audio thread, controller, and cleaner.

use std::thread::JoinHandle;

use cpal::Stream;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::Consumer;

use crate::audio_streams::{AudioStream, RegisteredStream, StreamMutation};
use crate::graph_handler::{ControlGraph, GraphReceiver, RenderGraph, create_thread_graphs};

// Upper bound on `max_recursion_depth`.
const MAX_RECURSION_DEPTH: usize = 256;

/// Audio settings from the opened device.
#[derive(Clone, Debug)]
pub struct PlaybackConstants {
    pub sample_rate: u32,
    pub channels: usize,
    pub sample_format: cpal::SampleFormat,
}

/// Playback configuration.
#[derive(Clone, Debug, Default)]
pub struct PlaybackParameters {
    /// Max nesting of compound nodes.
    pub max_recursion_depth: usize,
}

struct ThreadsHolder {
    audio_thread: Stream,
    cleaner_thread: JoinHandle<()>,
    ret_rx: Consumer<RenderGraph>,
}

/// Owns playback and the control graph.
pub struct Engine {
    thread_holder: Option<ThreadsHolder>,
    graph: ControlGraph,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            thread_holder: None,
            graph: ControlGraph::default(),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.thread_holder.is_some()
    }

    pub fn add_stream(
        &mut self,
        stream: AudioStream,
    ) -> Result<RegisteredStream, Box<dyn std::error::Error>> {
        self.graph.add_stream(stream)
    }

    pub fn remove_stream(
        &mut self,
        stream: RegisteredStream,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.graph.remove_stream(stream)
    }

    pub fn mutate_stream(
        &mut self,
        stream: RegisteredStream,
        mutation: StreamMutation,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.graph.mutate_stream(stream, mutation)
    }

    /// Seeks playback to `time` seconds.
    pub fn seek_playback(&mut self, time: f64) -> Result<(), Box<dyn std::error::Error>> {
        self.graph.seek_playback(time)
    }

    pub fn set_playback_source(
        &mut self,
        source: RegisteredStream,
    ) -> Result<Option<RegisteredStream>, Box<dyn std::error::Error>> {
        self.graph.set_playback_source(source)
    }

    pub fn clear_playback_source(
        &mut self,
    ) -> Result<Option<RegisteredStream>, Box<dyn std::error::Error>> {
        self.graph.clear_playback_source()
    }

    /// Opens the output device and starts playback.
    pub fn start_playback(
        &mut self,
        params: PlaybackParameters,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.thread_holder.is_some() {
            return Err("playback is already running".into());
        }
        if params.max_recursion_depth > MAX_RECURSION_DEPTH {
            return Err(format!("max_recursion_depth must be <= {MAX_RECURSION_DEPTH}").into());
        }

        let pending_seek = self.graph.pending_seek.take();
        let (controller, receiver, cleaner_thread, mut ret_rx) =
            create_thread_graphs(&mut self.graph, params);

        let audio_thread = match start_audio_thread(receiver, pending_seek) {
            Ok(stream) => stream,
            Err(err) => {
                // Restore control graph if the audio thread failed to start.
                if let Ok(returned) = ret_rx.pop() {
                    self.graph.registered_streams = returned.registered_streams;
                    self.graph.slot_generations = returned.slot_generations;
                    self.graph.playback_source = returned.playback_source;
                }
                self.graph.pending_seek = pending_seek;

                drop(cleaner_thread);

                return Err(err);
            }
        };

        self.thread_holder = Some(ThreadsHolder {
            audio_thread,
            cleaner_thread,
            ret_rx,
        });
        self.graph.set_controller(controller);
        Ok(())
    }

    /// Stops playback and restores streams to the control graph.
    pub fn stop_playback(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let Some(ThreadsHolder {
            audio_thread,
            cleaner_thread,
            mut ret_rx,
        }) = self.thread_holder.take()
        else {
            return Err("no playback is running".into());
        };

        if let Err(err) = audio_thread.pause() {
            eprintln!("failed to pause audio stream: {err}");
        }

        // Dropping the stream runs GraphReceiver::drop, returning the graph.
        drop(audio_thread);

        let returned = ret_rx.pop();

        drop(cleaner_thread);
        self.graph.clear_controller();

        match returned {
            Ok(graph) => {
                self.graph.registered_streams = graph.registered_streams;
                self.graph.slot_generations = graph.slot_generations;
                self.graph.playback_source = graph.playback_source;
                Ok(())
            }
            Err(_) => Err("render graph was not returned by the audio thread".into()),
        }
    }
}

fn start_audio_thread(
    mut receiver: GraphReceiver,
    pending_seek: Option<f64>,
) -> Result<Stream, Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or("no default output device")?;

    let supported = device.default_output_config()?;
    let config: cpal::StreamConfig = supported.config();
    let sample_rate = config.sample_rate;
    let channels = config.channels as usize;
    let sample_format = supported.sample_format();

    let max_depth = receiver
        .graph
        .as_ref()
        .ok_or("no render graph")?
        .playback_parameters
        .max_recursion_depth;
    // Extra level so max-depth compound nodes have scratch for children.
    let mut scratch: Vec<Vec<f32>> = vec![vec![0.0; channels]; max_depth.saturating_add(1)];

    if let Some(graph) = receiver.graph.as_mut() {
        graph.set_playback_constants(PlaybackConstants {
            sample_rate,
            channels,
            sample_format,
        });
        if let Some(time) = pending_seek {
            graph.seek(time);
        }
    }

    let stream = match sample_format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                receiver.update();
                if let Some(graph) = receiver.graph.as_mut() {
                    for frame in data.chunks_mut(channels) {
                        graph.forward(frame, &mut scratch);
                    }
                } else {
                    data.fill(0.0);
                }
            },
            |err| eprintln!("audio stream error: {err}"),
            None,
        )?,
        format => return Err(format!("unsupported sample format: {format:?}").into()),
    };

    stream.play()?;
    Ok(stream)
}
