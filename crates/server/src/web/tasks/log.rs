//! A task has one sequence space, shared by all viewers. Keep the hot end
//! in memory and page older events into a private, anonymous temporary file.
//! This is a cursor cache for this process only. Sessions and trajectories
//! remain the durable sources of history after a restart.
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use serde_json::Value;

pub(super) const MAX_LOG_EVENTS: usize = 1024;
pub(super) const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_DONE_LOG_EVENTS: usize = 128;
pub(super) const MAX_DONE_LOG_BYTES: usize = 512 * 1024;

#[derive(Clone)]
pub(crate) struct Sequenced {
    pub seq: usize,
    pub live: bool,
    pub data: Arc<str>,
    pub thinking: bool,
}

#[derive(Clone)]
struct Page {
    first: usize,
    end: usize,
    offset: u64,
    bytes: usize,
}

impl Page {
    fn read(self, file: &File, from: usize) -> io::Result<VecDeque<Sequenced>> {
        let mut bytes = vec![0; self.bytes];
        file.read_exact_at(&mut bytes, self.offset)?;
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        let mut events = VecDeque::new();
        for (seq, line) in (self.first..)
            .zip(text.lines())
            .skip(from.saturating_sub(self.first))
        {
            let (flag, data) = line.split_at_checked(1).ok_or(io::ErrorKind::InvalidData)?;
            events.push_back(Sequenced {
                seq,
                live: false,
                data: data.into(),
                thinking: flag == "1",
            });
        }
        if events.len() != self.end - from.max(self.first) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(events)
    }
}

#[derive(Default)]
pub(super) struct EventLog {
    archive: Option<Arc<File>>,
    pages: Vec<Page>,
    pub events: VecDeque<Sequenced>,
    pub bytes: usize,
    next: usize,
    pub next_prompt: usize,
    pub first_prompt: Option<String>,
}

impl EventLog {
    pub fn next_seq(&self) -> usize {
        self.next
    }

    pub fn push(&mut self, value: &Value) -> Sequenced {
        match value["type"].as_str() {
            // Only a real transcript replacement discards earlier pages.
            Some("reset") => {
                *self = Self {
                    next: self.next,
                    ..Self::default()
                }
            }
            Some("user") => {
                if self.first_prompt.is_none() {
                    self.first_prompt = value["text"].as_str().map(str::to_owned);
                }
                if let Some(turn) = value["turn"].as_u64() {
                    self.next_prompt = self.next_prompt.max(turn as usize + 1);
                }
            }
            _ => {}
        }
        let event = Sequenced {
            seq: self.next,
            live: false,
            data: value.to_string().into(),
            thinking: matches!(value["type"].as_str(), Some("thinking" | "thinking_end")),
        };
        self.next += 1;
        self.bytes += event.data.len();
        self.events.push_back(event.clone());
        if self.events.len() > MAX_LOG_EVENTS || self.bytes > MAX_LOG_BYTES {
            // Amortize I/O and keep the hot path O(1), even for token deltas.
            self.retain_tail(MAX_LOG_EVENTS / 2, MAX_LOG_BYTES / 2);
        }
        event
    }

    pub fn retain_tail(&mut self, count: usize, size: usize) {
        if self.events.len() <= count && self.bytes <= size {
            return;
        }
        // Never discard the in-memory originals if the cache cannot be written.
        if self.archive.is_none() {
            self.archive = tempfile::tempfile().ok().map(Arc::new);
        }
        let Some(file) = &self.archive else { return };
        let mut data = Vec::new();
        let mut remaining = self.bytes;
        let mut n = 0;
        for event in &self.events {
            if self.events.len() - n <= count && remaining <= size {
                break;
            }
            // Compact JSON is single-line. Keep the opt-in flag separately
            // so replay need not parse tool outputs to filter thinking.
            data.push(if event.thinking { b'1' } else { b'0' });
            data.extend_from_slice(event.data.as_bytes());
            data.push(b'\n');
            remaining -= event.data.len();
            n += 1;
        }
        let offset = self.pages.last().map_or(0, |p| p.offset + p.bytes as u64);
        if file.write_all_at(&data, offset).is_err() {
            return;
        }
        let first = self.events[0].seq;
        self.pages.push(Page {
            first,
            end: first + n,
            offset,
            bytes: data.len(),
        });
        self.events.drain(..n);
        self.bytes = remaining;
    }

    /// Capture a reader under the same lock as broadcast subscription. No
    /// agent or database lock, or disk read, is needed at this boundary.
    pub fn backlog(&self, from: usize) -> Backlog {
        let start = self.pages.partition_point(|page| page.end <= from);
        Backlog {
            from,
            file: self.archive.clone(),
            pages: self.pages[start..].to_vec().into_iter(),
            current: VecDeque::new(),
            tail: self
                .events
                .iter()
                .filter(|e| e.seq >= from)
                .cloned()
                .collect(),
        }
    }
}

pub(super) struct Backlog {
    from: usize,
    file: Option<Arc<File>>,
    pages: std::vec::IntoIter<Page>,
    current: VecDeque<Sequenced>,
    tail: VecDeque<Sequenced>,
}

impl Backlog {
    pub async fn next(&mut self) -> io::Result<Option<Sequenced>> {
        if self.current.is_empty() {
            let Some(page) = self.pages.next() else {
                return Ok(self.tail.pop_front());
            };
            let file = self.file.as_ref().unwrap().clone();
            let from = self.from;
            self.current = tokio::task::spawn_blocking(move || page.read(&file, from))
                .await
                .map_err(io::Error::other)??;
        }
        Ok(self.current.pop_front())
    }
}
