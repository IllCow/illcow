use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::f32::consts::TAU;
#[derive(Clone, Debug)]
pub struct RegisteredStreamId(pub usize);

#[derive(Clone, Debug)]
pub enum AudioStream {
    Silence,
    Sine {
        freq: f32,
        gain: f32,
        phase: f32
    },
    ClipBox {
        stream: RegisteredStreamId,
        start_time: f32,
        end_time:f32
    },
    Sum {
        streams: Vec<RegisteredStreamId>
    }
}

pub struct Engine {
    registered_streams: Vec<Option<AudioStream>>,
    playback_source: Option<RegisteredStreamId>,
    free_ids: Vec<usize>
}

impl Engine {
    pub fn new() -> Self {
        Self{registered_streams: Vec::new(), playback_source: None, free_ids: Vec::new()}
    }

    pub fn register_stream(&mut self, stream: AudioStream) -> RegisteredStreamId {
        if let Some(id) = self.free_ids.pop() {
            self.registered_streams[id] = Some(stream);
            RegisteredStreamId(id)
        } else {
            let id = self.registered_streams.len();
            self.registered_streams.push(Some(stream));
            RegisteredStreamId(id)
        }
    }

    pub fn free_stream(&mut self, stream: RegisteredStreamId) -> Option<AudioStream>{
        let slot = self.registered_streams.get_mut(stream.0)?;
        let removed = slot.take()?;
        self.free_ids.push(stream.0);
        Some(removed)
    }

    pub fn set_playback_source(&mut self, source: &RegisteredStreamId) -> Option<RegisteredStreamId> {
        let current = self.playback_source.take();
        self.playback_source = Some(source.clone());
        current
    }

    pub fn clear_playback_source(&mut self) -> Option<RegisteredStreamId> {
        self.playback_source.take()
    }

    pub fn start_playback(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.playback_source.is_none() {return  Err("Playback source not set".into())}
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or("no default output device")?;

        let supported = device.default_output_config()?;
        let config: cpal::StreamConfig = supported.config();
        let sample_rate = config.sample_rate as f32;
        let channels = config.channels as usize;

        let mut phase = 0.0_f32;
        let freq = 440.0_f32;

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    let phase_step = TAU * freq / sample_rate;
                    for frame in data.chunks_mut(channels) {
                        let sample = phase.sin() * 0.15;
                        phase = (phase + phase_step) % TAU;
                        for out in frame {
                            *out = sample;
                        }
                    }
                },
                |err| eprintln!("audio stream error: {err}"),
                None,
            )?,
            format => return Err(format!("unsupported sample format: {format:?}").into()),
        };

        stream.play()?;

        std::thread::sleep(std::time::Duration::from_secs(100));
        Ok(())
    }

}


#[cfg(test)]
mod tests {
    use super::*;
}
