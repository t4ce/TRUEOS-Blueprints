//! Standalone userspace LFM2.5 worker skeleton for Lumen.
//!
//! Mirrors the Blueprint worker-thread shape used by `apps/flux` (`std::thread`
//! + `std::sync::mpsc` channels, model inventory loaded from TRUEOSFS) without
//! sharing any image-generation math or relying on a kernel inference service.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

pub const MODEL_DIR: &str = "apps/lumen";
pub const GGUF_FILENAME: &str = "LFM2.5-350M-Q8_0.gguf";
pub const CPU_F32_FILENAME: &str = "LFM2.5-350M-Q8_0.cpu-f32.bin";
pub const PINNED_GGUF_BYTES: u64 = 379_217_632;

#[derive(Debug, Clone)]
pub struct ModelAsset {
    pub name: &'static str,
    pub path: PathBuf,
    pub exists: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ModelInventory {
    pub root: PathBuf,
    pub assets: Vec<ModelAsset>,
}

impl ModelInventory {
    pub fn ready(&self) -> bool {
        self.assets.iter().all(|asset| asset.exists)
    }

    pub fn missing_count(&self) -> usize {
        self.assets.iter().filter(|asset| !asset.exists).count()
    }
}

pub fn inspect_models() -> ModelInventory {
    let root = Path::new(MODEL_DIR).to_path_buf();
    let specs = [GGUF_FILENAME, CPU_F32_FILENAME];
    let assets = specs
        .into_iter()
        .map(|name| {
            let path = root.join(name);
            match std::fs::metadata(&path) {
                Ok(meta) => ModelAsset {
                    name,
                    path,
                    exists: meta.is_file(),
                    size_bytes: meta.len(),
                },
                Err(_) => ModelAsset {
                    name,
                    path,
                    exists: false,
                    size_bytes: 0,
                },
            }
        })
        .collect();
    ModelInventory { root, assets }
}

#[derive(Debug, Clone)]
pub struct WorkerReply {
    pub text: Vec<u8>,
    pub reply_tail: [u32; 2],
    pub reply_tail_len: usize,
}

#[derive(Debug)]
pub enum WorkerCommand {
    OpenTemplate {
        system_prompt: String,
    },
    SubmitPrompt {
        turn: u64,
        reply_tail: Vec<u32>,
        prompt: String,
    },
    SubmitToolResult {
        turn: u64,
        reply_tail: Vec<u32>,
        result: String,
    },
    RequestCheckpoint,
    Restore {
        checkpoint: Vec<u8>,
    },
    Close,
}

#[derive(Debug)]
pub enum WorkerEvent {
    Ready { position: u32 },
    ReplyReady(WorkerReply),
    CheckpointReady { bytes: Vec<u8> },
    Error(String),
}

pub struct LumenWorker {
    tx: Sender<WorkerCommand>,
    rx: Receiver<WorkerEvent>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LumenWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let handle = thread::Builder::new()
            .name(String::from("lumen-worker"))
            .spawn(move || worker_loop(cmd_rx, evt_tx))
            .expect("spawn lumen worker thread");
        Self {
            tx: cmd_tx,
            rx: evt_rx,
            handle: Some(handle),
        }
    }

    pub fn send(&self, cmd: WorkerCommand) -> Result<(), String> {
        self.tx
            .send(cmd)
            .map_err(|_| String::from("lumen worker channel closed"))
    }

    pub fn try_recv(&self) -> Result<Option<WorkerEvent>, String> {
        match self.rx.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(String::from("lumen worker disconnected")),
        }
    }

    pub fn close(mut self) {
        let _ = self.tx.send(WorkerCommand::Close);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(cmd_rx: Receiver<WorkerCommand>, evt_tx: Sender<WorkerEvent>) {
    let mut prefix_tokens: u32 = 0;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::OpenTemplate { system_prompt } => {
                let inventory = inspect_models();
                // TODO: Load LFM2.5-350M-Q8_0.gguf (and cpu-f32 sidecar) here
                // and prefill `system_prompt` into the userspace KV/conv state.
                if !inventory.ready() {
                    let _ = evt_tx.send(WorkerEvent::Error(format!(
                        "missing {}/{} LFM2.5 assets in {}",
                        inventory.missing_count(),
                        inventory.assets.len(),
                        inventory.root.display()
                    )));
                    continue;
                }
                prefix_tokens = system_prompt.split_whitespace().count() as u32;
                let _ = evt_tx.send(WorkerEvent::Ready {
                    position: prefix_tokens,
                });
            }
            WorkerCommand::SubmitPrompt {
                turn: _,
                reply_tail: _,
                prompt: _,
            } => {
                // TODO: Run LFM2.5 userspace decode loop and emit reply tokens.
                let _ = evt_tx.send(WorkerEvent::Error(String::from(
                    "LFM2.5 userspace inference engine not yet wired",
                )));
            }
            WorkerCommand::SubmitToolResult {
                turn: _,
                reply_tail: _,
                result: _,
            } => {
                // TODO: Append tool-role message and run one continuation decode.
                let _ = evt_tx.send(WorkerEvent::Error(String::from(
                    "LFM2.5 userspace tool continuation not yet wired",
                )));
            }
            WorkerCommand::RequestCheckpoint => {
                // TODO: Serialize userspace KV/short-conv state.
                let _ = evt_tx.send(WorkerEvent::CheckpointReady { bytes: Vec::new() });
            }
            WorkerCommand::Restore { checkpoint: _ } => {
                // TODO: Restore userspace KV/short-conv state.
                let _ = evt_tx.send(WorkerEvent::Ready {
                    position: prefix_tokens,
                });
            }
            WorkerCommand::Close => break,
        }
    }
}
