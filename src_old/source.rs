#[derive(Clone, Copy, Debug)]
pub struct RegisteredStream(pub(crate) usize, pub(crate) u64);

#[derive(Clone, Debug)]
pub enum AudioStream {
    Silence,
    Sine {
        freq: f32,
        gain: f32,
        phase: f32,
    },
    ClipBox {
        stream: RegisteredStream,
        start_time: f64,
        end_time: f64,
        offset_time: f64,
    },
    Offset {
        stream: RegisteredStream,
        offset_time: f64,
    },
    Sum {
        streams: Vec<RegisteredStream>,
    },
}
