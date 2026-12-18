use illcow::AudioStream;
use illcow::Engine;


fn main() {
    let mut engine = Engine::new();
    let silence = AudioStream::Silence;
    let stream = engine.register_stream(silence);
    engine.set_playback_source(&stream);
    engine.start_playback();
}