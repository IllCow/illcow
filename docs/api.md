# Public API

## Engine

```rust
let mut engine = Engine::new();
```

### Playback lifecycle

```rust
engine.start_playback(PlaybackParameters { max_recursion_depth: 64 })?;
// ...
engine.stop_playback()?;
```

* `start_playback` returns an error if playback is already running or if
  `max_recursion_depth` exceeds the internal cap (`256`).
* `stop_playback` moves the streams back from the audio thread into the control
  graph, so they are preserved across stop/start cycles.
* `seek_playback(time) -> Result<(), _>` repositions playback to `time` seconds.
  While playing it is queued for the audio thread; while stopped it is stored
  and applied when playback next starts. Negative, non-finite, or queue-full
  seeks return an error.
* `is_playing() -> bool` reports the current state.

### Stream management

```rust
let a = engine.add_stream(AudioStream::Sine {
    freq: 440.0,
    gain: 0.25,
    init_phase: 0.0,
    curr_phase: 0.0,
})?;

engine.set_playback_source(a)?;
engine.remove_stream(a)?;
```

* `add_stream(stream) -> Result<RegisteredStream, _>` registers a stream.
* `remove_stream(stream) -> Result<(), _>` frees a slot (its generation is
  bumped, invalidating old handles).
* `set_playback_source(source) -> Result<Option<RegisteredStream>, _>` selects
  what is rendered; returns the previous source.
* `clear_playback_source() -> Result<Option<RegisteredStream>, _>` removes the
  current playback source.
* `mutate_stream(stream, mutation) -> Result<(), _>` applies a `StreamMutation`
  to a registered stream. It takes effect immediately while stopped and is
  queued for the audio thread while playing.

All of these return `Result` because, while playback is running, they are
translated into commands on a bounded queue that can (rarely) be full. A failed
command leaves the graph untouched.

### Stream mutations

`StreamMutation` exposes partial updates for each node variant. Fields left as
`None` keep their current value. Applying a variant to a different node type is
a no-op. `StreamMutation::Silence` replaces the whole node with
`AudioStream::Silence`.

`Sum::streams` and `LayeredEffect::effects` use `ListMutation`, constructed with
`ListMutation::push`, `insert`, `replace`, or `remove`. Out-of-range indices are
no-ops. Removed/replaced effects and nodes are sent to the cleaner thread rather
than dropped on the audio thread.

## PlaybackParameters

| Field                 | Type    | Meaning                                    |
| --------------------- | ------- | ------------------------------------------ |
| `max_recursion_depth` | `usize` | Max nesting of compound nodes when rendering |

## PlaybackConstants

Exposed for effect implementations; populated automatically when playback
starts.

| Field           | Type               | Meaning                          |
| --------------- | ------------------ | -------------------------------- |
| `sample_rate`   | `u32`              | Device sample rate (Hz)          |
| `channels`      | `usize`            | Output channel count             |
| `sample_format` | `cpal::SampleFormat` | Device sample format           |

## Errors

`start_playback`/`stop_playback` and the stream-management methods return
`Result<_, Box<dyn std::error::Error>>`. Messages are human-readable (e.g.
`"playback is already running"`, `"audio command queue is full; retry later"`).
