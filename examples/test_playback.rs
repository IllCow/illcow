use std::time::Duration;

use illcow::{AudioStream, Engine, PlaybackParameters};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = Engine::new();

    let sine = engine.add_stream(AudioStream::Sine {
        freq: 440.0,
        gain: 0.25,
        init_phase: 0.0,
        curr_phase: 0.0,
    });

    let sine2 = engine.add_stream(AudioStream::Sine {
        freq: 261.63,
        gain: 0.25,
        init_phase: 0.5,
        curr_phase: 0.5,
    });

    let sum = engine.add_stream(AudioStream::Sum { streams: vec![sine, sine2] });
    engine.set_playback_source(sum);
    engine.start_playback(PlaybackParameters {
        max_recursion_depth: 64,
    })?;

    std::thread::sleep(Duration::from_secs(10));
    engine.stop_playback()?;

    Ok(())
}
