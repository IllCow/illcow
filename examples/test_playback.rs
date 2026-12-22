//! Engine stress test.
//!
//! Builds a deep, effect-heavy graph and then hammers the live control path
//! (stream churn, slot reuse, stale references, playback-source swaps, command
//! queue overflow, and repeated stop/start cycles) while audio is playing.
//!
//! Usage:
//!   cargo run --example test_playback -- [seconds_per_cycle] [voices] [nesting_depth]
//!
//! Defaults: 6 seconds per cycle, 32 voices, nesting depth 192. The test runs
//! three start/stop cycles.

use std::collections::VecDeque;
use std::error::Error;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use illcow::{
    AudioStream, Engine, PlaybackConstants, PlaybackParameters, RegisteredStream, StreamEffect,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const MAX_RECURSION_DEPTH: usize = 256;
const CYCLES: usize = 3;
const DEFAULT_SECONDS_PER_CYCLE: f64 = 6.0;
// Debug builds can't keep a huge graph real-time, so default lighter there.
// Pass explicit args or build with --release for the full stress defaults.
const DEFAULT_VOICES: usize = if cfg!(debug_assertions) { 12 } else { 32 };
const DEFAULT_NESTING_DEPTH: usize = if cfg!(debug_assertions) { 64 } else { 192 };
/// Number of live churn streams kept registered at once.
const CHURN_WINDOW: usize = 64;
/// Deliberately larger than the engine's 1024-entry command queue.
const BURST_SIZE: usize = 1100;

struct Config {
    seconds_per_cycle: f64,
    voices: usize,
    nesting_depth: usize,
}

impl Config {
    fn from_args() -> Result<Self> {
        let mut config = Config {
            seconds_per_cycle: DEFAULT_SECONDS_PER_CYCLE,
            voices: DEFAULT_VOICES,
            nesting_depth: DEFAULT_NESTING_DEPTH,
        };

        let mut args = std::env::args().skip(1);
        if let Some(arg) = args.next() {
            config.seconds_per_cycle = arg.parse()?;
        }
        if let Some(arg) = args.next() {
            config.voices = arg.parse()?;
        }
        if let Some(arg) = args.next() {
            config.nesting_depth = arg.parse()?;
        }
        if args.next().is_some() {
            return Err(
                "usage: cargo run --example test_playback -- [seconds_per_cycle] [voices] [nesting_depth]"
                    .into(),
            );
        }

        if !config.seconds_per_cycle.is_finite() || config.seconds_per_cycle <= 0.0 {
            return Err("seconds_per_cycle must be a positive number".into());
        }
        if config.voices == 0 {
            return Err("voices must be at least 1".into());
        }
        if config.nesting_depth > MAX_RECURSION_DEPTH - 16 {
            return Err(format!(
                "nesting_depth must be <= {} (engine max recursion depth is {MAX_RECURSION_DEPTH})",
                MAX_RECURSION_DEPTH - 16
            )
            .into());
        }

        Ok(config)
    }
}

#[derive(Default)]
struct Stats {
    live_iterations: u64,
    retries: u64,
    source_swaps: u64,
    churn_created: u64,
    churn_removed: u64,
    burst_accepted: u64,
    burst_rejected: u64,
}

struct Roots {
    main: RegisteredStream,
    alternate: RegisteredStream,
}

fn is_queue_full(err: &dyn Error) -> bool {
    err.to_string().contains("queue is full")
}

fn retry_add<F>(engine: &mut Engine, mut make: F, stats: &mut Stats) -> Result<RegisteredStream>
where
    F: FnMut() -> AudioStream,
{
    loop {
        match engine.add_stream(make()) {
            Ok(handle) => return Ok(handle),
            Err(err) if is_queue_full(err.as_ref()) => {
                stats.retries += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
}

fn retry_remove(engine: &mut Engine, handle: RegisteredStream, stats: &mut Stats) -> Result<()> {
    loop {
        match engine.remove_stream(handle) {
            Ok(()) => return Ok(()),
            Err(err) if is_queue_full(err.as_ref()) => {
                stats.retries += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
}

fn retry_set_source(
    engine: &mut Engine,
    source: RegisteredStream,
    stats: &mut Stats,
) -> Result<()> {
    loop {
        match engine.set_playback_source(source) {
            Ok(_) => {
                stats.source_swaps += 1;
                return Ok(());
            }
            Err(err) if is_queue_full(err.as_ref()) => {
                stats.retries += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
}

fn clamp_effect(frame: &mut [f32], _constants: &PlaybackConstants) {
    for sample in frame.iter_mut() {
        *sample = sample.clamp(-0.6, 0.6);
    }
}

fn tremolo_effect(frame: &mut [f32], state: &mut [f32; 8], constants: &PlaybackConstants) {
    if constants.sample_rate == 0 {
        return;
    }
    let phase = &mut state[0];
    let step = TAU * 6.0 / constants.sample_rate as f32;
    let gain = 0.55 + 0.45 * phase.sin();
    for sample in frame.iter_mut() {
        *sample *= gain;
    }
    *phase = (*phase + step) % TAU;
}

fn drive_effect(gain: f32, drive: f32) -> StreamEffect {
    StreamEffect::BoxedEffect {
        process: Box::new(move |frame, _constants| {
            for sample in frame.iter_mut() {
                *sample = (*sample * gain * drive).tanh() / drive;
            }
        }),
    }
}

fn build_graph(engine: &mut Engine, config: &Config) -> Result<Roots> {
    // Stacked major-ish intervals across four octaves, so the mix is tonal
    // rather than a chromatic cluster that sounds like noise.
    const SCALE: [f32; 8] = [0.0, 2.0, 4.0, 7.0, 9.0, 12.0, 16.0, 19.0];
    let mut voices = Vec::with_capacity(config.voices);
    let gain = 1.8 / config.voices as f32;
    for i in 0..config.voices {
        let octave = ((i / SCALE.len()) % 4) as f32 * 12.0;
        let semitone = SCALE[i % SCALE.len()] + octave;
        let freq = 55.0 * 2.0_f32.powf(semitone / 12.0);
        let phase = i as f64 * 0.173;
        voices.push(engine.add_stream(AudioStream::Sine {
            freq,
            gain,
            init_phase: phase,
            curr_phase: phase,
        })?);
    }

    let voice_mix = engine.add_stream(AudioStream::Sum { streams: voices })?;
    let processed = engine.add_stream(AudioStream::LayeredEffect {
        stream: voice_mix,
        effects: vec![
            StreamEffect::InlineEffect {
                state: [0.0; 8],
                process: tremolo_effect,
            },
            drive_effect(0.8, 1.2),
            StreamEffect::StatelessEffect {
                process: clamp_effect,
            },
        ],
    })?;
    let delayed = engine.add_stream(AudioStream::Offset {
        stream: processed,
        offset_time: 0.05,
        current_sample: 0,
    })?;
    let mut chain = engine.add_stream(AudioStream::ClipBox {
        stream: delayed,
        start_time: 0.0,
        end_time: 1.0e9,
        offset_time: 0.0,
        current_sample: 0,
    })?;
    for _ in 0..config.nesting_depth {
        chain = engine.add_stream(AudioStream::Sum {
            streams: vec![chain],
        })?;
    }
    let main = chain;

    // The alternate root mixes in a child that is removed immediately, so
    // swapping to it exercises stale-handle handling and slot reuse. It has no
    // extra effects, so swapping between it and `main` is seamless.
    let doomed = engine.add_stream(AudioStream::Sine {
        freq: 880.0,
        gain: 0.1,
        init_phase: 0.0,
        curr_phase: 0.0,
    })?;
    let alternate = engine.add_stream(AudioStream::Sum {
        streams: vec![main, doomed],
    })?;
    engine.remove_stream(doomed)?;

    Ok(Roots { main, alternate })
}

fn run_live_stress(
    engine: &mut Engine,
    roots: &Roots,
    config: &Config,
    stats: &mut Stats,
) -> Result<()> {
    const SWAP_INTERVAL: Duration = Duration::from_millis(250);
    const GUEST_INTERVAL: Duration = Duration::from_secs(2);
    const GUEST_HOLD: Duration = Duration::from_millis(120);

    let cycle_start = Instant::now();
    let mut last_report = Instant::now();
    let mut last_swap = Instant::now();
    let mut last_guest = Instant::now();
    let mut swap_alternate = false;
    let mut churn: VecDeque<(RegisteredStream, RegisteredStream)> = VecDeque::new();
    let mut iteration = 0u64;

    while cycle_start.elapsed() < Duration::from_secs_f64(config.seconds_per_cycle) {
        iteration += 1;
        stats.live_iterations += 1;

        let seed = iteration;
        let freq = 180.0 + ((seed * 37) % 600) as f32;
        let phase = (seed % 100) as f64 / 100.0;
        let child = retry_add(
            engine,
            move || AudioStream::Sine {
                freq,
                gain: 0.25,
                init_phase: phase,
                curr_phase: phase,
            },
            stats,
        )?;
        let drive = 1.2 + (seed % 5) as f32 * 0.4;
        let effect = retry_add(
            engine,
            move || AudioStream::LayeredEffect {
                stream: child,
                effects: vec![drive_effect(1.0, drive)],
            },
            stats,
        )?;
        stats.churn_created += 2;
        churn.push_back((child, effect));

        if churn.len() > CHURN_WINDOW
            && let Some((old_child, old_effect)) = churn.pop_front()
        {
            retry_remove(engine, old_effect, stats)?;
            retry_remove(engine, old_child, stats)?;
            stats.churn_removed += 2;
        }

        let current_source = if swap_alternate {
            roots.alternate
        } else {
            roots.main
        };

        // Swap at control rate so the output stays continuous and audible.
        if last_swap.elapsed() >= SWAP_INTERVAL {
            swap_alternate = !swap_alternate;
            let source = if swap_alternate {
                roots.alternate
            } else {
                roots.main
            };
            retry_set_source(engine, source, stats)?;
            last_swap = Instant::now();
        }

        // Briefly route playback through a churn stream, then back to the main
        // graph. This exercises swapping to a stream that is later removed.
        if last_guest.elapsed() >= GUEST_INTERVAL {
            retry_set_source(engine, effect, stats)?;
            std::thread::sleep(GUEST_HOLD);
            retry_set_source(engine, current_source, stats)?;
            last_guest = Instant::now();
        }

        // Control-rate pacing: still thousands of graph mutations per second
        // without starving the audio thread.
        std::thread::sleep(Duration::from_millis(1));

        if last_report.elapsed() >= Duration::from_secs(1) {
            println!(
                "  t={:5.1}s  iter={:6}  retries={:5}  churn_live={:2}",
                cycle_start.elapsed().as_secs_f64(),
                iteration,
                stats.retries,
                churn.len()
            );
            last_report = Instant::now();
        }
    }

    retry_set_source(engine, roots.main, stats)?;
    while let Some((child, effect)) = churn.pop_front() {
        retry_remove(engine, effect, stats)?;
        retry_remove(engine, child, stats)?;
        stats.churn_removed += 2;
    }
    Ok(())
}

fn run_command_burst(engine: &mut Engine, stats: &mut Stats) -> Result<()> {
    let mut accepted = Vec::with_capacity(BURST_SIZE);
    for _ in 0..BURST_SIZE {
        match engine.add_stream(AudioStream::Silence) {
            Ok(handle) => accepted.push(handle),
            Err(err) if is_queue_full(err.as_ref()) => stats.burst_rejected += 1,
            Err(err) => return Err(err),
        }
    }
    stats.burst_accepted += accepted.len() as u64;

    for handle in accepted {
        retry_remove(engine, handle, stats)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let config = Config::from_args()?;
    println!(
        "illcow engine stress test: {CYCLES} cycle(s) x {:.1}s, {} voices, nesting depth {}",
        config.seconds_per_cycle, config.voices, config.nesting_depth
    );
    println!("the short beep every 2s is intentional (guest-stream source swap)");
    if cfg!(debug_assertions) {
        println!(
            "note: debug build (reduced defaults); use `cargo run --release --example test_playback` for full defaults"
        );
    }

    let mut engine = Engine::new();
    let roots = build_graph(&mut engine, &config)?;
    let mut stats = Stats::default();
    let overall = Instant::now();

    for cycle in 1..=CYCLES {
        println!("cycle {cycle}/{CYCLES}: starting playback");
        engine.set_playback_source(roots.main)?;
        engine.start_playback(PlaybackParameters {
            max_recursion_depth: MAX_RECURSION_DEPTH,
        })?;
        if !engine.is_playing() {
            return Err("engine reported not playing after start".into());
        }

        run_live_stress(&mut engine, &roots, &config, &mut stats)?;
        run_command_burst(&mut engine, &mut stats)?;

        let stop_start = Instant::now();
        engine.stop_playback()?;
        let stop_ms = stop_start.elapsed().as_secs_f64() * 1000.0;
        if engine.is_playing() {
            return Err("engine reported playing after stop".into());
        }
        println!("cycle {cycle}: stopped in {stop_ms:.2} ms");
    }

    println!(
        "stress test complete in {:.2}s",
        overall.elapsed().as_secs_f64()
    );
    println!(
        "  live iterations: {}  source swaps: {}  queue-full retries: {}",
        stats.live_iterations, stats.source_swaps, stats.retries
    );
    println!(
        "  churn streams: {} created / {} removed",
        stats.churn_created, stats.churn_removed
    );
    println!(
        "  burst commands: {} accepted / {} rejected (queue full)",
        stats.burst_accepted, stats.burst_rejected
    );

    Ok(())
}