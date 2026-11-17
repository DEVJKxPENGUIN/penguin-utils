pub mod capture;
mod config;
pub mod model;
mod store;
mod view;
mod wide;

use anyhow::Result;
use clap::{Args, Subcommand};
use config::Paths;
use model::{Batch, Meta, Scope};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
    Arc,
};
use std::thread::JoinHandle;

#[derive(Args)]
pub struct DumpArgs {
    #[command(subcommand)]
    pub command: Option<DumpCommand>,
}
#[derive(Subcommand)]
pub enum DumpCommand {
    /// 파일/SQLite/MySQL 저장소 설정 (기존 profile 유지)
    Config,
    /// 지정한 dump를 현재 디렉터리에 CSV로 export
    Export { id: String },
}
static NEXT: AtomicU64 = AtomicU64::new(0);
pub fn new_id() -> String {
    format!(
        "{}-{}-{}",
        model::millis(std::time::SystemTime::now()),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
pub fn prepare(requested: bool) -> Result<()> {
    if requested {
        let paths = Paths::discover()?;
        if !paths.config().exists() {
            config::configure(&paths)?;
        }
        paths.load()?;
    }
    Ok(())
}
pub fn run(args: DumpArgs, cancel: Arc<AtomicBool>) -> Result<()> {
    let paths = Paths::discover()?;
    match args.command {
        Some(DumpCommand::Config) => config::configure(&paths),
        Some(DumpCommand::Export { id }) => {
            let meta = store::catalog(&paths)?
                .into_iter()
                .find(|m| m.id == id)
                .ok_or_else(|| anyhow::anyhow!("dump id를 찾을 수 없습니다"))?;
            let dest = std::env::current_dir()?
                .join(format!("penguin-{}-{}.csv", meta.scope.mode, meta.id));
            let r = crate::command::Runner::new(cancel);
            let count = store::export(&paths, &meta, &dest, &r)?;
            println!("Export: {} · {count}개 지표 행", dest.display());
            Ok(())
        }
        None => view::run(paths, cancel),
    }
}

struct Recorder {
    sender: Option<SyncSender<Batch>>,
    messages: Receiver<std::result::Result<Meta, String>>,
    handle: Option<JoinHandle<()>>,
    scope: Scope,
    id: String,
    count: u64,
    failed: Arc<AtomicBool>,
}
impl Recorder {
    fn start(scope: Scope) -> Result<Self> {
        let paths = Paths::discover()?;
        let profile = paths.load()?.active()?;
        let id = new_id();
        let (sender, rx) = mpsc::sync_channel::<Batch>(8);
        let (tx, messages) = mpsc::channel();
        let worker_scope = scope.clone();
        let worker_id = id.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let external_failure = failed.clone();
        let handle = std::thread::spawn(move || {
            let mut store = match store::Store::create(paths, profile, worker_scope, worker_id) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.send(Err(format!(
                        "저장소 시작 실패 · {}",
                        model::error_kind(&e.to_string())
                    )));
                    return;
                }
            };
            let _ = tx.send(Ok(store.meta.clone()));
            let mut failed = false;
            'records: for batch in rx {
                // Bound SQL client output and packet size; every chunk retains capture time.
                let chunks: Vec<_> = if store.meta.version >= 2 || batch.points.is_empty() {
                    vec![batch.points.as_slice()]
                } else {
                    batch.points.chunks(1000).collect()
                };
                for points in chunks {
                    let chunk = Batch {
                        captured_at_ms: batch.captured_at_ms,
                        points: points.to_vec(),
                    };
                    if let Err(e) = store.append(&chunk) {
                        failed = true;
                        let _ = tx.send(Err(format!(
                            "dump 쓰기 실패 · {}",
                            model::error_kind(&e.to_string())
                        )));
                        break 'records;
                    }
                }
                let _ = tx.send(Ok(store.meta.clone()));
            }
            if let Err(e) = store.finish(failed || external_failure.load(Ordering::SeqCst)) {
                let _ = tx.send(Err(format!(
                    "dump 종료 저장 실패 · {}",
                    model::error_kind(&e.to_string())
                )));
            }
        });
        Ok(Self {
            sender: Some(sender),
            messages,
            handle: Some(handle),
            scope,
            id,
            count: 0,
            failed,
        })
    }
    fn close(&mut self) {
        self.sender.take();
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.close();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct Control {
    requested: bool,
    active: Option<Recorder>,
    closing: Vec<Recorder>,
    error: Option<String>,
    last: Option<String>,
}
impl Control {
    pub fn requested(&self) -> bool {
        self.requested
    }
    pub fn new(requested: bool) -> Self {
        Self {
            requested,
            active: None,
            closing: vec![],
            error: None,
            last: None,
        }
    }
    pub fn toggle(&mut self) {
        self.requested = !self.requested;
        self.error = None;
        if !self.requested {
            self.leave();
        }
    }
    pub fn leave(&mut self) {
        if let Some(mut r) = self.active.take() {
            r.close();
            self.last = Some(r.id.clone());
            self.closing.push(r);
        }
    }
    pub fn record(&mut self, scope: Scope, batch: Batch) {
        self.poll();
        if !self.requested {
            return;
        }
        let changed = self.active.as_ref().is_some_and(|r| {
            r.scope.context != scope.context
                || r.scope.namespace != scope.namespace
                || r.scope.workload != scope.workload
                || r.scope.prometheus != scope.prometheus
        });
        if changed {
            self.leave();
        }
        if self.active.is_none() {
            match Recorder::start(scope) {
                Ok(r) => self.active = Some(r),
                Err(e) => {
                    self.error = Some(e.to_string());
                    self.requested = false;
                    return;
                }
            }
        }
        let sent = self
            .active
            .as_ref()
            .and_then(|r| r.sender.as_ref())
            .map(|tx| tx.try_send(batch));
        if !matches!(sent, Some(Ok(()))) {
            if let Some(r) = &self.active {
                r.failed.store(true, Ordering::SeqCst);
            }
            self.error =
                Some("dump 기록 중단 · 저장 큐가 가득 찼거나 저장소가 종료됨 (샘플 누락)".into());
            self.requested = false;
            self.leave();
        }
    }
    pub fn poll(&mut self) {
        let mut failed = None;
        if let Some(r) = &mut self.active {
            while let Ok(message) = r.messages.try_recv() {
                match message {
                    Ok(meta) => r.count = meta.points,
                    Err(e) => failed = Some(e),
                }
            }
        }
        for r in &mut self.closing {
            while let Ok(message) = r.messages.try_recv() {
                if let Err(e) = message {
                    failed = Some(e);
                }
            }
        }
        self.closing.retain_mut(|r| {
            let done = r.handle.as_ref().is_some_and(|h| h.is_finished());
            if done {
                if let Some(h) = r.handle.take() {
                    if h.join().is_err() {
                        failed = Some("dump 저장 스레드가 비정상 종료되었습니다".into());
                    }
                }
                // Drain after join as well: a final flush error can race the poll above.
                while let Ok(message) = r.messages.try_recv() {
                    if let Err(e) = message {
                        failed = Some(e);
                    }
                }
            }
            !done
        });
        if let Some(e) = failed {
            self.error = Some(e);
            self.requested = false;
            self.leave();
        }
    }
    pub fn status(&self) -> String {
        if let Some(error) = &self.error {
            return format!("dump 오류: {error}");
        }
        if let Some(r) = &self.active {
            return format!("● REC {} · {}행", r.id, r.count);
        }
        if self.requested {
            "○ dump 대기 · 대상 선택/다음 갱신부터 기록".into()
        } else if !self.closing.is_empty() {
            "dump 저장 마무리 중".into()
        } else if let Some(id) = &self.last {
            format!("dump 중지: {id}")
        } else {
            "dump OFF · d 시작".into()
        }
    }
    pub fn error(&mut self, scope: Scope, message: &str) {
        self.record(
            scope,
            Batch::new(vec![model::Point::error(model::error_kind(message))]),
        );
    }
    pub fn finish(&mut self) -> Result<()> {
        self.leave();
        for mut r in self.closing.drain(..) {
            if let Some(h) = r.handle.take() {
                if h.join().is_err() {
                    self.error = Some("dump 저장 스레드가 비정상 종료되었습니다".into());
                }
            }
            while let Ok(message) = r.messages.try_recv() {
                if let Err(e) = message {
                    self.error = Some(e);
                }
            }
        }
        if let Some(error) = &self.error {
            anyhow::bail!("{error}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_ids_are_unique() {
        assert_ne!(new_id(), new_id());
    }
    #[test]
    fn idle_recording_does_not_touch_disk() {
        let mut c = Control::new(false);
        c.toggle();
        assert!(c.status().contains("대기"));
        c.toggle();
        assert!(c.status().contains("OFF"));
    }
}
