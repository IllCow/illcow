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
sample). Outputs silence otherwise.

| Field            | Type             | Meaning                                    |
| ---------------- | ---------------- | ------------------------------------------ |
| `stream`         | `RegisteredStream` | Child stream                             |
| `start_time`     | `f64`            | Window start (seconds)                     |
| `end_time`       | `f64`            | Window end (seconds)                       |
| `offset_time`    | `f64`            | Reserved; currently unused                 |
| `current_sample` | `u64`            | Running sample counter                     |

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

## Rendering notes

* Rendering is per-frame (a single sample across all channels).
* `scratch` buffers are pre-allocated per recursion level at startup; rendering
  performs no allocation.
* References are validated against their generation. A stale or missing
  reference renders as silence without mutating the graph.
* `Sum` mixdown uses one scratch buffer per child and accumulates in place.
