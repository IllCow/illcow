/*
Starts and owns the playback backend: the audio thread, the graph controller, and the cleaner thread
*/
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;

use crate::graph_handler::{GraphController, GraphReceiver, create_graph};

// Audio settings shared by the threads after the output device has been opened
#[derive(Clone, Debug)]
struct PlaybackConstants {
    sample_rate: u32,
    channels: usize
}

// Keeps everything playback-related alive for as long as the engine is running
struct ThreadsHolder {
    controller: GraphController,
    audio_thread: Stream,
    cleaner_thread: JoinHandle<()>,
    constants: PlaybackConstants
}

// The main entry point the user talks to for starting playback
pub struct Engine {
    thread_holder: Option<ThreadsHolder>
}

impl Engine {
    // opens the output device, starts the audio thread and cleaner thread, and stores their handles
    pub fn start_playback(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let (controller, receiver, cleaner_thread) = create_graph();
        let(audio_thread, constants) = start_audio_thread(receiver)?;
        let holder = ThreadsHolder {controller, audio_thread, cleaner_thread, constants};
        self.thread_holder = Some(holder);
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

    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                receiver.update();
                for frame in data.chunks_mut(channels) {
                    //proccess frame here
                }
            },
            |err| eprintln!("audio stream error: {err}"),
            None,
        )?,
        format => return Err(format!("unsupported sample format: {format:?}").into()),
    };

    stream.play()?;
    Ok((stream, PlaybackConstants { sample_rate, channels }))
}
