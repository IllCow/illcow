/*
Manages the graph (data for the engine like current clips and sample rate etc.) and contact between the main thread and the audio thread
*/
use std::thread;
use std::time::Duration;

use rtrb::Consumer;

use crate::{audio_streams::{AudioStream, RegisteredStream}, engine::{PlaybackConstants, PlaybackParameters}};

// All commands that the main thread can send to the audio thread
pub(crate) enum GraphCommand {
    ClearPlaybackSource,
    SetPlaybackSource {
        source: RegisteredStream
    },
    AddAudioStream {
        stream: AudioStream,
        id: usize
    },
    KillAudioStream {
        id: usize
    }
}

// Let the main thread clean up the audio threads trash
pub(crate) struct Garbage {
    stream: Option<AudioStream>,
}

// all the data that both the audio thread and the main thread wants to use
#[derive(Default)]
pub(crate) struct ControlGraph {
    controller: Option<GraphController>,
    pub registered_streams: Vec<Option<AudioStream>>,
    pub slot_generations: Vec<u64>,
    pub free_ids: Vec<usize>,
    pub playback_source: Option<RegisteredStream>,

}
impl ControlGraph {
    pub fn set_controller(&mut self, controller: GraphController) {
        self.controller = Some(controller);
    }
    pub fn clear_controller(&mut self) {
        self.controller = None;
    }
    pub fn add_stream(&mut self, stream: AudioStream) -> RegisteredStream {
        let registration;
        let id;
        if let Some(free_id) = self.free_ids.pop() {
            id = free_id;
            self.slot_generations[id] += 1;
            registration = RegisteredStream(id, self.slot_generations[id]);
        } else {
            id = self.registered_streams.len();
            self.slot_generations.push(0);
            self.registered_streams.push(None);
            registration =  RegisteredStream(id, 0);
        }
        if let Some(controller) = &mut self.controller {
            controller.send_command(GraphCommand::AddAudioStream { stream, id:registration.0 });
        } else {
            self.registered_streams[id] = Some(stream);
        }
        registration
    }

    pub fn set_playback_source(
        &mut self,
        source: RegisteredStream,
    ) -> Option<RegisteredStream> {
        let previous = self.playback_source.replace(source);
        if let Some(controller) = &mut self.controller {
            controller.send_command(GraphCommand::SetPlaybackSource { source });
        }
        previous
    }
}

pub(crate) struct RenderGraph {
    pub registered_streams: Vec<Option<AudioStream>>,
    pub playback_source: Option<RegisteredStream>,
    pub playback_parameters: PlaybackParameters,
    pub playback_constants: PlaybackConstants
}

impl RenderGraph {
    pub fn take_audio_stream(&mut self, stream: &RegisteredStream) -> AudioStream {
        if let Some(audio_stream) = self.registered_streams[stream.0].take() {
            return audio_stream;
        } else {
            return AudioStream::Silence;
        }
    }
    pub fn return_audio_stream(&mut self, stream: &RegisteredStream, audio_stream: AudioStream) {
        self.registered_streams[stream.0] = Some(audio_stream);
    }
}

// The controller the main thread uses to talk to the audio thread
pub(crate) struct GraphController {
    cmd_tx: rtrb::Producer<GraphCommand>,
}

impl GraphController {
    pub fn send_command(&mut self, cmd: GraphCommand) {
        let _ = self.cmd_tx.push(cmd);
    }
}

pub(crate) struct GraphReceiver {
    pub graph: Option<RenderGraph>,
    cmd_rx: rtrb::Consumer<GraphCommand>,
    gc_tx: rtrb::Producer<Garbage>,
    ret_tx: rtrb::Producer<RenderGraph>,
}

impl GraphReceiver {
    // process all commands that are waiting from the main thread
    pub fn update(&mut self) {
        let mut garbage: Vec<Garbage> = vec![];
        if let Some(graph) = &mut self.graph {
            while let Ok(command) = self.cmd_rx.pop() {
                
                match command {
                    GraphCommand::ClearPlaybackSource => {
                        graph.playback_source = None;
                    },
                    GraphCommand::SetPlaybackSource { source } => {
                        graph.playback_source = Some(source);
                    },
                    GraphCommand::AddAudioStream { stream, id } => {
                        while id >= graph.registered_streams.len() {
                            graph.registered_streams.push(None);
                        }
                        let slot = graph.registered_streams[id].take();
                        graph.registered_streams[id] = Some(stream);
                        garbage.push(Garbage { stream: slot });

                    },
                    GraphCommand::KillAudioStream { id } => {
                        let stream = graph.registered_streams[id].take();
                        garbage.push(Garbage { stream });
                    },
                }
            }
        }
        while let Some(i) = garbage.pop() {
            self.destroy(i);
        }
    }

    // hand off an object to the cleaner thread instead of dropping it on the audio thread
    fn destroy(&mut self, garbage: Garbage) {
        let _ = self.gc_tx.push(garbage);
    }
}

// return all the audio sources when thread ended
impl Drop for GraphReceiver {
    fn drop(&mut self) {
        self.update();

        if let Some(graph) = self.graph.take() {
            let _ = self.ret_tx.push(graph);
        }
        
    }
}

// sets up the shared graph, its main-thread/audio-thread channels, and the cleaner thread
pub(crate) fn create_thread_graphs(graph: &mut ControlGraph, playback_parameters: PlaybackParameters) -> (GraphController, GraphReceiver, thread::JoinHandle<()>, Consumer<RenderGraph>) {
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(1024);
    let (gc_tx, gc_rx) = rtrb::RingBuffer::new(1024);
    let (ret_tx, ret_rx) = rtrb::RingBuffer::new(1);
    let sources = graph.registered_streams.iter_mut().map(Option::take).collect();
    (GraphController {cmd_tx},
        GraphReceiver {
            graph: Some(RenderGraph {
                playback_source: graph.playback_source.take(),
                registered_streams: sources,
                playback_parameters,
                playback_constants: PlaybackConstants {sample_rate: 0, channels: 0, sample_format: cpal::SampleFormat::F32}
            }),
            cmd_rx,
            gc_tx,
            ret_tx
        },
        spawn_cleaner(gc_rx),
        ret_rx
    )
}

// the trash thread to clean up the audio thread's messes
fn spawn_cleaner(mut gc_rx: rtrb::Consumer<Garbage>,) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !gc_rx.is_abandoned() {
            while let Ok(garbage) = gc_rx.pop() {
                drop(garbage);
            }
            thread::sleep(Duration::from_millis(20));
        }

        while let Ok(garbage) = gc_rx.pop() {
            drop(garbage);
        }
    })
}
