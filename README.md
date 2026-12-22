# illcow

A WIP audio engine supporting both discrete audio (like a standard `.wav` or
`.mp3`) and continuous audio that is mathematically defined and has no built-in
sample rate.

## Quick start

```rust
use std::time::Duration;
use illcow::{AudioStream, Engine, PlaybackParameters};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = Engine::new();

    let sine = engine.add_stream(AudioStream::Sine {
        freq: 440.0,
        gain: 0.25,
        init_phase: 0.0,
        curr_phase: 0.0,
    })?;

    engine.set_playback_source(sine)?;
    engine.start_playback(PlaybackParameters { max_recursion_depth: 64 })?;

    std::thread::sleep(Duration::from_secs(3));
    engine.stop_playback()?;

    Ok(())
}
```

Run the engine stress test (deep graph, live stream churn, source swaps, queue
overflow, and repeated stop/start cycles) with:

```sh
cargo run --release --example test_playback
# or configure: seconds_per_cycle, voices, nesting_depth
cargo run --release --example test_playback -- 10 48 224
```

## Documentation

- [Architecture](docs/architecture.md) — threads, ownership transfer, generations
- [Public API](docs/api.md) — `Engine`, `PlaybackParameters`, errors
- [Audio streams](docs/audio-streams.md) — node and effect reference
- [Threading & real-time](docs/threading.md) — real-time safety and trade-offs

## Tests

```sh
cargo test
```
