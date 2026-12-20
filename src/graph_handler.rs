/*
Manages the graph (data for the engine like current clips and sample rate etc.) and contact between the main thread and the audio thread
*/
use std::thread;
use std::time::Duration;

// All commands that the main thread can send to the audio thread
pub(crate) enum GraphCommand {
}

// Let the main thread clean up the audio threads trash
pub(crate) struct Garbage {
}

// all the data that both the audio thread and the main thread wants to use
#[derive(Clone, Debug)]
pub(crate) struct Graph {
}

// The controller the main thread uses to talk to the audio thread
pub(crate) struct GraphController {
    pub graph: Graph,
    cmd_tx: rtrb::Producer<GraphCommand>,
}

impl GraphController {
    fn send_command(&mut self, cmd: GraphCommand) {
        let _ = self.cmd_tx.push(cmd);
    }
}

// what the audio thread uses to recieve the main threads commands and to throw away it's trash
pub(crate) struct GraphReceiver {
    pub graph: Graph,
    cmd_rx: rtrb::Consumer<GraphCommand>,
    gc_tx: rtrb::Producer<Garbage>
}

impl GraphReceiver {
    // process all commands that are waiting from the main thread
    pub fn update(&mut self) {
        while let Ok(command) = self.cmd_rx.pop() {
            match (command) {
            }
        }
    }

    // hand off an object to the cleaner thread instead of dropping it on the audio thread
    fn destroy(&mut self, garbage: Garbage) {
        let _ = self.gc_tx.push(garbage);
    }
}

// sets up the shared graph, its main-thread/audio-thread channels, and the cleaner thread
pub(crate) fn create_graph() -> (GraphController, GraphReceiver, thread::JoinHandle<()>) {
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(1024);
    let (gc_tx, gc_rx) = rtrb::RingBuffer::new(1024);
    let graph = Graph{};
    (GraphController{graph: graph.clone(), cmd_tx}, GraphReceiver{graph: graph.clone(), cmd_rx, gc_tx}, spawn_cleaner(gc_rx))
}

// the trash thread to clean up the audio thread's messes
fn spawn_cleaner(mut gc_rx: rtrb::Consumer<Garbage>,) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !gc_rx.is_abandoned() {
            while let Ok(garbage) = gc_rx.pop() {
                drop(garbage);
            }
            thread::sleep(Duration::from_millis(20));
        }

        while let Ok(garbage) = gc_rx.pop() {
            drop(garbage);
        }
    })
}
