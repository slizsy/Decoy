//! In-memory log buffer behind the Logs tab. Everything that goes through
//! `tracing` (ours and the libraries') lands here, and on stderr.

use std::{
    collections::VecDeque,
    io::Write,
    sync::{Mutex, OnceLock},
};

use serde_json::{Value, json};

const KEEP: usize = 800;

struct Buf {
    next: u64,
    lines: VecDeque<(u64, String)>,
}

fn buf() -> &'static Mutex<Buf> {
    static B: OnceLock<Mutex<Buf>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(Buf { next: 1, lines: VecDeque::new() }))
}

pub fn push(text: &str) {
    let mut b = buf().lock().unwrap();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let id = b.next;
        b.next += 1;
        b.lines.push_back((id, line.to_string()));
        if b.lines.len() > KEEP {
            b.lines.pop_front();
        }
    }
}

/// Lines newer than `since`, for the Logs tab's poll.
pub fn since(since: u64) -> Value {
    let b = buf().lock().unwrap();
    Value::Array(
        b.lines
            .iter()
            .filter(|(id, _)| *id > since)
            .map(|(id, t)| json!({"id": id, "text": t}))
            .collect(),
    )
}

/// `tracing_subscriber` writer that tees into the buffer.
pub struct Writer;

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(data);
        push(&String::from_utf8_lossy(data));
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn init() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_env("DECOY_LOG").unwrap_or_else(|_| {
        // our own lines at info, the chatty device libraries only when they warn
        EnvFilter::new("info,idevice=warn,jktcp=warn,isideload=info,reqwest=warn,hyper=warn")
    });
    fmt()
        .with_env_filter(filter)
        .with_writer(|| Writer)
        .with_ansi(false)
        .with_target(false)
        .without_time()
        .init();
}
