# Threading and real-time behavior

## Threads

* **Main thread** — owns `ControlGraph` and the `GraphController`.
* **Audio thread** — created by `cpal`; runs the output callback and owns
  `GraphReceiver`/`RenderGraph`.
* **Cleaner thread** — drops garbage (freed `AudioStream`s) so heap deallocation
  never happens on the audio callback.

## Real-time safety rules

The audio callback has a strict deadline. The following rules keep it from doing
unbounded or blocking work:

1. **No locks on the audio thread.** Communication is via lock-free SPSC ring
   buffers (`rtrb`). `Producer`/`Consumer` halves are each owned by exactly one
   thread.
2. **No heap allocation in steady-state rendering.** Scratch buffers are
   pre-allocated at startup (`max_recursion_depth + 1` levels × channels).
3. **No deallocation on the audio thread.** Replaced/removed streams are handed
   to the cleaner thread via the garbage ring buffer.
4. **Command processing is amortized.** `GraphReceiver::update` drains all
   pending commands once per audio buffer, not per sample.

## Known trade-offs

* **Adding a brand-new slot during playback** may grow the render graph's slot
  `Vec` on the audio thread (a rare control event). Most applications register
  their graph before starting playback, where this does not occur. If strict
  no-allocation-during-playback is required, pre-register slots before starting
  or reserve capacity up front.
* **Bounded queues.** Command and garbage queues are fixed-capacity (`1024`
  entries each). If the command queue is full, `add_stream`/`set_playback_source`
  etc. return an error and leave the graph unchanged. The garbage queue full case
  is effectively unreachable for control-rate changes, and the cleaner drains
  every ~20 ms.
* **Cleaner latency.** The cleaner sleeps ~20 ms between polls, so freed
  allocations may live for up to ~20 ms after the audio thread hands them over.
  This only affects memory reclamation, not audio correctness.
* **Return channel.** The render graph is returned to the main thread via a
  capacity-1 ring buffer populated by `GraphReceiver::drop`. Because dropping a
  `cpal::Stream` tears down its worker thread before returning (on the WASAPI
  backend), the graph is available immediately after `drop(audio_thread)`.
