/*
Starts and owns the playback backend: the audio thread, the graph controller, and the cleaner thread
*/
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;
use rtrb::Consumer;

use crate::audio_streams::{AudioStream, RegisteredStream};
use crate::graph_handler::{ControlGraph, GraphReceiver, RenderGraph, create_thread_graphs};

// Audio settings shared by the threads after the output device has been opened
#[derive(Clone, Debug)]
pub struct PlaybackConstants {
    pub sample_rate: u32,
    pub channels: usize,
    pub sample_format: cpal::SampleFormat
}

#[derive(Clone, Debug, Default)]
pub struct PlaybackParameters {
    pub max_recursion_depth: usize,
}


// Keeps everything playback-related alive for as long as the engine is running
struct ThreadsHolder {
    pub audio_thread: Stream,
    pub cleaner_thread: JoinHandle<()>,
    pub ret_rx: Consumer<RenderGraph>,
    pub constants: PlaybackConstants
}

// The main entry point the user talks to for starting playback
pub struct Engine {
    thread_holder: Option<ThreadsHolder>,
    graph: ControlGraph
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

    pub fn add_stream(&mut self, stream: AudioStream) -> RegisteredStream {
        self.graph.add_stream(stream)
    }

    pub fn set_playback_source(
        &mut self,
        source: RegisteredStream,
    ) -> Option<RegisteredStream> {
        self.graph.set_playback_source(source)
    }

    // opens the output device, starts the audio thread and cleaner thread, and stores their handles
    pub fn start_playback(&mut self, params: PlaybackParameters) -> Result<(), Box<dyn std::error::Error>> {
        if !self.thread_holder.is_none() {
            return Err("Playback alread started".into());
        }
        let (controller, receiver, cleaner_thread, mut ret_rx) = create_thread_graphs(&mut self.graph, params);

        let(audio_thread, constants) = match start_audio_thread(receiver) {
            Ok(started) => started,
            Err(err) => {
                if let Ok(returned) = ret_rx.pop() {
                    self.graph.registered_streams = returned.registered_streams;
                    self.graph.playback_source = returned.playback_source;
                } else {
                    panic!("Render graph not returned by audio thread");
                }

                drop(cleaner_thread);

                return Err(err);
            }
        };
        
        let holder = ThreadsHolder {audio_thread, cleaner_thread, ret_rx, constants};
        self.thread_holder = Some(holder);
        self.graph.set_controller(controller);
        Ok(())
    }

    pub fn stop_playback(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let Some(ThreadsHolder { audio_thread, mut ret_rx, .. }) =
            self.thread_holder.take()
        else {
            return Err("No playback running to stop".into());
        };
        
        if let Err(err) = audio_thread.pause() {
            eprintln!("Failed to pause audio stream: {err}");
        }

        drop(audio_thread);

        if let Ok(returned) = ret_rx.pop() {
            self.graph.registered_streams = returned.registered_streams;
            self.graph.playback_source = returned.playback_source;
        } else {
            panic!("Render graph not returned by audio thread");
        }
        
        self.graph.clear_controller();
        self.thread_holder = None;
        Ok(())
    }
}

// opens the default output device and starts a cpal stream that updates the graph every buffer
fn start_audio_thread(mut receiver: GraphReceiver) -> Result<(Stream, PlaybackConstants), Box<dyn std::error::Error>> {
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
        .ok_or("No receiver graph")?
        .playback_parameters
        .max_recursion_depth;
    let mut scratch: Vec<Vec<f32>> = vec![vec![0.0; channels]; max_depth];

    if let Some(graph) = receiver.graph.as_mut() {
        graph.playback_constants = PlaybackConstants { sample_rate, channels, sample_format };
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
    Ok((stream, PlaybackConstants { sample_rate, channels, sample_format }))
}
