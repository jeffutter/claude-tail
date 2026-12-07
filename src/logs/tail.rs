//! Follows one log file: parses what is there, then whatever gets appended.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::parser::parse_jsonl_from_position;
use super::types::DisplayEntry;

/// Checking one file's length is far cheaper than a filesystem watcher is to
/// create and tear down on every selection change, and it cannot miss a write.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub struct TailBatch {
    pub entries: Vec<DisplayEntry>,
    pub errors: Vec<String>,
    /// The entries replace everything received before (first read, or the file shrank).
    pub reset: bool,
}

/// Dropping a `Tail` stops it, and discards anything it had not delivered yet,
/// so a batch for a previously selected file can never reach the caller.
pub struct Tail {
    rx: mpsc::Receiver<Result<TailBatch>>,
    task: JoinHandle<()>,
}

impl Tail {
    pub fn spawn(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel(4);
        let task = tokio::spawn(follow(path, tx));
        Self { rx, task }
    }

    /// Cancel safe, so it can be used directly in `tokio::select!`.
    pub async fn recv(&mut self) -> Option<Result<TailBatch>> {
        self.rx.recv().await
    }
}

impl Drop for Tail {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn follow(path: PathBuf, tx: mpsc::Sender<Result<TailBatch>>) {
    let mut position = 0;
    let mut seen_len = None;
    let mut reset = true;

    loop {
        let len = tokio::fs::metadata(&path).await.map(|m| m.len()).ok();
        if len.is_some_and(|len| len < position) {
            position = 0;
            reset = true;
        }

        // `reset` also covers the first pass, so a missing file reports its error once.
        if len != seen_len || (reset && seen_len.is_none() && len.is_none()) {
            seen_len = len;
            let read_path = path.clone();
            let parsed = tokio::task::spawn_blocking(move || {
                parse_jsonl_from_position(&read_path, position)
            })
            .await;

            let batch = match parsed {
                Ok(Ok(result)) => {
                    position = result.bytes_read;
                    if !reset && result.entries.is_empty() && result.errors.is_empty() {
                        None
                    } else {
                        Some(Ok(TailBatch {
                            entries: result.entries,
                            errors: result.errors,
                            reset: std::mem::take(&mut reset),
                        }))
                    }
                }
                Ok(Err(e)) => Some(Err(e)),
                Err(e) => Some(Err(e.into())),
            };

            if let Some(batch) = batch
                && tx.send(batch).await.is_err()
            {
                return;
            }
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    async fn next(tail: &mut Tail) -> TailBatch {
        tokio::time::timeout(Duration::from_secs(5), tail.recv())
            .await
            .expect("tail timed out")
            .expect("tail ended")
            .expect("parse failed")
    }

    #[tokio::test]
    async fn delivers_appends_and_waits_for_whole_lines() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let line = r#"{"type":"user","message":{"content":"héllo"}}"#;
        writeln!(file, "{line}").unwrap();

        let mut tail = Tail::spawn(file.path().to_path_buf());
        let first = next(&mut tail).await;
        assert!(first.reset);
        assert_eq!(first.entries.len(), 1);

        // Stop in the middle of the two-byte 'é'.
        let split = line.find('é').unwrap() + 1;
        file.write_all(&line.as_bytes()[..split]).unwrap();
        tokio::time::sleep(POLL_INTERVAL * 3).await;
        file.write_all(&line.as_bytes()[split..]).unwrap();
        writeln!(file).unwrap();

        let second = next(&mut tail).await;
        assert!(!second.reset);
        assert_eq!(second.entries.len(), 1);
        assert!(second.errors.is_empty());
    }
}
