//!
//! Manages the render graph and the channels between the main thread, the audio
//! thread, and the cleaner ("trash") thread.
//!
//! Threading model
//! ---------------
//! * **Main thread** owns [`ControlGraph`] and a [`GraphController`] (the producer
//!   half of the command ring buffer).
//! * **Audio thread** owns [`GraphReceiver`], which holds the actual [`RenderGraph`]
//!   plus the consumer half of the command ring and the producer half of the
//!   garbage ring.
//! * **Cleaner thread** owns the consumer half of the garbage ring and drops
//!   objects that the audio thread must not drop on its real-time callback.
//!
//! When the audio stream is dropped, [`GraphReceiver`]'s `Drop` impl returns the
//! [`RenderGraph`] to the main thread through the return ring buffer, so streams
//! survive a stop/start cycle.

use std::thread;
use std::time::Duration;

use rtrb::{Consumer, PushError};

use crate::audio_streams::{AudioStream, RegisteredStream};
use crate::engine::{PlaybackConstants, PlaybackParameters};

/// Commands the main thread can send to the audio thread.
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
}

/// An [`AudioStream`] handed to the cleaner thread so its heap allocations
/// (boxed effects, `Vec`s) are freed off the real-time audio thread.
pub(crate) struct Garbage {
    stream: AudioStream,
}

/// The main thread's view of the graph: slot metadata plus the streams that have
/// not yet been handed to the audio thread.
#[derive(Default)]
pub(crate) struct ControlGraph {
    controller: Option<GraphController>,
    pub(crate) registered_streams: Vec<Option<AudioStream>>,
    pub(crate) slot_generations: Vec<u64>,
    pub(crate) free_ids: Vec<usize>,
    pub(crate) playback_source: Option<RegisteredStream>,
}

impl ControlGraph {
    pub fn set_controller(&mut self, controller: GraphController) {
        self.controller = Some(controller);
    }

    pub fn clear_controller(&mut self) {
        self.controller = None;
    }

    /// Returns `true` if `stream` refers to a live slot with a matching
    /// generation. A freed slot is rejected because removal bumps its generation.
    pub(crate) fn is_registered(&self, stream: RegisteredStream) -> bool {
        stream.0 < self.registered_streams.len()
            && self.slot_generations.get(stream.0) == Some(&stream.1)
    }

    /// Registers a stream, either storing it locally (not playing) or sending it
    /// to the audio thread (playing). Metadata is only committed after the
    /// command is accepted, so a failed send does not corrupt the graph.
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

            // Metadata only: the stream itself now lives on the audio thread.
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

    /// Removes a registered stream. Bumping the generation immediately
    /// invalidates any outstanding handles to the freed slot.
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

    /// Sets the playback source. Returns the previous source, if any.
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

    /// Clears the playback source. Returns the previous source, if any.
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

/// The audio thread's copy of the graph, including the running stream state.
pub(crate) struct RenderGraph {
    pub(crate) registered_streams: Vec<Option<AudioStream>>,
    pub(crate) slot_generations: Vec<u64>,
    pub(crate) playback_source: Option<RegisteredStream>,
    pub(crate) playback_parameters: PlaybackParameters,
    pub(crate) playback_constants: PlaybackConstants,
    /// Cached `1.0 / sample_rate`, avoiding a divide on every rendered sample.
    pub(crate) inv_sample_rate: f64,
}

impl RenderGraph {
    /// Sets playback constants and caches the inverse sample rate.
    pub fn set_playback_constants(&mut self, constants: PlaybackConstants) {
        self.inv_sample_rate = 1.0 / f64::from(constants.sample_rate);
        self.playback_constants = constants;
    }

    /// Removes and returns the stream for `stream`, validating bounds and
    /// generation first. Missing or stale references yield `None` (rendered as
    /// silence) without mutating the slot.
    pub fn take_audio_stream(&mut self, stream: &RegisteredStream) -> Option<AudioStream> {
        let id = stream.0;
        if id >= self.registered_streams.len() || self.slot_generations.get(id) != Some(&stream.1) {
            return None;
        }
        self.registered_streams[id].take()
    }

    /// Returns a stream to its slot, but only if the reference is still valid.
    pub fn return_audio_stream(&mut self, stream: &RegisteredStream, audio_stream: AudioStream) {
        let id = stream.0;
        if id < self.registered_streams.len() && self.slot_generations.get(id) == Some(&stream.1) {
            self.registered_streams[id] = Some(audio_stream);
        }
    }
}

/// The main thread's handle for sending commands to the audio thread.
pub(crate) struct GraphController {
    cmd_tx: rtrb::Producer<GraphCommand>,
}

impl GraphController {
    /// Sends a command. On a full queue, returns the command unchanged so the
    /// caller can recover any value it owns (e.g. an `AudioStream`).
    pub fn send_command(&mut self, cmd: GraphCommand) -> Result<(), GraphCommand> {
        match self.cmd_tx.push(cmd) {
            Ok(()) => Ok(()),
            Err(PushError::Full(cmd)) => Err(cmd),
        }
    }
}

/// The audio thread's handle: the render graph plus the receive/send ends of the
/// command and garbage channels.
pub(crate) struct GraphReceiver {
    pub(crate) graph: Option<RenderGraph>,
    cmd_rx: rtrb::Consumer<GraphCommand>,
    gc_tx: rtrb::Producer<Garbage>,
    ret_tx: rtrb::Producer<RenderGraph>,
}

impl GraphReceiver {
    /// Processes every pending command from the main thread.
    ///
    /// This must not allocate on the audio thread in steady state. Adding a new
    /// slot during playback can still grow the slot vector (a rare control event);
    /// see `docs/threading.md`.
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
                        // Hand off to the cleaner thread instead of dropping here.
                        let _ = self.gc_tx.push(Garbage { stream });
                    }
                }
                GraphCommand::KillAudioStream { id, generation } => {
                    if id < graph.registered_streams.len() {
                        let stream = graph.registered_streams[id].take();
                        // Invalidate any outstanding handle to this slot.
                        graph.slot_generations[id] = generation.wrapping_add(1);
                        if let Some(stream) = stream {
                            let _ = self.gc_tx.push(Garbage { stream });
                        }
                    }
                }
            }
        }
    }
}

/// Returns the render graph to the main thread when the audio stream is dropped.
impl Drop for GraphReceiver {
    fn drop(&mut self) {
        // Flush any commands queued just before shutdown.
        self.update();

        if let Some(graph) = self.graph.take() {
            let _ = self.ret_tx.push(graph);
        }
    }
}

/// Builds the shared command/garbage/return channels and the cleaner thread.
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

/// The trash thread. Drops garbage (and thus frees heap allocations) off the
/// audio thread. It exits once the producer side (`gc_tx`, owned by
/// `GraphReceiver`) is dropped.
fn spawn_cleaner(mut gc_rx: rtrb::Consumer<Garbage>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !gc_rx.is_abandoned() {
            while let Ok(Garbage { stream }) = gc_rx.pop() {
                drop(stream);
            }
            thread::sleep(Duration::from_millis(20));
        }

        // Drain whatever was queued right before the producer was dropped.
        while let Ok(Garbage { stream }) = gc_rx.pop() {
            drop(stream);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_slot_invalidates_old_handle() {
        let mut graph = ControlGraph::default();

        let a = graph.add_stream(AudioStream::Silence).unwrap();
        assert!(graph.is_registered(a));

        graph.remove_stream(a).unwrap();
        assert!(!graph.is_registered(a));

        let b = graph.add_stream(AudioStream::Silence).unwrap();
        assert_eq!(b.0, a.0, "the freed slot should be reused");
        assert_ne!(b.1, a.1, "generation must change on reuse");
        assert!(!graph.is_registered(a), "stale handle must be rejected");
        assert!(graph.is_registered(b));
    }

    #[test]
    fn stale_playback_source_is_rejected() {
        let mut graph = ControlGraph::default();
        let a = graph.add_stream(AudioStream::Silence).unwrap();
        graph.remove_stream(a).unwrap();
        assert!(graph.set_playback_source(a).is_err());
    }
}
