# Audio streams

An `AudioStream` is a node in the render graph. Nodes own their own running
state and are moved between threads over the command queue.

## Nodes

### `Silence`
Outputs zeros.

### `Sine`
A continuous sine wave.

| Field        | Type   | Meaning                                          |
| ------------ | ------ | ------------------------------------------------ |
| `freq`       | `f32`  | Frequency in Hz                                  |
| `gain`       | `f32`  | Linear amplitude                                  |
| `init_phase` | `f64`  | Starting phase; initialize `curr_phase` to this   |
| `curr_phase` | `f64`  | Running phase, advanced every sample             |

### `ClipBox`
Forwards `stream` only while the node's running sample counter is within
`[start_time, end_time)` (seconds, relative to the node's first rendered
sample). When the cursor reaches `start_time`, the child is positioned at
`offset_time` seconds and rendered forward from there. Outputs silence
otherwise.

| Field            | Type             | Meaning                                    |
| ---------------- | ---------------- | ------------------------------------------ |
| `stream`         | `RegisteredStream` | Child stream                             |
| `start_time`     | `f64`            | Window start (seconds)                     |
| `end_time`       | `f64`            | Window end (seconds)                       |
| `offset_time`    | `f64`            | Child timeline position at window start    |
| `current_sample` | `u64`            | Running sample counter                     |

### `Track`
Plays a sequence of clips one after another without overlap. Each clip starts
from its `offset_time` and renders for `length` seconds, followed by `gap`
seconds of silence. After the final gap, the track renders silence.

| Field            | Type                    | Meaning                                            |
| ---------------- | ----------------------- | -------------------------------------------------- |
| `clips`          | `Vec<TrackClip>`        | Ordered clips                                      |
| `current_stream` | `usize`                 | Active clip, or next clip while in a gap           |
| `samples_left`   | `u64`                   | Frames remaining in the current play/gap segment   |
| `playing`        | `bool`                  | `true` during a clip, `false` during a gap/stopped |

Initialize a track with `current_stream = 0`, `samples_left = 0`, and
`playing = false`. Rendering advances segments before output when
`samples_left` reaches zero, starts the current clip at its `offset_time`, and
uses silence while in gaps. Zero-length clips are skipped safely, and the end
of the track is a stopped state that outputs silence.

Each `TrackClip` contains:

| Field         | Type               | Meaning                                    |
| ------------- | ------------------ | ------------------------------------------ |
| `stream`      | `RegisteredStream` | Child stream                               |
| `length`      | `f64`              | Playback duration in seconds               |
| `gap`         | `f64`              | Silence after the clip in seconds          |
| `offset_time` | `f64`              | Child timeline position at clip start      |

### `Offset`
Delays `stream` by `offset_time` seconds, outputting silence first.

| Field            | Type             | Meaning                                    |
| ---------------- | ---------------- | ------------------------------------------ |
| `stream`         | `RegisteredStream` | Child stream                             |
| `offset_time`    | `f64`            | Delay in seconds                           |
| `current_sample` | `u64`            | Running sample counter                     |

### `Sum`
Mixes the outputs of all child streams.

| Field     | Type                        | Meaning        |
| --------- | --------------------------- | -------------- |
| `streams` | `Vec<RegisteredStream>`     | Child streams  |

### `LayeredEffect`
Renders `stream`, then applies `effects` to the resulting frame.

| Field     | Type                   | Meaning        |
| --------- | ---------------------- | -------------- |
| `stream`  | `RegisteredStream`     | Child stream   |
| `effects` | `Vec<StreamEffect>`    | Effects, in order |

## Effects (`StreamEffect`)

| Variant          | Process signature                                            |
| ---------------- | ------------------------------------------------------------ |
| `StatelessEffect` | `fn(&mut [f32], &PlaybackConstants)`                         |
| `InlineEffect`   | `fn(&mut [f32], &mut [f32; 8], &PlaybackConstants)`          |
| `BoxedEffect`    | `Box<dyn FnMut(&mut [f32], &PlaybackConstants) + Send>`      |

`StatelessEffect` and `InlineEffect` carry no heap state. `InlineEffect` stores
an inline `[f32; 8]` state buffer. `BoxedEffect` owns a boxed closure (which may
capture arbitrary state) and is `Send` but not `Clone`.

## Mutations (`StreamMutation`)

Mutations update a registered stream without removing and re-adding it. Each
node variant has a matching `StreamMutation` variant whose fields are
`Option`s; provided fields overwrite the current value and `None` leaves it
unchanged. A mutation variant that does not match the node's current variant is
ignored. `StreamMutation::Silence` replaces the node outright.

`Sum`, `LayeredEffect`, and `Track::clips` mutate their child lists with
`ListMutation<T>`. `StreamMutation::Track` also accepts optional
`current_stream`, `samples_left`, and `playing` updates:

| Constructor                | Effect                                    |
| -------------------------- | ----------------------------------------- |
| `ListMutation::push(elem)` | Appends `elem`                            |
| `ListMutation::insert(i, elem)` | Inserts before `i` (clamped to length) |
| `ListMutation::replace(i, elem)` | Replaces element at `i`              |
| `ListMutation::remove(i)`  | Removes element at `i`                    |

Out-of-range indices are ignored rather than panicking. Replaced/removed
effects and nodes are returned as garbage so the cleaner thread can drop them
off the audio thread.

## Seeking

Seeking repositions the playback source recursively:

* `Sine` recomputes `curr_phase` from `init_phase`, `freq`, and the seek time.
* `ClipBox` sets `current_sample` to the sought sample and seeks its child
  relative to `offset_time` (at `offset_time` before the window, plus elapsed
  time inside it, clamped to `offset_time + clip length` after it ends).
* `Offset` sets `current_sample` to the sought sample and seeks its child to the
  elapsed time after the delay (or the start before it).
* `Track` scans clips by sample position, restores every child to its clip
  offset, then seeks the active child to `offset_time + elapsed` while playing
  or to `offset_time + length` when the cursor is in its following gap. Seeking
  past the end puts the track in its stopped state.
* `Sum` seeks every child with the same position.
* `LayeredEffect` seeks its child. Effect state (including boxed closures and
  inline state) is opaque and is not rewound.

Stale handles are skipped, cycles terminate via the same temporary-take guard as
rendering, and recursion is bounded by `max_recursion_depth`.

## Rendering notes

* Rendering is per-frame (a single sample across all channels).
* `scratch` buffers are pre-allocated per recursion level at startup; rendering
  performs no allocation.
* References are validated against their generation. A stale or missing
  reference renders as silence without mutating the graph.
* `Sum` mixdown uses one scratch buffer per child and accumulates in place.
