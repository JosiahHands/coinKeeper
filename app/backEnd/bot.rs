//! The bot loop: see -> read -> decide -> act, on its own thread.

use crate::types::{BotStatus, Settings};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub struct Bot {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<BotStatus>>,
    thread: Option<JoinHandle<()>>,
}

impl Bot {
    /// Launch the game if needed and start playing with `settings`.
    pub fn start(_settings: Settings) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            status: Arc::new(Mutex::new(BotStatus::Error("not implemented".into()))),
            thread: None,
        }
    }

    pub fn status(&self) -> BotStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
