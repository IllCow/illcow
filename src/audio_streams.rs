//! Audio stream nodes and recursive rendering.

use std::f64::consts::TAU;

use crate::engine::PlaybackConstants;
use crate::graph_handler::{Garbage, RenderGraph};

/// Handle to a registered stream: `(slot, generation)`.
/// The generation invalidates stale handles after slot reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisteredStream(pub(crate) usize, pub(crate) u64);

/// A node in the audio graph.
pub enum AudioStream {
    Silence,
    /// Continuous sine wave.
    Sine {
        freq: f32,
        gain: f32,
        /// Initial phase; set `curr_phase` to the same value.
        init_phase: f64,
        /// Running phase, advanced per sample.
        curr_phase: f64,
    },
    /// Passes child through during `[start_time, end_time)` seconds, starting
    /// the child at `offset_time` seconds when the window opens.
    ClipBox {
        stream: RegisteredStream,
        start_time: f64,
        end_time: f64,
        /// Child timeline position to start from at `start_time`.
        offset_time: f64,
        current_sample: u64,
    },
    /// Plays clips sequentially without overlap. Each clip renders for
    /// `length` seconds, followed by `gap` seconds of silence. A clip starts
    /// from `offset_time` when it begins.
    ///
    /// Initialize with `current_stream = 0`, `samples_left = 0`, and
    /// `playing = false`; rendering starts the current clip when
    /// `samples_left` reaches zero.
    Track {
        clips: Vec<TrackClip>,
        /// Active clip, or the next clip during its preceding gap.
        current_stream: usize,
        /// Remaining frames in the current play/gap segment.
        samples_left: u64,
        /// Whether the active segment is playing the clip or outputting gap.
        playing: bool,
    },
    /// Delays child by `offset_time` seconds.
    Offset {
        stream: RegisteredStream,
        offset_time: f64,
        current_sample: u64,
    },
    /// Mixes child streams.
    Sum {
        streams: Vec<RegisteredStream>,
    },
    /// Renders child, then applies `effects`.
    LayeredEffect {
        stream: RegisteredStream,
        effects: Vec<StreamEffect>,
    },
}

/// One entry in an [`AudioStream::Track`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackClip {
    pub stream: RegisteredStream,
    /// Playback duration in seconds.
    pub length: f64,
    /// Silence after this clip in seconds.
    pub gap: f64,
    /// Child timeline position to start from when the clip begins.
    pub offset_time: f64,
}

pub type BoxedEffectProcess = Box<dyn FnMut(&mut [f32], &PlaybackConstants) + Send>;

/// Per-frame effect.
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
/// A single ordered edit to a list.
///
/// Out-of-range indices are non-panicking no-ops. `mutate` returns the
/// displaced/removed element, if any, so the audio thread can hand it to the
/// cleaner instead of dropping it. An out-of-range `replace` returns the
/// replacement element itself, leaving the list unchanged.
pub struct ListMutation<T> {
    index: Option<usize>,
    element: Option<T>,
    remove: bool,
}
impl<T> ListMutation<T> {
    /// Appends `element`.
    pub fn push(element: T) -> Self {
        Self {
            index: None,
            element: Some(element),
            remove: false,
        }
    }

    /// Inserts `element` before `index`, clamped to the list length.
    pub fn insert(index: usize, element: T) -> Self {
        Self {
            index: Some(index),
            element: Some(element),
            remove: false,
        }
    }

    /// Replaces the element at `index`.
    pub fn replace(index: usize, element: T) -> Self {
        Self {
            index: Some(index),
            element: Some(element),
            remove: true,
        }
    }

    /// Removes the element at `index`.
    pub fn remove(index: usize) -> Self {
        Self {
            index: Some(index),
            element: None,
            remove: true,
        }
    }

    pub fn mutate(self, list: &mut Vec<T>) -> Option<T> {
        match (self.index, self.element) {
            (None, Some(element)) => {
                list.push(element);
                None
            }
            (Some(index), Some(element)) if self.remove => match list.get_mut(index) {
                Some(slot) => Some(std::mem::replace(slot, element)),
                None => Some(element),
            },
            (Some(index), Some(element)) => {
                list.insert(index.min(list.len()), element);
                None
            }
            (Some(index), None) if self.remove => {
                if index < list.len() {
                    Some(list.remove(index))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// Partial update to an [`AudioStream`].
///
/// Fields set to `Some` are applied; `None` leaves the current value alone.
/// Applying a non-`Silence` mutation to a different node variant is a no-op.
/// `Silence` replaces the node with [`AudioStream::Silence`].
pub enum StreamMutation {
    Silence,

    Sine {
        freq: Option<f32>,
        gain: Option<f32>,
        init_phase: Option<f64>,
        curr_phase: Option<f64>,
    },

    ClipBox {
        stream: Option<RegisteredStream>,
        start_time: Option<f64>,
        end_time: Option<f64>,
        offset_time: Option<f64>,
        current_sample: Option<u64>,
    },

    Offset {
        stream: Option<RegisteredStream>,
        offset_time: Option<f64>,
        current_sample: Option<u64>,
    },

    Track {
        clips: ListMutation<TrackClip>,
        current_stream: Option<usize>,
        samples_left: Option<u64>,
        playing: Option<bool>,
    },

    Sum {
        streams: ListMutation<RegisteredStream>,
    },

    LayeredEffect {
        stream: Option<RegisteredStream>,
        effects: ListMutation<StreamEffect>,
    },
}

impl StreamMutation {
    /// Applies the mutation in place and returns any replaced value that must
    /// be dropped off the audio thread.
    pub(crate) fn apply(self, audio_stream: &mut AudioStream) -> Option<Garbage> {
        match (audio_stream, self) {
            (target, StreamMutation::Silence) => {
                let previous = std::mem::replace(target, AudioStream::Silence);
                Some(Garbage::Stream(previous))
            }
            (
                AudioStream::Sine {
                    freq,
                    gain,
                    init_phase,
                    curr_phase,
                },
                StreamMutation::Sine {
                    freq: new_freq,
                    gain: new_gain,
                    init_phase: new_init_phase,
                    curr_phase: new_curr_phase,
                },
            ) => {
                if let Some(value) = new_freq {
                    *freq = value;
                }
                if let Some(value) = new_gain {
                    *gain = value;
                }
                if let Some(value) = new_init_phase {
                    *init_phase = value;
                }
                if let Some(value) = new_curr_phase {
                    *curr_phase = value;
                }
                None
            }
            (
                AudioStream::ClipBox {
                    stream,
                    start_time,
                    end_time,
                    offset_time,
                    current_sample,
                },
                StreamMutation::ClipBox {
                    stream: new_stream,
                    start_time: new_start_time,
                    end_time: new_end_time,
                    offset_time: new_offset_time,
                    current_sample: new_current_sample,
                },
            ) => {
                if let Some(value) = new_stream {
                    *stream = value;
                }
                if let Some(value) = new_start_time {
                    *start_time = value;
                }
                if let Some(value) = new_end_time {
                    *end_time = value;
                }
                if let Some(value) = new_offset_time {
                    *offset_time = value;
                }
                if let Some(value) = new_current_sample {
                    *current_sample = value;
                }
                None
            }
            (
                AudioStream::Offset {
                    stream,
                    offset_time,
                    current_sample,
                },
                StreamMutation::Offset {
                    stream: new_stream,
                    offset_time: new_offset_time,
                    current_sample: new_current_sample,
                },
            ) => {
                if let Some(value) = new_stream {
                    *stream = value;
                }
                if let Some(value) = new_offset_time {
                    *offset_time = value;
                }
                if let Some(value) = new_current_sample {
                    *current_sample = value;
                }
                None
            }
            (
                AudioStream::Track {
                    clips,
                    current_stream,
                    samples_left,
                    playing,
                },
                StreamMutation::Track {
                    clips: mutation,
                    current_stream: new_current_stream,
                    samples_left: new_samples_left,
                    playing: new_playing,
                },
            ) => {
                let _ = mutation.mutate(clips);
                if let Some(value) = new_current_stream {
                    *current_stream = value;
                }
                if let Some(value) = new_samples_left {
                    *samples_left = value;
                }
                if let Some(value) = new_playing {
                    *playing = value;
                }
                None
            }
            (AudioStream::Sum { streams }, StreamMutation::Sum { streams: mutation }) => {
                let _ = mutation.mutate(streams);
                None
            }
            (
                AudioStream::LayeredEffect { stream, effects },
                StreamMutation::LayeredEffect {
                    stream: new_stream,
                    effects: mutation,
                },
            ) => {
                if let Some(value) = new_stream {
                    *stream = value;
                }
                mutation.mutate(effects).map(Garbage::Effect)
            }
            _ => None,
        }
    }
}

/// A point on the playback timeline, stored both as a sample index and seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioPosition(u64, f64);

impl AudioPosition {
    pub fn sample(self) -> u64 {
        self.0
    }

    pub fn time(self) -> f64 {
        self.1
    }
}

enum TrackSeekTarget {
    Playing {
        index: usize,
        samples_left: u64,
        child_position: AudioPosition,
    },
    Gap {
        next_stream: usize,
        finished_stream: usize,
        samples_left: u64,
        child_position: AudioPosition,
    },
    Stopped,
}

impl RenderGraph {
    pub fn time_to_audio_position(&self, time: f64) -> AudioPosition {
        AudioPosition(
            (time * f64::from(self.playback_constants.sample_rate)) as u64,
            time,
        )
    }

    pub fn sample_to_audio_position(&self, sample: u64) -> AudioPosition {
        AudioPosition(sample, (sample as f64) * self.inv_sample_rate)
    }

    fn time_to_sample(&self, time: f64) -> u64 {
        self.time_to_audio_position(time).sample()
    }

    fn track_start_next(
        &mut self,
        clips: &[TrackClip],
        current_stream: &mut usize,
        samples_left: &mut u64,
        playing: &mut bool,
        depth: usize,
    ) {
        *playing = false;

        loop {
            let Some(clip) = clips.get(*current_stream).copied() else {
                *current_stream = clips.len();
                *samples_left = 0;
                return;
            };

            let play_samples = self.time_to_sample(clip.length.max(0.0));
            if play_samples > 0 {
                let offset = self.time_to_audio_position(clip.offset_time.max(0.0));
                self.audio_stream_seek(offset, &clip.stream, depth);
                *playing = true;
                *samples_left = play_samples;
                return;
            }

            // A zero-length clip starts its gap immediately.
            *current_stream += 1;
            let gap_samples = self.time_to_sample(clip.gap.max(0.0));
            if gap_samples > 0 {
                *samples_left = gap_samples;
                return;
            }
        }
    }

    /// Recursively renders `stream` into `frame` using `scratch` per depth.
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
                offset_time,
                current_sample,
            } => {
                let start_sample = self.time_to_sample(*start_time);
                let end_sample = self.time_to_sample(*end_time);
                if *current_sample >= start_sample && *current_sample < end_sample {
                    if *current_sample == start_sample {
                        let offset = self.time_to_audio_position(offset_time.max(0.0));
                        self.audio_stream_seek(offset, inner_stream, depth + 1);
                    }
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
            AudioStream::Track {
                clips,
                current_stream,
                samples_left,
                playing,
            } => {
                if *samples_left == 0 {
                    self.track_start_next(clips, current_stream, samples_left, playing, depth + 1);
                }

                if *playing && *samples_left > 0 {
                    if let Some(clip) = clips.get(*current_stream) {
                        let child = clip.stream;
                        self.audio_stream_forward(&child, frame, scratch, depth + 1);
                    } else {
                        frame.fill(0.0);
                        *current_stream = clips.len();
                        *samples_left = 0;
                        *playing = false;
                    }
                } else {
                    frame.fill(0.0);
                }

                if *samples_left > 0 {
                    *samples_left -= 1;
                    if *samples_left == 0 && *playing {
                        let finished = *current_stream;
                        *playing = false;
                        *current_stream = (*current_stream + 1).min(clips.len());
                        let gap = clips
                            .get(finished)
                            .map(|clip| clip.gap.max(0.0))
                            .unwrap_or(0.0);
                        *samples_left = self.time_to_sample(gap);
                    }
                }
            }
        }

        let returned = self.return_audio_stream(stream, audio_stream);
        debug_assert!(returned, "stream handle became invalid while rendering");
    }

    fn audio_stream_seek(
        &mut self,
        position: AudioPosition,
        stream: &RegisteredStream,
        depth: usize,
    ) {
        if depth > self.playback_parameters.max_recursion_depth {
            return;
        }

        let Some(mut audio_stream) = self.take_audio_stream(stream) else {
            return;
        };

        match &mut audio_stream {
            AudioStream::Silence => {}
            AudioStream::Sine {
                freq,
                init_phase,
                curr_phase,
                ..
            } => {
                *curr_phase = *init_phase + f64::from(*freq) * TAU * position.time();
            }
            AudioStream::ClipBox {
                stream: inner_stream,
                start_time,
                end_time,
                offset_time,
                current_sample,
            } => {
                let start_sample = self.time_to_sample(*start_time);
                let end_sample = self.time_to_sample(*end_time);
                let offset_sample = self.time_to_sample(*offset_time);
                let offset_time = offset_time.max(0.0);
                *current_sample = position.sample();

                let child_position = if start_sample >= end_sample {
                    // An empty window never renders the child.
                    AudioPosition(offset_sample, offset_time)
                } else if position.sample() < start_sample {
                    // The child is positioned at the clip's start point.
                    AudioPosition(offset_sample, offset_time)
                } else if position.sample() >= end_sample {
                    // The child froze at the end of the window.
                    let duration_samples = end_sample - start_sample;
                    let start = start_time.max(0.0);
                    let duration_time = (*end_time - start).max(0.0);
                    AudioPosition(
                        offset_sample.saturating_add(duration_samples),
                        offset_time + duration_time,
                    )
                } else {
                    // The child has rendered since the start of the window.
                    let elapsed_samples = position.sample() - start_sample;
                    let elapsed_time = (position.time() - start_time.max(0.0)).max(0.0);
                    AudioPosition(
                        offset_sample.saturating_add(elapsed_samples),
                        offset_time + elapsed_time,
                    )
                };
                self.audio_stream_seek(child_position, inner_stream, depth + 1);
            }
            AudioStream::Offset {
                stream: inner_stream,
                offset_time,
                current_sample,
            } => {
                let delay = self.time_to_sample(*offset_time);
                *current_sample = position.sample();

                let child_position = if position.sample() < delay {
                    // The child has not started yet.
                    self.sample_to_audio_position(0)
                } else {
                    let elapsed_samples = position.sample() - delay;
                    let elapsed_time = (position.time() - offset_time.max(0.0)).max(0.0);
                    AudioPosition(elapsed_samples, elapsed_time)
                };
                self.audio_stream_seek(child_position, inner_stream, depth + 1);
            }
            AudioStream::Sum { streams } => {
                for child in streams.iter() {
                    self.audio_stream_seek(position, child, depth + 1);
                }
            }
            AudioStream::LayeredEffect {
                stream: inner_stream,
                effects: _,
            } => {
                // Effect state is opaque and cannot be rewound; only the child
                // graph timeline is repositioned.
                self.audio_stream_seek(position, inner_stream, depth + 1);
            }
            AudioStream::Track {
                clips,
                current_stream,
                samples_left,
                playing,
            } => {
                self.audio_stream_track_seek(
                    position,
                    clips,
                    current_stream,
                    samples_left,
                    playing,
                    depth + 1,
                );
            }
        }

        let returned = self.return_audio_stream(stream, audio_stream);
        debug_assert!(returned, "stream handle became invalid while seeking");
    }

    fn audio_stream_track_seek(
        &mut self,
        position: AudioPosition,
        clips: &[TrackClip],
        current_stream: &mut usize,
        samples_left: &mut u64,
        playing: &mut bool,
        depth: usize,
    ) {
        let position_sample = position.sample();
        let mut cursor_sample = 0u64;
        let mut cursor_time = 0.0_f64;
        let mut target = TrackSeekTarget::Stopped;

        for (index, clip) in clips.iter().enumerate() {
            let play_time = clip.length.max(0.0);
            let gap_time = clip.gap.max(0.0);
            let play_samples = self.time_to_sample(play_time);
            let gap_samples = self.time_to_sample(gap_time);
            let play_end_sample = cursor_sample.saturating_add(play_samples);
            let gap_end_sample = play_end_sample.saturating_add(gap_samples);
            let play_end_time = cursor_time + play_time;
            let gap_end_time = play_end_time + gap_time;

            let offset_time = clip.offset_time.max(0.0);
            let offset_sample = self.time_to_sample(offset_time);

            if position_sample >= cursor_sample && position_sample < play_end_sample {
                let elapsed_samples = position_sample - cursor_sample;
                let elapsed_time = (position.time() - cursor_time).clamp(0.0, play_time);
                target = TrackSeekTarget::Playing {
                    index,
                    samples_left: play_end_sample - position_sample,
                    child_position: AudioPosition(
                        offset_sample.saturating_add(elapsed_samples),
                        offset_time + elapsed_time,
                    ),
                };
                break;
            }

            if position_sample >= play_end_sample && position_sample < gap_end_sample {
                target = TrackSeekTarget::Gap {
                    next_stream: index + 1,
                    finished_stream: index,
                    samples_left: gap_end_sample - position_sample,
                    child_position: AudioPosition(
                        offset_sample.saturating_add(play_samples),
                        offset_time + play_time,
                    ),
                };
                break;
            }

            cursor_sample = gap_end_sample;
            cursor_time = gap_end_time;
        }

        // Reset every child to its clip offset first so the active child wins
        // even when multiple clips reference the same stream.
        for clip in clips {
            let offset = self.time_to_audio_position(clip.offset_time.max(0.0));
            self.audio_stream_seek(offset, &clip.stream, depth);
        }

        match target {
            TrackSeekTarget::Playing {
                index,
                samples_left: rem,
                child_position,
            } => {
                *current_stream = index;
                *samples_left = rem;
                *playing = true;
                self.audio_stream_seek(child_position, &clips[index].stream, depth);
            }
            TrackSeekTarget::Gap {
                next_stream,
                finished_stream,
                samples_left: rem,
                child_position,
            } => {
                *current_stream = next_stream;
                *samples_left = rem;
                *playing = false;
                self.audio_stream_seek(child_position, &clips[finished_stream].stream, depth);
            }
            TrackSeekTarget::Stopped => {
                *current_stream = clips.len();
                *samples_left = 0;
                *playing = false;
            }
        }
    }

    /// Moves the playback source and its children to `time` seconds.
    pub fn seek(&mut self, time: f64) {
        let Some(source) = self.playback_source else {
            return;
        };
        let position = self.time_to_audio_position(time.max(0.0));
        self.audio_stream_seek(position, &source, 0);
    }

    /// Renders one frame from the playback source.
    pub fn forward(&mut self, frame: &mut [f32], scratch: &mut [Vec<f32>]) {
        let Some(source) = self.playback_source else {
            frame.fill(0.0);
            return;
        };
        self.audio_stream_forward(&source, frame, scratch, 0);
    }
}
