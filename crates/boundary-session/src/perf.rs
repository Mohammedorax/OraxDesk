//! Opt-in numeric timing events. Local identifiers never contain peer identities.
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::Instant,
};
static NEXT: AtomicU64 = AtomicU64::new(1);
static LOST: AtomicU64 = AtomicU64::new(0);
static PIPE: OnceLock<Option<SyncSender<Event>>> = OnceLock::new();
struct Event {
    id: Stamp,
    stage: Stage,
    us: u64,
    bytes: usize,
    at: Instant,
}
#[derive(Debug, Clone, Copy)]
pub enum Stage {
    CapturePoll,
    PollCall,
    Normalize,
    Classify,
    Queue,
    Prepare,
    Admission,
    CreditWait,
    Superseded,
    Write,
    Receive,
    Decode,
    Commit,
    Sink,
    Cookie,
    Feedback,
    Reject,
    GpuWait,
    GpuCopy,
    GpuSubmit,
    Readback,
    CpuCopy,
    GpuError,
}
#[derive(Default, Clone, Copy)]
pub struct Stamp {
    pub session: u64,
    pub epoch: u64,
    pub serial: u64,
    pub base: u64,
    pub generation: u64,
    pub cookie: u32,
}
pub fn enabled() -> bool {
    PIPE.get_or_init(|| {
        if std::env::var("ORAXDESK_PERF").as_deref() != Ok("1") {
            return None;
        }
        let origin = Instant::now();
        let (tx, rx) = sync_channel::<Event>(1024);
        std::thread::Builder::new()
            .name("boundary-perf".into())
            .spawn(move || {
                use std::io::Write;
                for e in rx {
                    let i = e.id;
                    let _ = writeln!(
                        std::io::stderr(),
                        "OD65,{},{},{},{},{},{},{},{:?},{},{},{}",
                        e.at.saturating_duration_since(origin).as_micros(),
                        i.session,
                        i.epoch,
                        i.serial,
                        i.base,
                        i.generation,
                        i.cookie,
                        e.stage,
                        e.us,
                        e.bytes,
                        LOST.load(Ordering::Relaxed)
                    );
                }
            })
            .ok()?;
        Some(tx)
    })
    .is_some()
}
impl Stamp {
    pub fn local() -> Self {
        Self {
            session: if enabled() {
                NEXT.fetch_add(1, Ordering::Relaxed)
            } else {
                0
            },
            ..Self::default()
        }
    }
    pub fn record(self, stage: Stage, us: u64, bytes: usize) {
        if self.session != 0
            && let Some(Some(pipe)) = PIPE.get()
            && pipe
                .try_send(Event {
                    id: self,
                    stage,
                    us,
                    bytes,
                    at: Instant::now(),
                })
                .is_err()
        {
            LOST.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn since(self, stage: Stage, start: Option<Instant>, bytes: usize) {
        if let Some(t) = start {
            self.record(stage, t.elapsed().as_micros() as u64, bytes)
        }
    }
}
pub fn start() -> Option<Instant> {
    enabled().then(Instant::now)
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Capture {
    pub poll: u64,
    pub call: u64,
    pub normalize: u64,
    pub classify: u64,
    pub ready: Option<Instant>,
}
impl Capture {
    pub(crate) fn report(self, id: Stamp, begin: Instant) {
        if let Some(t) = self.ready {
            id.record(Stage::CapturePoll, self.poll, 0);
            id.record(Stage::PollCall, self.call, 0);
            id.record(Stage::Normalize, self.normalize, 0);
            id.record(Stage::Classify, self.classify, 0);
            id.record(
                Stage::Queue,
                begin.saturating_duration_since(t).as_micros() as u64,
                0,
            );
        }
    }
}
