//! Render graph ownership and channels between the main, audio, and cleaner
//! threads.

use std::thread;
use std::time::Duration;

use rtrb::{Consumer, PushError};

use crate::audio_streams::{AudioStream, RegisteredStream, StreamEffect, StreamMutation};
use crate::engine::{PlaybackConstants, PlaybackParameters};

pub(crate) enum GraphCommand {
    ClearPlaybackSource,
    SetPlaybackSource {
        source: RegisteredStream,
    },
    AddAudioStream {
        stream: AudioStream,
        id: usize,
        generation: u64,
    },
    KillAudioStream {
        id: usize,
        generation: u64,
    },
    MutateAudioStream {
        stream: RegisteredStream,
        mutation: Box<StreamMutation>,
    },
    SeekPlayback {
        time: f64,
    },
}

/// Value dropped on the cleaner thread.
pub(crate) enum Garbage {
    Stream(AudioStream),
    Effect(StreamEffect),
}

impl Garbage {
    pub(crate) fn discard(self) {
        match self {
            Garbage::Stream(stream) => drop(stream),
            Garbage::Effect(effect) => drop(effect),
        }
    }
}

/// Main-thread graph metadata and pending streams.
#[derive(Default)]
pub(crate) struct ControlGraph {
    controller: Option<GraphController>,
    pub(crate) registered_streams: Vec<Option<AudioStream>>,
    pub(crate) slot_generations: Vec<u64>,
    pub(crate) free_ids: Vec<usize>,
    pub(crate) playback_source: Option<RegisteredStream>,
    /// Seek position queued while stopped; applied when playback starts.
    pub(crate) pending_seek: Option<f64>,
}

impl ControlGraph {
    pub fn set_controller(&mut self, controller: GraphController) {
        self.controller = Some(controller);
    }

    pub fn clear_controller(&mut self) {
        self.controller = None;
    }

    /// Checks slot bounds and generation.
    pub(crate) fn is_registered(&self, stream: RegisteredStream) -> bool {
        stream.0 < self.registered_streams.len()
            && self.slot_generations.get(stream.0) == Some(&stream.1)
    }

    /// Registers a stream; metadata is committed only if the command is queued.
    pub fn add_stream(
        &mut self,
        stream: AudioStream,
    ) -> Result<RegisteredStream, Box<dyn std::error::Error>> {
        let reused = self.free_ids.last().copied();
        let (id, generation) = match reused {
            Some(id) => (id, self.slot_generations[id].wrapping_add(1)),
            None => (self.registered_streams.len(), 0),
        };
        let registration = RegisteredStream(id, generation);

        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::AddAudioStream {
                stream,
                id,
                generation,
            }) {
                Ok(()) => {}
                Err(GraphCommand::AddAudioStream { .. }) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }

            if let Some(free) = reused {
                self.free_ids.pop();
                self.slot_generations[free] = generation;
            } else {
                self.slot_generations.push(0);
                self.registered_streams.push(None);
            }
        } else if let Some(free) = reused {
            self.free_ids.pop();
            self.slot_generations[free] = generation;
            self.registered_streams[free] = Some(stream);
        } else {
            self.slot_generations.push(0);
            self.registered_streams.push(Some(stream));
        }

        Ok(registration)
    }

    /// Removes a stream and invalidates its handle.
    pub fn remove_stream(
        &mut self,
        stream: RegisteredStream,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let id = stream.0;
        if !self.is_registered(stream) {
            return Err(
                format!("stream {} (generation {}) is not registered", id, stream.1).into(),
            );
        }

        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::KillAudioStream {
                id,
                generation: stream.1,
            }) {
                Ok(()) => {}
                Err(GraphCommand::KillAudioStream { .. }) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }
        }

        self.registered_streams[id] = None;
        self.slot_generations[id] = self.slot_generations[id].wrapping_add(1);
        self.free_ids.push(id);
        Ok(())
    }

    /// Applies a partial mutation to a stream, queued while playback is running.
    pub fn mutate_stream(
        &mut self,
        stream: RegisteredStream,
        mutation: StreamMutation,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if !self.is_registered(stream) {
            return Err(format!(
                "stream {} (generation {}) is not registered",
                stream.0, stream.1
            )
            .into());
        }

        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::MutateAudioStream {
                stream,
                mutation: Box::new(mutation),
            }) {
                Ok(()) => {}
                Err(GraphCommand::MutateAudioStream { .. }) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }
        } else {
            let target = self.registered_streams[stream.0]
                .as_mut()
                .ok_or_else(|| format!("stream {} has no stored node", stream.0))?;
            if let Some(garbage) = mutation.apply(target) {
                garbage.discard();
            }
        }

        Ok(())
    }

    /// Seeks playback to `time` seconds, queued while playback is running.
    pub fn seek_playback(&mut self, time: f64) -> Result<(), Box<dyn std::error::Error>> {
        if !time.is_finite() || time < 0.0 {
            return Err("seek time must be a finite, non-negative number".into());
        }

        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::SeekPlayback { time }) {
                Ok(()) => {}
                Err(GraphCommand::SeekPlayback { .. }) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }
        } else {
            self.pending_seek = Some(time);
        }

        Ok(())
    }

    pub fn set_playback_source(
        &mut self,
        source: RegisteredStream,
    ) -> Result<Option<RegisteredStream>, Box<dyn std::error::Error>> {
        if !self.is_registered(source) {
            return Err(format!(
                "cannot set playback source: stream {} (generation {}) is not registered",
                source.0, source.1
            )
            .into());
        }

        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::SetPlaybackSource { source }) {
                Ok(()) => {}
                Err(GraphCommand::SetPlaybackSource { .. }) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }
        }

        Ok(self.playback_source.replace(source))
    }

    pub fn clear_playback_source(
        &mut self,
    ) -> Result<Option<RegisteredStream>, Box<dyn std::error::Error>> {
        if let Some(controller) = self.controller.as_mut() {
            match controller.send_command(GraphCommand::ClearPlaybackSource) {
                Ok(()) => {}
                Err(GraphCommand::ClearPlaybackSource) => {
                    return Err("audio command queue is full; retry later".into());
                }
                Err(_) => {
                    unreachable!("send_command only returns the pushed command back on failure")
                }
            }
        }
        Ok(self.playback_source.take())
    }
}

/// Audio-thread graph with running stream state.
pub(crate) struct RenderGraph {
    pub(crate) registered_streams: Vec<Option<AudioStream>>,
    pub(crate) slot_generations: Vec<u64>,
    pub(crate) playback_source: Option<RegisteredStream>,
    pub(crate) playback_parameters: PlaybackParameters,
    pub(crate) playback_constants: PlaybackConstants,
    pub(crate) inv_sample_rate: f64,
}

impl RenderGraph {
    /// Updates constants and caches the inverse sample rate.
    pub fn set_playback_constants(&mut self, constants: PlaybackConstants) {
        self.inv_sample_rate = 1.0 / f64::from(constants.sample_rate);
        self.playback_constants = constants;
    }

    /// Takes a stream if the handle is in bounds and generation matches.
    pub fn take_audio_stream(&mut self, stream: &RegisteredStream) -> Option<AudioStream> {
        let id = stream.0;
        if id >= self.registered_streams.len() || self.slot_generations.get(id) != Some(&stream.1) {
            return None;
        }
        self.registered_streams[id].take()
    }

    /// Borrows a stream if the handle is in bounds and generation matches.
    pub fn audio_stream_mut(&mut self, stream: &RegisteredStream) -> Option<&mut AudioStream> {
        let id = stream.0;
        if id >= self.registered_streams.len() || self.slot_generations.get(id) != Some(&stream.1) {
            return None;
        }
        self.registered_streams[id].as_mut()
    }

    /// Returns a stream if the handle is still valid.
    pub fn return_audio_stream(
        &mut self,
        stream: &RegisteredStream,
        audio_stream: AudioStream,
    ) -> bool {
        let id = stream.0;
        if id < self.registered_streams.len() && self.slot_generations.get(id) == Some(&stream.1) {
            self.registered_streams[id] = Some(audio_stream);
            true
        } else {
            false
        }
    }
}

/// Main-thread command producer.
pub(crate) struct GraphController {
    cmd_tx: rtrb::Producer<GraphCommand>,
}

impl GraphController {
    /// Returns the command back if the queue is full.
    pub fn send_command(&mut self, cmd: GraphCommand) -> Result<(), GraphCommand> {
        match self.cmd_tx.push(cmd) {
            Ok(()) => Ok(()),
            Err(PushError::Full(cmd)) => Err(cmd),
        }
    }
}

/// Audio-thread graph and channel handles.
pub(crate) struct GraphReceiver {
    pub(crate) graph: Option<RenderGraph>,
    cmd_rx: rtrb::Consumer<GraphCommand>,
    gc_tx: rtrb::Producer<Garbage>,
    ret_tx: rtrb::Producer<RenderGraph>,
}

impl GraphReceiver {
    /// Drains pending commands; called once per audio buffer.
    pub fn update(&mut self) {
        let Some(graph) = self.graph.as_mut() else {
            return;
        };

        while let Ok(command) = self.cmd_rx.pop() {
            match command {
                GraphCommand::ClearPlaybackSource => {
                    graph.playback_source = None;
                }
                GraphCommand::SetPlaybackSource { source } => {
                    graph.playback_source = Some(source);
                }
                GraphCommand::AddAudioStream {
                    stream,
                    id,
                    generation,
                } => {
                    while id >= graph.registered_streams.len() {
                        graph.registered_streams.push(None);
                        graph.slot_generations.push(0);
                    }
                    let slot = graph.registered_streams[id].take();
                    graph.slot_generations[id] = generation;
                    graph.registered_streams[id] = Some(stream);
                    if let Some(stream) = slot {
                        let _ = self.gc_tx.push(Garbage::Stream(stream));
                    }
                }
                GraphCommand::KillAudioStream { id, generation } => {
                    if id < graph.registered_streams.len() {
                        let stream = graph.registered_streams[id].take();
                        graph.slot_generations[id] = generation.wrapping_add(1);
                        if let Some(stream) = stream {
                            let _ = self.gc_tx.push(Garbage::Stream(stream));
                        }
                    }
                }
                GraphCommand::MutateAudioStream { stream, mutation } => {
                    if let Some(audio_stream) = graph.audio_stream_mut(&stream)
                        && let Some(garbage) = (*mutation).apply(audio_stream)
                    {
                        let _ = self.gc_tx.push(garbage);
                    }
                }
                GraphCommand::SeekPlayback { time } => {
                    graph.seek(time);
                }
            }
        }
    }
}

/// Returns the render graph to the main thread when the audio stream is dropped.
impl Drop for GraphReceiver {
    fn drop(&mut self) {
        self.update();

        if let Some(graph) = self.graph.take() {
            let _ = self.ret_tx.push(graph);
        }
    }
}

pub(crate) fn create_thread_graphs(
    graph: &mut ControlGraph,
    playback_parameters: PlaybackParameters,
) -> (
    GraphController,
    GraphReceiver,
    thread::JoinHandle<()>,
    Consumer<RenderGraph>,
) {
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(1024);
    let (gc_tx, gc_rx) = rtrb::RingBuffer::new(1024);
    let (ret_tx, ret_rx) = rtrb::RingBuffer::new(1);

    let sources = graph
        .registered_streams
        .iter_mut()
        .map(Option::take)
        .collect();
    let slot_generations = graph.slot_generations.clone();
    let playback_source = graph.playback_source.take();

    let receiver = GraphReceiver {
        graph: Some(RenderGraph {
            registered_streams: sources,
            slot_generations,
            playback_source,
            playback_parameters,
            playback_constants: PlaybackConstants {
                sample_rate: 0,
                channels: 0,
                sample_format: cpal::SampleFormat::F32,
            },
            inv_sample_rate: 0.0,
        }),
        cmd_rx,
        gc_tx,
        ret_tx,
    };

    (
        GraphController { cmd_tx },
        receiver,
        spawn_cleaner(gc_rx),
        ret_rx,
    )
}

/// Drops garbage off the audio thread.
fn spawn_cleaner(mut gc_rx: rtrb::Consumer<Garbage>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !gc_rx.is_abandoned() {
            while let Ok(garbage) = gc_rx.pop() {
                garbage.discard();
            }
            thread::sleep(Duration::from_millis(20));
        }

        while let Ok(garbage) = gc_rx.pop() {
            garbage.discard();
        }
    })
}
