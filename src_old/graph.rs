use std::f32::consts::TAU;

use crate::source::{AudioStream, RegisteredStream};

pub(crate) struct StreamSlot {
    pub(crate) stream: Option<AudioStream>,
    pub(crate) generation: u64,
}

pub(crate) struct AudioGraph {
    pub(crate) registered_streams: Vec<StreamSlot>,
    pub(crate) free_ids: Vec<usize>,
    pub(crate) playback_source: Option<RegisteredStream>,
    pub(crate) max_recursion_depth: usize,
}

impl AudioGraph {
    pub(crate) fn free_stream_deep(&mut self, stream: RegisteredStream) {
        if let Some(slot) = self.registered_streams.get_mut(stream.0) {
            if let Some(removed) = slot.stream.take() {
                self.free_ids.push(stream.0);

                match &removed {
                    AudioStream::ClipBox { stream: child, .. } => {
                        self.free_stream_deep(*child);
                    }
                    AudioStream::Offset { stream: child, .. } => {
                        self.free_stream_deep(*child);
                    }
                    AudioStream::Sum { streams } => {
                        let children = streams.clone();
                        for child in children {
                            self.free_stream_deep(child);
                        }
                    }
                    AudioStream::Silence | AudioStream::Sine { .. } => {}
                }
            }
        }
    }

    fn forward_stream(
        &mut self,
        id: RegisteredStream,
        time: f64,
        sample_rate: f32,
        out: &mut [f32],
        scratch: &mut [Vec<f32>],
        depth: usize,
    ) {
        if depth >= self.max_recursion_depth || scratch.is_empty() {
            out.fill(0.0);
            return;
        }

        let Some(slot) = self.registered_streams.get_mut(id.0) else {
            out.fill(0.0);
            return;
        };
        let Some(stream) = slot.stream.as_mut() else {
            out.fill(0.0);
            return;
        };

        enum Action {
            Done,
            ForwardOne {
                child: RegisteredStream,
                time: f64,
            },
            ForwardSum {
                count: usize,
            },
        }

        let action = match stream {
            AudioStream::Silence => {
                out.fill(0.0);
                Action::Done
            }
            AudioStream::Sine { freq, gain, phase } => {
                let sample = *gain * phase.sin();
                let step = TAU * *freq / sample_rate;
                *phase = (*phase + step) % TAU;
                out.fill(sample);
                Action::Done
            }
            AudioStream::ClipBox {
                stream,
                start_time,
                end_time,
                offset_time,
            } => {
                if time > *start_time && time < *end_time {
                    Action::ForwardOne {
                        child: *stream,
                        time: time - *start_time + *offset_time,
                    }
                } else {
                    out.fill(0.0);
                    Action::Done
                }
            }
            AudioStream::Offset {
                stream,
                offset_time,
            } => Action::ForwardOne {
                child: *stream,
                time: time + *offset_time,
            },
            AudioStream::Sum { streams } => Action::ForwardSum {
                count: streams.len(),
            },
        };

        match action {
            Action::Done => {}
            Action::ForwardOne { child, time } => {
                self.forward_stream(child, time, sample_rate, out, scratch, depth + 1);
            }
            Action::ForwardSum { count } => {
                out.fill(0.0);
                for i in 0..count {
                    let Some(slot) =
                        self.registered_streams.get(id.0)
                    else {
                        break;
                    };
                    let Some(AudioStream::Sum {ref streams }) = slot.stream else {
                        break;
                    };
                    let child = streams[i];

                    let Some((child_out, deeper)) = scratch.split_first_mut() else {
                        continue;
                    };

                    child_out.resize(out.len(), 0.0);
                    child_out.fill(0.0);

                    self.forward_stream(child, time, sample_rate, child_out, deeper, depth + 1);

                    for (dst, src) in out.iter_mut().zip(child_out.iter()) {
                        *dst += *src;
                    }
                }
            }
        }
    }

    pub(crate) fn forward(
        &mut self,
        source: RegisteredStream,
        time: f64,
        sample_rate: f32,
        out: &mut [f32],
        scratch: &mut [Vec<f32>],
    ) {
        for slot in scratch.iter_mut() {
            slot.resize(out.len(), 0.0);
            slot.fill(0.0);
        }
        self.forward_stream(source, time, sample_rate, out, scratch, 0);
    }
}
