use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::f32::consts::TAU;
fn play() -> Result<(), Box<dyn std::error::Error>> {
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

    std::thread::sleep(std::time::Duration::from_secs(3));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_playback() {
        play();
    }
}
