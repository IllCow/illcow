# Architecture

## Overview

`illcow` renders a graph of audio-stream nodes (`AudioStream`) to an output
device using [`cpal`](https://github.com/RustAudio/cpal). The graph is split
across two threads connected by lock-free, single-producer/single-consumer ring
buffers from [`rtrb`](https://github.com/mgeier/rtrb).

```
main thread                    audio thread                cleaner thread
-----------                    ------------                --------------
ControlGraph                   GraphReceiver
  - slot metadata                - RenderGraph (streams)     Garbage consumer
  - pending streams              - cmd consumer
  - GraphController (cmd prod)   - gc producer               (drops Garbage
                                                        → frees heap)
         |  cmd_tx ----> cmd_rx          |
         |                               |  gc_tx ----> gc_rx
         |        ret_tx <---- ret_rx    |
         |  (graph returned on stop)     |
```

## Ownership transfer

The main thread is the *owner* of `AudioStream` values only while they are not
yet playing. On `start_playback`, every pending stream is moved into a
`RenderGraph` on the audio thread. While playing, mutations are sent as
`GraphCommand`s over the command ring buffer, so the audio thread remains the
sole owner of the live graph state — no locks are taken on the audio callback.

On `stop_playback`, dropping the `cpal::Stream` tears down the audio thread and
drops `GraphReceiver`. `GraphReceiver::drop` moves the whole `RenderGraph` back
into a return ring buffer (`ret_tx`/`ret_rx`, capacity 1), and the main thread
reads it and restores the `ControlGraph`. Streams therefore survive a
stop/start cycle, including their running state (phase, clip counters, etc.).

## Slot identity and generations

Every registered stream is identified by a handle:

```
RegisteredStream(slot_index, generation)
```

The `generation` makes stale handles detectable. When a slot is freed
(`remove_stream`) and later reused (`add_stream`), its generation is bumped, so
any old handle now fails validation and renders as silence instead of silently
pointing at the wrong stream. Validation happens on both sides:

* `ControlGraph::is_registered` guards main-thread operations such as
  `set_playback_source` and `remove_stream`.
* `RenderGraph::take_audio_stream` guards rendering and seeking, so a stale
  reference inside a `Sum`/`ClipBox` cannot corrupt playback.

## Garbage ("trash") thread

Dropping an `AudioStream` or `StreamEffect` can free heap memory (`Vec`s, boxed
effects, captured closures), which is not safe to do on the real-time audio
callback. When a command replaces or removes a stream, or a mutation replaces
an effect/node, the old value is pushed to the garbage ring buffer, and the
cleaner thread performs the drop on a normal thread. The cleaner exits on its
own when the producer side is dropped (i.e. when the audio stream is dropped),
draining any remaining garbage first.
