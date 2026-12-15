//! Copying files and folders from this PC onto the sandbox's Desktop. The
//! copy runs on a worker thread; the window shows its progress and result.

use eframe::egui;
use petribox_core::dropplan::{CopyReport, SkipReason};
use petribox_core::{Error, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// How long "Copied to the Desktop" stays in the toolbar.
pub const DONE_SHOWN: Duration = Duration::from_secs(4);

/// What copies the paths in: `control::copy_in` for a real sandbox. The
/// second argument hears (bytes done, bytes in all) and answers `false` to
/// stop.
pub type Copier =
    Arc<dyn Fn(&[PathBuf], &mut dyn FnMut(u64, u64) -> bool) -> Result<CopyReport> + Send + Sync>;

/// A copy under way or just finished.
#[derive(Clone, Debug, PartialEq)]
pub enum CopyState {
    Copying { items: usize, percent: u32 },
    Done { at: Instant, skipped: Vec<String> },
    Cancelled { at: Instant },
    Failed(String),
}

enum Message {
    Progress(u64, u64),
    Finished(Result<CopyReport>),
}

pub struct CopyJob {
    pub state: CopyState,
    /// Its skipped items went to the window's list already.
    pub listed: bool,
    rx: Receiver<Message>,
    cancel: Arc<AtomicBool>,
}

impl CopyJob {
    pub fn start(paths: Vec<PathBuf>, copier: Copier, ctx: egui::Context) -> CopyJob {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let items = paths.len();
        std::thread::spawn(move || {
            let mut shown = None;
            let mut on_progress = |done: u64, total: u64| {
                if stop.load(Ordering::SeqCst) {
                    return false;
                }
                // Only a new whole percent is worth a message and a repaint.
                let now = percent(done, total);
                if shown != Some(now) {
                    shown = Some(now);
                    let _ = tx.send(Message::Progress(done, total));
                    ctx.request_repaint();
                }
                true
            };
            let result = copier(&paths, &mut on_progress);
            let _ = tx.send(Message::Finished(result));
            ctx.request_repaint();
        });
        CopyJob {
            state: CopyState::Copying { items, percent: 0 },
            listed: false,
            rx,
            cancel,
        }
    }

    /// Takes what the worker sent. True while the toolbar has something to
    /// show.
    pub fn poll(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(Message::Progress(done, total)) => {
                    if let CopyState::Copying { percent: p, .. } = &mut self.state {
                        *p = percent(done, total);
                    }
                }
                Ok(Message::Finished(result)) => {
                    let at = Instant::now();
                    self.state = match result {
                        Ok(report) => CopyState::Done {
                            at,
                            skipped: report
                                .skipped
                                .iter()
                                .map(|s| skipped_line(&name_of(&s.host), s.why))
                                .collect(),
                        },
                        Err(Error::Cancelled) => CopyState::Cancelled { at },
                        Err(e) => CopyState::Failed(failure(&e)),
                    };
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        match &self.state {
            CopyState::Copying { .. } => true,
            CopyState::Done { at, .. } | CopyState::Cancelled { at } => at.elapsed() < DONE_SHOWN,
            CopyState::Failed(_) => false,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// A skipped item as the user reads it: its name and why.
pub fn skipped_line(name: &str, why: SkipReason) -> String {
    let why = match why {
        SkipReason::Link => "a link, not followed",
        SkipReason::NameTooLong => "the name is too long",
        SkipReason::BadName => "a name the sandbox cannot hold",
        SkipReason::Unreadable => "could not be read",
    };
    format!("{name}: {why}")
}

/// What a sandbox without the guest agent says to a copy.
pub const NEEDS_REBUILD: &str = "Rebuild this system's image to copy files in";

/// Why a copy failed, in words.
pub fn failure(error: &Error) -> String {
    match error {
        Error::AgentMissing => NEEDS_REBUILD.to_string(),
        other => format!(
            "The copy failed: {}",
            petribox_core::paths::scrub(&other.to_string())
        ),
    }
}

/// A whole percent; 0 while the size is not known.
fn percent(done: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    (u128::from(done.min(total)) * 100 / u128::from(total)) as u32
}

fn name_of(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_is_whole_and_never_over_100() {
        assert_eq!(percent(45, 100), 45);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(5, 0), 0);
        assert_eq!(percent(200, 100), 100);
        assert_eq!(percent(u64::MAX, u64::MAX), 100);
    }

    #[test]
    fn a_missing_agent_asks_for_a_rebuild() {
        assert_eq!(failure(&Error::AgentMissing), NEEDS_REBUILD);
        assert!(
            !NEEDS_REBUILD.contains("Ubuntu"),
            "Windows has an agent too"
        );
    }

    /// What a drop does, on a real sandbox: a folder with a Hebrew name and a
    /// 1 GB file reach the guest's Desktop with their names, at 30 MB/s or
    /// more. Start one first (`Petribox run ubuntu`), then
    /// `cargo test --release -p petribox-gui real_drop -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a running sandbox with the guest agent"]
    fn real_drop_of_a_hebrew_folder_and_a_1gb_file() {
        use petribox_core::paths::DataPaths;
        use std::io::Write;
        let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
        let running = petribox_core::control::running(&paths, Duration::from_secs(2)).unwrap();
        let sandbox = running
            .iter()
            .find(|s| s.agent.is_some())
            .expect("a sandbox with the agent");
        let run_dir = paths.run().join(&sandbox.id);

        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("תיקיית בדיקה");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("שלום.txt"),
            "שלום מ-Petribox
",
        )
        .unwrap();
        let big = d.path().join("big-1GB.bin");
        let mut f = std::io::BufWriter::new(std::fs::File::create(&big).unwrap());
        let block: Vec<u8> = (0..1u32 << 20)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for _ in 0..1024 {
            f.write_all(&block).unwrap();
        }
        f.flush().unwrap();
        drop(f);

        let copier: Copier = Arc::new(move |paths, progress| {
            petribox_core::control::copy_in(&run_dir, paths, progress)
        });
        let ctx = egui::Context::default();
        let began = Instant::now();
        let mut job = CopyJob::start(vec![folder, big], copier, ctx);
        let mut last = None;
        while matches!(job.state, CopyState::Copying { .. }) {
            job.poll();
            if let CopyState::Copying { percent, .. } = job.state
                && last != Some(percent / 10)
            {
                last = Some(percent / 10);
                eprintln!("{percent}%");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let secs = began.elapsed().as_secs_f64();
        let mb_s = 1024.0 / secs;
        eprintln!("{:?} in {secs:.1} s, {mb_s:.1} MB/s", job.state);
        assert!(
            matches!(&job.state, CopyState::Done { skipped, .. } if skipped.is_empty()),
            "{:?}",
            job.state
        );
        assert!(mb_s >= 30.0, "{mb_s:.1} MB/s");
    }
}
