use super::{
    data::{self, Cluster, Diagnostics, Discovery, Pod, Prometheus, Sample, Snapshot, Workload},
    debug, diagnostic,
};
use crate::command::{clean, policy_denied, Runner};
use anyhow::{bail, Result};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Sparkline, Wrap},
    Terminal,
};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, IsTerminal},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

#[path = "summary.rs"]
mod summary;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Summary,
    Nmt,
    Mappings,
    All,
}
impl DetailTab {
    fn title(self) -> &'static str {
        match self {
            Self::Summary => "1 요약",
            Self::Nmt => "2 NMT",
            Self::Mappings => "3 매핑 RSS",
            Self::All => "4 전체 수치",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Clusters,
    Prometheus,
    Namespaces,
    Workloads,
    Detail,
}

enum Action {
    Clusters,
    Prometheus(String),
    Namespaces(String),
    Workloads(String, String, Prometheus),
    Refresh {
        ctx: String,
        ns: String,
        prometheus: Prometheus,
        workload: Workload,
        deep: bool,
        known: Vec<String>,
        native: Arc<Mutex<debug::Collector>>,
        cluster_labels: Vec<String>,
    },
}
enum Reply {
    Clusters(Vec<Cluster>),
    Prometheus(Discovery<Prometheus>),
    Namespaces(Vec<String>),
    Workloads(Discovery<Workload>),
    Snapshot(Snapshot),
    Diagnostics(String, String, String, Box<Diagnostics>),
    Progress(String),
    Error(String),
    Done,
}
struct Job {
    receiver: Receiver<Reply>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}
impl Job {
    fn start(action: Action) -> Self {
        let (tx, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let r = Runner::new(cancel.clone());
        let handle = std::thread::spawn(move || {
            let result: Result<()> = (|| {
                match action {
                    Action::Clusters => {
                        let _ = tx.send(Reply::Clusters(data::clusters(&r)?));
                    }
                    Action::Prometheus(ctx) => {
                        let _ = tx.send(Reply::Prometheus(data::prometheuses(&r, &ctx)?));
                    }
                    Action::Namespaces(ctx) => {
                        let _ = tx.send(Reply::Namespaces(data::namespaces(&r, &ctx)?));
                    }
                    Action::Workloads(ctx, ns, p) => {
                        let _ = tx.send(Reply::Workloads(data::workloads(&r, &ctx, &ns, &p)?));
                    }
                    Action::Refresh {
                        ctx,
                        ns,
                        prometheus,
                        workload,
                        deep,
                        known,
                        native,
                        cluster_labels,
                    } => {
                        let snapshot =
                            data::snapshot(&r, &ctx, &ns, &prometheus, &workload, cluster_labels)?;
                        let pods = snapshot.pods.clone();
                        native.lock().unwrap().retain(&ctx, &ns, &pods);
                        let _ = tx.send(Reply::Snapshot(snapshot));
                        for pod in pods {
                            for container in pod.containers.iter().filter(|c| c.running) {
                                if r.cancel.load(Ordering::SeqCst) {
                                    return Ok(());
                                }
                                let _ = tx.send(Reply::Progress(format!(
                                    "exec · {} / {}",
                                    pod.name, container.name
                                )));
                                let full = deep || !known.contains(&container.id);
                                let mut d = diagnostic::collect(
                                    &r,
                                    &ctx,
                                    &ns,
                                    &pod.name,
                                    &container.name,
                                    full && !native.lock().unwrap().enabled(),
                                );
                                if d.error.is_none() {
                                    let version = pod
                                        .samples
                                        .iter()
                                        .find(|s| {
                                            s.metric() == "jvm_info"
                                                && (data::container_label(s).is_empty()
                                                    || data::container_label(s) == container.name)
                                        })
                                        .map(|s| s.label("version"));
                                    native.lock().unwrap().collect(
                                        &r,
                                        debug::Target {
                                            ctx: &ctx,
                                            ns: &ns,
                                            pod: &pod.name,
                                            container: &container.name,
                                            id: &container.id,
                                            version,
                                        },
                                        full,
                                        &mut d,
                                    );
                                } else if native.lock().unwrap().enabled() {
                                    d.native = Some(super::native::Snapshot {
                                        sampled_at_ms: super::native::millis(),
                                        finished_at_ms: super::native::millis(),
                                        nmt_status: "app_exec_failed".into(),
                                        smaps_status: "unavailable".into(),
                                        attribution_status: "unavailable".into(),
                                        ..super::native::Snapshot::default()
                                    });
                                }
                                let denied = d.error.as_ref().is_some_and(|e| policy_denied(e));
                                let _ = tx.send(Reply::Diagnostics(
                                    pod.name.clone(),
                                    container.name.clone(),
                                    container.id.clone(),
                                    Box::new(d),
                                ));
                                if denied {
                                    bail!("정책 접근 거부 · 추가 조회를 중단했습니다");
                                }
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                let _ = tx.send(Reply::Error(format!("{e:#}")));
            }
            let _ = tx.send(Reply::Done);
        });
        Self {
            receiver,
            cancel,
            handle: Some(handle),
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Model {
    stage: Stage,
    clusters: Vec<Cluster>,
    prometheuses: Vec<Prometheus>,
    namespaces: Vec<String>,
    workloads: Vec<Workload>,
    context: String,
    prometheus: Option<Prometheus>,
    namespace: String,
    workload: Option<Workload>,
    snapshot: Option<Snapshot>,
    selected: usize,
    filter: String,
    editing: bool,
    scroll: u16,
    error: Option<String>,
    notices: Vec<String>,
    status: String,
    job: Option<Job>,
    next_refresh: Instant,
    history: VecDeque<u64>,
    policy_stopped: bool,
    recording: crate::dump::Control,
    dump_tick_snapshot: bool,
    dump_tick_error: Option<String>,
    native: Arc<Mutex<debug::Collector>>,
    cluster_labels: Vec<String>,
    detail_tab: DetailTab,
    focus: usize,
}
impl Model {
    fn new(dump: bool, native: debug::Options, cluster_labels: Vec<String>) -> Self {
        let mut model = Self::empty(dump);
        model.native = Arc::new(Mutex::new(debug::Collector::new(native)));
        model.cluster_labels = cluster_labels;
        model.job = Some(Job::start(Action::Clusters));
        model
    }
    fn empty(record: bool) -> Self {
        Self {
            stage: Stage::Clusters,
            clusters: vec![],
            prometheuses: vec![],
            namespaces: vec![],
            workloads: vec![],
            context: String::new(),
            prometheus: None,
            namespace: String::new(),
            workload: None,
            snapshot: None,
            selected: 0,
            filter: String::new(),
            editing: false,
            scroll: 0,
            error: None,
            notices: vec![],
            status: String::new(),
            job: None,
            next_refresh: Instant::now(),
            history: VecDeque::new(),
            policy_stopped: false,
            recording: crate::dump::Control::new(record),
            dump_tick_snapshot: false,
            dump_tick_error: None,
            native: Arc::new(Mutex::new(debug::Collector::new(debug::Options {
                image: String::new(),
                enabled: false,
            }))),
            cluster_labels: vec![],
            detail_tab: DetailTab::Summary,
            focus: 0,
        }
    }
    fn labels(&self) -> Vec<String> {
        match self.stage {
            Stage::Clusters => self
                .clusters
                .iter()
                .map(|c| {
                    format!(
                        "{}{}  ·  {}",
                        if c.current { "● " } else { "  " },
                        c.context,
                        c.cluster
                    )
                })
                .collect(),
            Stage::Prometheus => self.prometheuses.iter().map(Prometheus::label).collect(),
            Stage::Namespaces => self.namespaces.clone(),
            Stage::Workloads => self
                .workloads
                .iter()
                .map(|w| format!("{} / {}  ·  {} Pods", w.kind, w.name, w.pod_names.len()))
                .collect(),
            Stage::Detail => vec![],
        }
    }
    fn visible(&self) -> Vec<(usize, String)> {
        let filter = self.filter.to_lowercase();
        self.labels()
            .into_iter()
            .enumerate()
            .filter(|(_, s)| s.to_lowercase().contains(&filter))
            .collect()
    }
    fn launch(&mut self, action: Action, status: &str) {
        self.job.take();
        self.error = None;
        self.status = status.into();
        self.job = Some(Job::start(action));
    }
    fn switch(&mut self, stage: Stage) {
        self.stage = stage;
        self.selected = 0;
        self.filter.clear();
        self.editing = false;
        self.scroll = 0;
        self.error = None;
        self.notices.clear();
        if stage == Stage::Detail {
            self.detail_tab = DetailTab::Summary;
            self.focus = 0;
        }
    }
    fn refresh(&mut self, deep: bool) {
        if self.job.is_some() || self.policy_stopped {
            return;
        }
        if self.stage == Stage::Detail {
            self.dump_tick_snapshot = false;
            self.dump_tick_error = None;
        }
        let action = match self.stage {
            Stage::Clusters => Action::Clusters,
            Stage::Prometheus => Action::Prometheus(self.context.clone()),
            Stage::Namespaces => Action::Namespaces(self.context.clone()),
            Stage::Workloads => Action::Workloads(
                self.context.clone(),
                self.namespace.clone(),
                self.prometheus.clone().unwrap(),
            ),
            Stage::Detail => Action::Refresh {
                ctx: self.context.clone(),
                ns: self.namespace.clone(),
                prometheus: self.prometheus.clone().unwrap(),
                workload: self.workload.clone().unwrap(),
                deep,
                known: self
                    .snapshot
                    .iter()
                    .flat_map(|s| &s.pods)
                    .flat_map(|p| &p.containers)
                    .filter(|c| c.diagnostics.deep_at.is_some())
                    .map(|c| c.id.clone())
                    .collect(),
                native: self.native.clone(),
                cluster_labels: self.cluster_labels.clone(),
            },
        };
        self.launch(action, "조회 중");
    }
    fn enter(&mut self) {
        if self.job.is_some() || self.policy_stopped {
            return;
        }
        let Some((index, _)) = self.visible().get(self.selected).cloned() else {
            return;
        };
        match self.stage {
            Stage::Clusters => {
                self.context = self.clusters[index].context.clone();
                self.prometheus = None;
                self.switch(Stage::Prometheus);
                self.refresh(false);
            }
            Stage::Prometheus => {
                self.prometheus = Some(self.prometheuses[index].clone());
                self.switch(Stage::Namespaces);
                self.refresh(false);
            }
            Stage::Namespaces => {
                self.namespace = self.namespaces[index].clone();
                self.switch(Stage::Workloads);
                self.refresh(false);
            }
            Stage::Workloads => {
                self.workload = Some(self.workloads[index].clone());
                self.snapshot = None;
                self.history.clear();
                self.switch(Stage::Detail);
                self.refresh(true);
            }
            Stage::Detail => {}
        }
    }
    fn back(&mut self) {
        self.finish_dump_tick(true);
        self.recording.leave();
        self.job.take();
        self.native.lock().unwrap().clear();
        self.switch(match self.stage {
            Stage::Detail => Stage::Workloads,
            Stage::Workloads => Stage::Namespaces,
            Stage::Namespaces => Stage::Prometheus,
            _ => Stage::Clusters,
        });
    }
    fn apply(&mut self, reply: Reply) -> bool {
        match reply {
            Reply::Clusters(v) => {
                self.clusters = v;
            }
            Reply::Prometheus(d) => {
                self.prometheuses = d.items;
                self.notices = d.warnings;
                if self.prometheuses.is_empty() {
                    self.error=Some("Prometheus Query API를 사용할 수 있는 Service가 없습니다. 서비스 목록 권한·서비스 라벨/포트·services/proxy 권한을 확인하세요.".into());
                }
            }
            Reply::Namespaces(v) => {
                self.namespaces = v;
            }
            Reply::Workloads(d) => {
                self.workloads = d.items;
                self.notices = d.warnings;
                if self.workloads.is_empty() {
                    self.error=Some("이 namespace에 현재 Pod 메모리 지표가 수집되는 Deployment/Rollout이 없습니다. Prometheus의 namespace·pod 라벨과 조회 권한을 확인하세요.".into());
                }
            }
            Reply::Snapshot(mut s) => {
                self.dump_tick_snapshot = true;
                if let Some(old) = &self.snapshot {
                    for p in &mut s.pods {
                        for c in &mut p.containers {
                            if let Some(prev) =
                                old.pods.iter().find(|o| o.name == p.name).and_then(|o| {
                                    o.containers
                                        .iter()
                                        .find(|o| o.name == c.name && o.id == c.id)
                                })
                            {
                                c.diagnostics = prev.diagnostics.clone();
                            }
                        }
                    }
                }
                let values: Vec<_> = s
                    .pods
                    .iter()
                    .flat_map(|p| {
                        p.containers.iter().filter_map(|c| {
                            container_metric(p, &c.name, "container_memory_working_set_bytes")
                        })
                    })
                    .collect();
                if !values.is_empty() {
                    self.history
                        .push_back((values.iter().sum::<f64>() / 1048576.0) as u64);
                    if self.history.len() > 120 {
                        self.history.pop_front();
                    }
                }
                self.snapshot = Some(s);
            }
            Reply::Diagnostics(pod, container, id, mut d) => {
                if let Some(c) = self
                    .snapshot
                    .as_mut()
                    .and_then(|s| s.pods.iter_mut().find(|p| p.name == pod))
                    .and_then(|p| {
                        p.containers
                            .iter_mut()
                            .find(|c| c.name == container && c.id == id)
                    })
                {
                    if d.deep_at.is_none() {
                        d.deep = c.diagnostics.deep.clone();
                        d.deep_at = c.diagnostics.deep_at;
                    }
                    // Never keep old lightweight data after an exec failure.
                    c.diagnostics = *d;
                }
            }
            Reply::Progress(status) => self.status = status,
            Reply::Error(e) => {
                if self.stage == Stage::Detail {
                    self.dump_tick_error = Some(e.clone());
                }
                self.policy_stopped = policy_denied(&e) || e.contains("정책 접근 거부");
                self.error = Some(clean(&e));
            }
            Reply::Done => {
                if self.stage == Stage::Detail {
                    self.finish_dump_tick(false);
                }
                self.next_refresh = Instant::now() + Duration::from_secs(5);
                return true;
            }
        }
        false
    }
    fn finish_dump_tick(&mut self, interrupted: bool) {
        if !self.dump_tick_snapshot && self.dump_tick_error.is_none() {
            return;
        }
        let scope = self.scope();
        let mut batch = if self.dump_tick_snapshot {
            self.snapshot
                .as_ref()
                .map(|s| crate::dump::capture::memory(&scope, s))
                .unwrap_or_else(|| crate::dump::model::Batch::new(vec![]))
        } else {
            let mut points = vec![];
            if let Some(snapshot) = &self.snapshot {
                for pod in &snapshot.pods {
                    for c in &pod.containers {
                        let mut p = crate::dump::model::Point::gauge("_target", None, "event");
                        p.namespace = scope.namespace.clone();
                        p.pod = pod.name.clone();
                        p.container = c.name.clone();
                        p.container_id = c.id.clone();
                        p.node = pod.node.clone();
                        points.push(p);
                    }
                }
            }
            crate::dump::model::Batch::new(points)
        };
        if let Some(error) = self.dump_tick_error.take() {
            batch.points.push(crate::dump::model::Point::error(
                crate::dump::model::error_kind(&error),
            ));
        }
        if interrupted {
            batch
                .points
                .push(crate::dump::model::Point::error("tick_interrupted"));
        }
        self.dump_tick_snapshot = false;
        self.recording.record(scope, batch);
    }
    fn scope(&self) -> crate::dump::model::Scope {
        crate::dump::model::Scope {
            mode: "memory".into(),
            context: self.context.clone(),
            prometheus: self
                .prometheus
                .as_ref()
                .map(Prometheus::label)
                .unwrap_or_default(),
            namespace: self.namespace.clone(),
            workload: self
                .workload
                .as_ref()
                .map(|w| format!("{}/{}", w.kind, w.name))
                .unwrap_or_default(),
        }
    }
    fn poll(&mut self) {
        let mut done = false;
        loop {
            let reply = self.job.as_ref().map(|j| j.receiver.try_recv());
            match reply {
                Some(Ok(reply)) => {
                    done |= self.apply(reply);
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    if !done {
                        self.error = Some("조회 작업이 예기치 않게 종료되었습니다".into());
                        done = true;
                    }
                    break;
                }
                _ => break,
            }
        }
        if done {
            self.job.take();
            self.status.clear();
            self.selected = self.selected.min(self.visible().len().saturating_sub(1));
            if self.stage == Stage::Prometheus
                && self.prometheuses.len() == 1
                && self.error.is_none()
            {
                // Discovery warnings remain visible after an automatic single-service choice.
                let notices = self.notices.clone();
                self.enter();
                self.notices = notices;
            }
        }
        if self.stage == Stage::Detail
            && self.job.is_none()
            && Instant::now() >= self.next_refresh
            && !self.policy_stopped
        {
            self.refresh(false);
        }
    }
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

pub fn run(
    cancel: Arc<AtomicBool>,
    dump: bool,
    native: debug::Options,
    cluster_labels: Vec<String>,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("penguin k8s memory는 대화형 터미널(TTY)에서 실행하세요");
    }
    enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut model = Model::new(dump, native, cluster_labels);
    let mut previous_view = None;
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        model.poll();
        model.recording.poll();
        render_frame(
            &mut terminal,
            &mut model,
            start.elapsed(),
            &mut previous_view,
        )?;
        if !event::poll(Duration::from_millis(80))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            break;
        }
        if model.editing {
            match key.code {
                KeyCode::Esc => {
                    model.editing = false;
                    model.filter.clear();
                    model.selected = 0;
                }
                KeyCode::Enter => model.editing = false,
                KeyCode::Backspace => {
                    model.filter.pop();
                    model.selected = 0;
                }
                KeyCode::Char(c) => {
                    model.filter.push(c);
                    model.selected = 0;
                }
                _ => {}
            }
            continue;
        }
        match key.code {
            KeyCode::Char('q') => break,
            KeyCode::Esc | KeyCode::Backspace => {
                if model.stage == Stage::Clusters {
                    break;
                }
                model.back();
            }
            KeyCode::Enter => model.enter(),
            KeyCode::Char('/') if model.stage != Stage::Detail => {
                model.editing = true;
            }
            KeyCode::Char('r') => model.refresh(false),
            KeyCode::Char('D') if model.stage == Stage::Detail => model.refresh(true),
            KeyCode::Char(c @ '1'..='4') if model.stage == Stage::Detail => {
                model.detail_tab = match c {
                    '1' => DetailTab::Summary,
                    '2' => DetailTab::Nmt,
                    '3' => DetailTab::Mappings,
                    _ => DetailTab::All,
                };
                model.scroll = 0;
            }
            KeyCode::Tab | KeyCode::BackTab if model.stage == Stage::Detail => {
                let count = summary::targets(&model).len();
                if count > 0 {
                    let step = if key.code == KeyCode::BackTab {
                        count - 1
                    } else {
                        1
                    };
                    model.focus = (model.focus + step) % count;
                    model.scroll = 0;
                }
            }
            KeyCode::Char('d') if model.stage == Stage::Detail => {
                // Commit an in-flight partial tick before stopping. Starting in
                // the middle of a refresh waits for Done instead of splitting it.
                if model.recording.requested() {
                    model.finish_dump_tick(true);
                }
                model.recording.toggle();
                if model.job.is_none() {
                    if let Some(s) = &model.snapshot {
                        model.recording.record(
                            model.scope(),
                            crate::dump::capture::memory(&model.scope(), s),
                        );
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if model.stage == Stage::Detail {
                    model.scroll = model.scroll.saturating_sub(1);
                } else {
                    model.selected = model.selected.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if model.stage == Stage::Detail {
                    model.scroll = model.scroll.saturating_add(1);
                } else {
                    model.selected =
                        (model.selected + 1).min(model.visible().len().saturating_sub(1));
                }
            }
            KeyCode::PageDown => model.scroll = model.scroll.saturating_add(15),
            KeyCode::PageUp => model.scroll = model.scroll.saturating_sub(15),
            KeyCode::Home => {
                model.scroll = 0;
                model.selected = 0;
            }
            KeyCode::End => {
                if model.stage == Stage::Detail {
                    model.scroll = u16::MAX;
                } else {
                    model.selected = model.visible().len().saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    model.finish_dump_tick(true);
    model.job.take();
    let saved = model.recording.finish();
    drop(model); // Cancel and reap kubectl children before restoring the terminal.
    saved?;
    Ok(())
}

fn render_frame<B: Backend>(
    terminal: &mut Terminal<B>,
    model: &mut Model,
    elapsed: Duration,
    previous: &mut Option<(Stage, u16, DetailTab, usize)>,
) -> Result<()> {
    let view = (model.stage, model.scroll, model.detail_tab, model.focus);
    if *previous != Some(view) {
        // Erase the physical terminal and invalidate Ratatui's previous buffer
        // when moving the viewport. A logical Clear widget alone does not erase
        // stale cells left by a terminal's wide-character/diff rendering.
        terminal.clear()?;
    }
    terminal.draw(|frame| draw(frame, model, elapsed))?;
    // draw() clamps the scroll position after wrapping to the current width.
    *previous = Some((model.stage, model.scroll, model.detail_tab, model.focus));
    Ok(())
}

fn draw(f: &mut ratatui::Frame<'_>, m: &mut Model, elapsed: Duration) {
    let detail = m.stage == Stage::Detail;
    let compact = f.area().height < 16;
    let areas = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(if detail && !compact && m.detail_tab == DetailTab::All {
            4
        } else {
            0
        }),
        Constraint::Length(if compact { 2 } else { 4 }),
    ])
    .split(f.area());
    let title = match m.stage {
        Stage::Clusters => "1. Kubernetes context 선택",
        Stage::Prometheus => "2. Prometheus 선택",
        Stage::Namespaces => "3. Namespace 선택",
        Stage::Workloads => "4. 수집 중인 Deployment / Rollout 선택",
        Stage::Detail => "5. 앱 메모리 분석",
    };
    let path = format!(
        "{}  ›  {}  ›  {}",
        if m.context.is_empty() {
            "context"
        } else {
            &m.context
        },
        m.prometheus
            .as_ref()
            .map(Prometheus::label)
            .unwrap_or_else(|| "Prometheus".into()),
        if m.namespace.is_empty() {
            "namespace"
        } else {
            &m.namespace
        }
    );
    f.render_widget(
        Paragraph::new(clean(&path)).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("🐧 penguin k8s memory · {title}")),
        ),
        areas[0],
    );
    if detail {
        if m.detail_tab == DetailTab::Summary {
            summary::draw(f, m, areas[1]);
        } else {
            let lines = match m.detail_tab {
                DetailTab::Nmt => summary::nmt_lines(m),
                DetailTab::Mappings => summary::mapping_lines(m),
                _ => detail_lines(m),
            };
            // Clamp by rendered line count so small terminals and End do not leave a blank screen.
            let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
            let count = paragraph.line_count(areas[1].width.saturating_sub(2));
            m.scroll = m.scroll.min(
                count
                    .saturating_sub(areas[1].height.saturating_sub(2) as usize)
                    .min(u16::MAX as usize) as u16,
            );
            f.render_widget(
                paragraph.scroll((m.scroll, 0)).block(
                    Block::default().borders(Borders::ALL).title(format!(
                        "{} · 1 요약 / 2 NMT / 3 매핑 / 4 전체 · Tab 대상",
                        m.detail_tab.title()
                    )),
                ),
                areas[1],
            );
        }
        let history: Vec<_> = m.history.iter().copied().collect();
        if !compact && m.detail_tab == DetailTab::All {
            f.render_widget(
                Sparkline::default()
                    .block(Block::default().borders(Borders::ALL).title(
                        "관측 시작 후 전체 컨테이너 Working set 합계 · MiB (미수집 컨테이너 제외)",
                    ))
                    .data(&history)
                    .style(Style::default().fg(Color::Cyan)),
                areas[2],
            );
        }
    } else {
        let visible = m.visible();
        let items: Vec<_> = visible
            .iter()
            .map(|(_, s)| ListItem::new(clean(s)))
            .collect();
        let mut state =
            ListState::default().with_selected((!items.is_empty()).then_some(m.selected));
        let title = if m.filter.is_empty() {
            "↑↓ 선택 · Enter 확인 · / 검색".into()
        } else {
            format!("검색{}: {}", if m.editing { " 중" } else { "" }, m.filter)
        };
        f.render_stateful_widget(
            List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("› "),
            areas[1],
            &mut state,
        );
    }
    let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let status = if let Some(error) = &m.error {
        format!(
            "오류 · {}{}",
            if m.snapshot.is_some() {
                "이전 조회 결과를 표시 중 · "
            } else {
                ""
            },
            clean(error)
        )
    } else if m.job.is_some() {
        format!(
            "{} {}",
            spinner[(elapsed.as_millis() / 100) as usize % 10],
            m.status
        )
    } else if !m.notices.is_empty() {
        clean(&m.notices.join(" | "))
    } else if detail {
        "5초 자동 갱신 · Prometheus scrape 주기에 따라 값이 유지될 수 있습니다".into()
    } else {
        "로컬 kubeconfig의 context와 namespace 설정을 변경하지 않습니다".into()
    };
    let keys = if detail {
        "Tab 대상 · ↑↓ 스크롤 · r 갱신 · D 추가 진단 · d dump · Esc 이전 · q 종료"
    } else {
        "Enter 선택 · / 검색 · r 재조회 · Esc 이전 · q 종료"
    };
    f.render_widget(
        Paragraph::new(format!(
            "{status}\n{}\n{keys}",
            clean(&m.recording.status())
        ))
        .style(Style::default().fg(if m.error.is_some() {
            Color::LightRed
        } else {
            Color::Gray
        }))
        .wrap(Wrap { trim: false }),
        areas[3],
    );
}

/// Sum distinct memory pools, deduplicating replicated scrape jobs via max.
fn metric_sum(samples: &[Sample], metric: &str, filters: &[(&str, &str)]) -> Option<f64> {
    let mut pools = BTreeMap::<(String, String, String, String), f64>::new();
    for s in samples.iter().filter(|s| {
        s.metric() == metric && s.value >= 0.0 && filters.iter().all(|(k, v)| s.label(k) == *v)
    }) {
        let key = (
            s.label("area").into(),
            s.label("id").into(),
            s.label("state").into(),
            data::container_label(s).into(),
        );
        pools
            .entry(key)
            .and_modify(|v| *v = v.max(s.value))
            .or_insert(s.value);
    }
    (!pools.is_empty()).then(|| pools.values().sum())
}

fn container_metric(pod: &Pod, container: &str, metric: &str) -> Option<f64> {
    // Never include the pod cgroup or pause/init-container series.
    let current_id = pod
        .containers
        .iter()
        .find(|c| c.name == container)
        .and_then(|c| c.id.split_once("://").map(|(_, id)| id))
        .filter(|id| !id.is_empty());
    pod.samples
        .iter()
        .filter(|s| {
            s.metric() == metric
                && data::container_label(s) == container
                && s.value >= 0.0
                && current_id
                    .is_none_or(|id| !s.label("id").starts_with('/') || s.label("id").contains(id))
        })
        .map(|s| s.value)
        .reduce(f64::max)
}

fn bytes(n: Option<f64>) -> String {
    match n {
        Some(n) if n >= 0.0 && n.is_finite() => format!("{:.1} MiB", n / 1048576.0),
        _ => "—".into(),
    }
}
fn number(n: Option<f64>) -> String {
    n.map(|n| format!("{n:.0}")).unwrap_or_else(|| "—".into())
}
fn signed_bytes(n: Option<f64>) -> String {
    n.filter(|v| v.is_finite())
        .map(|v| format!("{:+.1} MiB", v / 1048576.0))
        .unwrap_or_else(|| "—".into())
}
fn percent(value: Option<f64>, limit: Option<f64>) -> String {
    match (value, limit) {
        (Some(v), Some(l)) if l > 0.0 => format!("{:.1}%", 100.0 * v / l),
        _ => "—".into(),
    }
}
fn age(t: SystemTime) -> String {
    format!(
        "{}초 전",
        SystemTime::now()
            .duration_since(t)
            .unwrap_or_default()
            .as_secs()
    )
}
fn row(label: &str, value: impl Into<String>) -> Line<'static> {
    Line::from(format!("  {label:<24} {}", value.into()))
}
fn heading(text: impl Into<String>) -> Line<'static> {
    Line::styled(
        text.into(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
}

fn detail_lines(m: &Model) -> Vec<Line<'static>> {
    let mut lines = vec![];
    if let Some(w) = &m.workload {
        lines.push(heading(format!("{} / {}", w.kind, w.name)));
    }
    let Some(s) = &m.snapshot else {
        lines.push(Line::from("Pod・Prometheus 지표를 조회하고 있습니다…"));
        return lines;
    };
    lines.push(Line::from(format!(
        "API 조회: {} · {} Pods · exec 자동 실행 · 누락된 지표는 0으로 간주하지 않습니다",
        age(s.at),
        s.pods.len()
    )));
    for warning in &s.warnings {
        lines.push(Line::styled(
            clean(warning),
            Style::default().fg(Color::Yellow),
        ));
    }
    if s.pods.is_empty() {
        lines.push(Line::from("현재 앱 소유의 Pod가 없습니다."));
    }
    for pod in &s.pods {
        lines.push(Line::from(""));
        lines.push(heading(format!(
            "{} · {}{} · {}",
            pod.name,
            pod.phase,
            if pod.deleting { " / Terminating" } else { "" },
            pod.node
        )));
        let newest = pod.samples.iter().map(|s| s.time).reduce(f64::max);
        let oldest = pod.samples.iter().map(|s| s.time).reduce(f64::min);
        lines.push(row(
            "Prometheus 샘플 경과",
            match (oldest, newest) {
                (Some(o), Some(n)) => format!(
                    "최신 {:.0}초 / 최장 {:.0}초",
                    (data::epoch_now() - n).max(0.0),
                    (data::epoch_now() - o).max(0.0)
                ),
                _ => "미수집".into(),
            },
        ));
        for c in &pod.containers {
            lines.push(heading(format!(
                "  Container: {} · {} · 재시작 {}회 {}",
                c.name,
                if c.running { "Running" } else { "Not running" },
                c.restarts,
                c.last_reason
            )));
            let ws = container_metric(pod, &c.name, "container_memory_working_set_bytes");
            let rss = container_metric(pod, &c.name, "container_memory_rss");
            let usage = container_metric(pod, &c.name, "container_memory_usage_bytes");
            lines.push(row(
                "Memory request / limit",
                format!("{} / {}", bytes(c.request), bytes(c.limit)),
            ));
            lines.push(row(
                "Working set / limit",
                format!(
                    "{} / {}  ({})",
                    bytes(ws),
                    bytes(c.limit),
                    percent(ws, c.limit)
                ),
            ));
            lines.push(row("cgroup RSS", bytes(rss)));
            lines.push(row("Usage (캐시 포함)", bytes(usage)));
            lines.push(row(
                "File cache",
                bytes(container_metric(pod, &c.name, "container_memory_cache")),
            ));
            lines.push(row(
                "Active / inactive file",
                format!(
                    "{} / {}",
                    bytes(container_metric(
                        pod,
                        &c.name,
                        "container_memory_total_active_file_bytes"
                    )),
                    bytes(container_metric(
                        pod,
                        &c.name,
                        "container_memory_total_inactive_file_bytes"
                    ))
                ),
            ));
            lines.push(row(
                "Swap",
                bytes(container_metric(pod, &c.name, "container_memory_swap")),
            ));
            lines.push(row(
                "OS threads / processes",
                format!(
                    "{} / {}",
                    number(container_metric(pod, &c.name, "container_threads")),
                    number(container_metric(pod, &c.name, "container_processes"))
                ),
            ));
            lines.push(row(
                "OOM events (누적)",
                number(container_metric(pod, &c.name, "container_oom_events_total")),
            ));
            lines.push(row(
                "CPU request / limit",
                format!(
                    "{} / {}",
                    if c.cpu_request.is_empty() {
                        "미설정"
                    } else {
                        &c.cpu_request
                    },
                    if c.cpu_limit.is_empty() {
                        "미설정"
                    } else {
                        &c.cpu_limit
                    }
                ),
            ));
            if !c.flags.is_empty() {
                lines.push(row("선언 JVM flags", c.flags.join(" ")));
            }
            if ws
                .zip(c.limit)
                .is_some_and(|(v, l)| l > 0.0 && v / l >= 0.85)
            {
                lines.push(Line::styled("  주의: Working set이 limit의 85% 이상입니다. 캐시와 RSS, 네이티브 영역을 함께 확인하세요.",Style::default().fg(Color::Yellow)));
            }
        }
        // JVM metrics without container labels belong to the Pod; do not guess their container.
        let mut groups = BTreeMap::<String, Vec<Sample>>::new();
        for sample in &pod.samples {
            if !sample.metric().starts_with("container_") {
                groups
                    .entry(data::container_label(sample).to_string())
                    .or_default()
                    .push(sample.clone());
            }
        }
        if groups.is_empty() {
            lines.push(Line::from(
                "  앱/JVM 상세 지표 미수집 · 컨테이너 지표와 exec 결과만 표시",
            ));
        }
        for (container, samples) in groups {
            let scope = if container.is_empty() {
                "Pod 단위 · container 라벨 없음".to_string()
            } else {
                format!("Container: {container}")
            };
            lines.push(heading(format!("  Runtime · {scope}")));
            if container.is_empty() && ambiguous_jvms(&samples) {
                lines.push(Line::styled("  여러 JVM instance가 같은 pool 지표를 내보내지만 container 라벨이 없습니다. 잘못 합산하지 않도록 런타임 상세를 생략합니다.", Style::default().fg(Color::Yellow)));
                continue;
            }
            if let Some(info) = samples.iter().find(|s| s.metric() == "jvm_info") {
                lines.push(row(
                    "JVM",
                    format!("{} {}", info.label("vendor"), info.label("version")),
                ));
            }
            let has_jvm = samples.iter().any(|s| s.metric().starts_with("jvm_"));
            if has_jvm {
                let used = metric_sum(&samples, "jvm_memory_used_bytes", &[("area", "heap")]);
                let committed =
                    metric_sum(&samples, "jvm_memory_committed_bytes", &[("area", "heap")]);
                let max = metric_sum(&samples, "jvm_memory_max_bytes", &[("area", "heap")]);
                let nonheap = metric_sum(
                    &samples,
                    "jvm_memory_committed_bytes",
                    &[("area", "nonheap")],
                );
                let direct = metric_sum(
                    &samples,
                    "jvm_buffer_memory_used_bytes",
                    &[("id", "direct")],
                );
                lines.push(row(
                    "Heap used / committed / max",
                    format!("{} / {} / {}", bytes(used), bytes(committed), bytes(max)),
                ));
                lines.push(row(
                    "Non-heap used / committed",
                    format!(
                        "{} / {}",
                        bytes(metric_sum(
                            &samples,
                            "jvm_memory_used_bytes",
                            &[("area", "nonheap")]
                        )),
                        bytes(nonheap)
                    ),
                ));
                let pools: BTreeMap<_, _> = samples
                    .iter()
                    .filter(|s| s.metric() == "jvm_memory_used_bytes")
                    .map(|s| ((s.label("area").to_string(), s.label("id").to_string()), ()))
                    .collect();
                for ((area, id), _) in pools {
                    lines.push(row(
                        &format!("  {area}/{id}"),
                        format!(
                            "used {} · committed {} · max {}",
                            bytes(metric_sum(
                                &samples,
                                "jvm_memory_used_bytes",
                                &[("area", &area), ("id", &id)]
                            )),
                            bytes(metric_sum(
                                &samples,
                                "jvm_memory_committed_bytes",
                                &[("area", &area), ("id", &id)]
                            )),
                            bytes(metric_sum(
                                &samples,
                                "jvm_memory_max_bytes",
                                &[("area", &area), ("id", &id)]
                            ))
                        ),
                    ));
                }
                for id in ["direct", "mapped"] {
                    lines.push(row(
                        &format!("{id} buffer"),
                        format!(
                            "used {} · capacity {} · count {}",
                            bytes(metric_sum(
                                &samples,
                                "jvm_buffer_memory_used_bytes",
                                &[("id", id)]
                            )),
                            bytes(metric_sum(
                                &samples,
                                "jvm_buffer_total_capacity_bytes",
                                &[("id", id)]
                            )),
                            number(metric_sum(
                                &samples,
                                "jvm_buffer_count_buffers",
                                &[("id", id)]
                            ))
                        ),
                    ));
                }
                lines.push(row(
                    "Java live/daemon/peak",
                    format!(
                        "{} / {} / {}",
                        number(metric_sum(&samples, "jvm_threads_live_threads", &[])),
                        number(metric_sum(&samples, "jvm_threads_daemon_threads", &[])),
                        number(metric_sum(&samples, "jvm_threads_peak_threads", &[]))
                    ),
                ));
                for state in ["runnable", "waiting", "timed-waiting", "blocked"] {
                    lines.push(row(
                        &format!("  threads/{state}"),
                        number(metric_sum(
                            &samples,
                            "jvm_threads_states_threads",
                            &[("state", state)],
                        )),
                    ));
                }
                lines.push(row(
                    "JVM 인식 CPU",
                    number(metric_sum(&samples, "system_cpu_count", &[])),
                ));
                lines.push(row(
                    "GC live / max data",
                    format!(
                        "{} / {}",
                        bytes(metric_sum(&samples, "jvm_gc_live_data_size_bytes", &[])),
                        bytes(metric_sum(&samples, "jvm_gc_max_data_size_bytes", &[]))
                    ),
                ));
                // This is a comparison of different accounting domains, not a measured native total.
                let target = if container.is_empty() && pod.containers.len() == 1 {
                    Some(&pod.containers[0].name)
                } else if container.is_empty() {
                    None
                } else {
                    Some(&container)
                };
                if let Some(rss) =
                    target.and_then(|c| container_metric(pod, c, "container_memory_rss"))
                {
                    if let (Some(heap), Some(nonheap), Some(direct)) = (committed, nonheap, direct)
                    {
                        let gap = rss - heap - nonheap - direct;
                        lines.push(row(
                            "RSS와 JVM 지표의 차이",
                            format!(
                                "{} (RSS − heap committed − non-heap committed − direct used)",
                                bytes((gap >= 0.0).then_some(gap))
                            ),
                        ));
                        lines.push(Line::from("  위 차이는 네이티브 실측값이 아닙니다. committed와 RSS의 기준 차이, 스택·GC·APM·allocator 등이 섞입니다."));
                    }
                }
            }
            for (label, metric) in [
                ("Process RSS", "process_resident_memory_bytes"),
                ("Process virtual (RSS 아님)", "process_virtual_memory_bytes"),
                ("Go heap alloc", "go_memstats_alloc_bytes"),
                ("Go heap in-use", "go_memstats_heap_inuse_bytes"),
            ] {
                if let Some(value) = metric_sum(&samples, metric, &[]) {
                    lines.push(row(label, bytes(Some(value))));
                }
            }
        }
        for c in &pod.containers {
            let d = &c.diagnostics;
            lines.push(heading(format!(
                "  exec · {} · {}",
                c.name,
                d.light_at.map(age).unwrap_or_else(|| "미조회".into())
            )));
            if let Some(error) = &d.error {
                lines.push(Line::styled(
                    clean(error),
                    Style::default().fg(Color::Yellow),
                ));
            } else if d.lightweight.is_empty() {
                lines.push(Line::from(if c.running {
                    "  진단 대기 중"
                } else {
                    "  실행 중이 아닌 컨테이너"
                }));
            }
            for line in d.lightweight.lines() {
                lines.push(Line::from(format!("  {}", clean(line))));
            }
            if let Some(n) = &d.native {
                lines.push(heading(format!(
                    "  임시 JDK · {} · NMT {} / smaps {}",
                    n.debug_container, n.nmt_status, n.smaps_status
                )));
                lines.push(row(
                    "NMT / 매핑 RSS 수집 시각",
                    format!(
                        "{} ~ {} ms · PID {} / start {}",
                        n.sampled_at_ms, n.finished_at_ms, n.pid, n.process_start_ticks
                    ),
                ));
                for (label, key) in [
                    ("매핑 전체 RSS", "mapping_rss_bytes"),
                    ("Anonymous 페이지", "mapping_anonymous_bytes"),
                    ("익명 매핑 RSS (Java heap 포함)", "mapping_anon_rss_bytes"),
                    (
                        "[heap] 매핑 RSS (Java heap 아님)",
                        "mapping_native_heap_rss_bytes",
                    ),
                    ("파일 매핑 RSS", "mapping_file_rss_bytes"),
                    (
                        "NMT로 식별한 Java Heap RSS",
                        "mapping_nmt_java_heap_rss_bytes",
                    ),
                    (
                        "NMT로 식별한 Thread Stack RSS",
                        "mapping_nmt_thread_stack_rss_bytes",
                    ),
                ] {
                    lines.push(row(label, bytes(n.metrics.get(key).copied())));
                }
                lines.push(row(
                    "기준 대비 RSS / anonymous 증감",
                    format!(
                        "{} / {}",
                        signed_bytes(n.metrics.get("mapping_rss_delta_bytes").copied()),
                        signed_bytes(n.metrics.get("mapping_anonymous_delta_bytes").copied())
                    ),
                ));
                lines.push(row(
                    "매핑 수 / NMT 주소 귀속",
                    format!("{} / {}", n.mappings.len(), n.attribution_status),
                ));
                for (category, value) in &n.nmt {
                    lines.push(row(
                        &format!("NMT/{category}"),
                        format!(
                            "committed {} · reserved {} · committed Δ {}",
                            bytes(Some(value.committed_bytes as f64)),
                            bytes(Some(value.reserved_bytes as f64)),
                            signed_bytes(value.committed_delta_bytes.map(|v| v as f64))
                        ),
                    ));
                }
                let mut top: Vec<_> = n.mappings.iter().collect();
                top.sort_by_key(|m| std::cmp::Reverse(m.rss_bytes));
                lines.push(heading("  RSS 상위 매핑 (전체 매핑은 dump JSON에 저장)"));
                for m in top.iter().take(12) {
                    lines.push(Line::from(format!(
                        "  {}-{} {} {} · RSS {} · anon {} · {}",
                        m.start,
                        m.end,
                        m.permissions,
                        m.name,
                        bytes(Some(m.rss_bytes as f64)),
                        bytes(Some(m.anonymous_bytes as f64)),
                        m.nmt_category.as_deref().unwrap_or("NMT 영역 미식별")
                    )));
                }
                if n.attribution_status == "nmt_detail_unavailable" {
                    lines.push(Line::from("  NMT summary는 영역별 총량 비교만 가능합니다. 주소별 귀속에는 JVM 시작 옵션 NativeMemoryTracking=detail이 필요합니다."));
                }
            }
            if let Some(at) = d.deep_at {
                lines.push(heading(format!(
                    "  JVM 추가 진단 · {} · D 키로 재조회",
                    age(at)
                )));
                for line in &d.deep {
                    lines.push(Line::from(format!("  {}", clean(line))));
                }
            }
        }
    }
    lines.push(Line::from(""));
    lines.push(heading("지표 해석"));
    lines.push(Line::from("Working set ≈ cgroup usage − inactive file. JVM 힙 외 메모리와 일부 캐시·커널 메모리도 포함합니다."));
    lines.push(Line::from("Non-heap = Metaspace/Class Space/Code Cache. 스레드 스택·Direct Buffer·기타 네이티브 할당 전체를 뜻하지 않습니다."));
    lines.push(Line::from("committed는 JVM이 확보한 용량이며 물리 메모리 RSS와 다릅니다. max/limit은 상한이며 선할당량이 아닙니다."));
    lines.push(Line::from("NMT가 비활성이면 JVM 시작 옵션 NativeMemoryTracking=summary(주소 귀속은 detail)가 필요합니다. 임시 JDK는 앱을 재시작하거나 JVM 옵션을 변경하지 않습니다."));
    for line in &mut lines {
        for span in &mut line.spans {
            // A Line must not contain cursor-affecting controls. /proc commonly
            // uses tabs before the numeric kB fields; make their width explicit.
            span.content = clean(&span.content)
                .replace('\t', "    ")
                .replace('\n', " ")
                .into();
        }
    }
    lines
}

fn ambiguous_jvms(samples: &[Sample]) -> bool {
    let mut instances = BTreeMap::<(&str, &str), std::collections::BTreeSet<&str>>::new();
    for s in samples
        .iter()
        .filter(|s| s.metric() == "jvm_memory_used_bytes" && !s.label("instance").is_empty())
    {
        instances
            .entry((s.label("area"), s.label("id")))
            .or_default()
            .insert(s.label("instance"));
    }
    instances.values().any(|values| values.len() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn diagnostic_model() -> Model {
        let mut model = Model::empty(false);
        model.stage = Stage::Detail;
        model.detail_tab = DetailTab::All;
        model.context = "ctx".into();
        model.namespace = "default".into();
        let future = SystemTime::now() + Duration::from_secs(3600);
        model.snapshot = Some(Snapshot {
            cluster_labels: vec![],
            at: future,
            warnings: vec![],
            pods: vec![Pod {
                name: "web-pod".into(),
                node: "node-a".into(),
                phase: "Running".into(),
                deleting: false,
                samples: vec![],
                containers: vec![data::Container {
                    name: "web".into(),
                    id: "containerd://one".into(),
                    limit: Some(3.0 * 1024.0 * 1024.0 * 1024.0),
                    request: None,
                    cpu_limit: String::new(),
                    cpu_request: String::new(),
                    running: true,
                    restarts: 0,
                    last_reason: String::new(),
                    flags: vec![],
                    diagnostics: Diagnostics {
                        lightweight: "STATUS: VmRSS:\t314159 kB\nSMAPS: Pss:\t271828 kB".into(),
                        light_at: Some(future),
                        deep: (0..100)
                            .map(|n| format!("영역 {n} reserved=1024KB, committed=512KB"))
                            .collect(),
                        deep_at: Some(future),
                        error: Some("첫 오류\n둘째 오류\t추가 설명".into()),
                        native: None,
                    },
                }],
            }],
        });
        model
    }
    fn dashboard_model() -> Model {
        let mut m = diagnostic_model();
        m.detail_tab = DetailTab::Summary;
        let p = &mut m.snapshot.as_mut().unwrap().pods[0];
        p.name = "webapp-web-deployment-abcde".into();
        p.samples = vec![
            sample(
                "container_memory_working_set_bytes",
                &[("container", "web")],
                2766.0 * 1048576.0,
            ),
            sample(
                "jvm_memory_used_bytes",
                &[("area", "heap"), ("id", "G1 Old Gen")],
                400.0 * 1048576.0,
            ),
            sample(
                "jvm_memory_committed_bytes",
                &[("area", "heap"), ("id", "G1 Old Gen")],
                1073741824.0,
            ),
            sample(
                "jvm_memory_used_bytes",
                &[("area", "nonheap"), ("id", "Metaspace")],
                200.0 * 1048576.0,
            ),
            sample(
                "jvm_buffer_memory_used_bytes",
                &[("id", "direct")],
                12.5 * 1048576.0,
            ),
            sample("jvm_gc_live_data_size_bytes", &[], 195.0 * 1048576.0),
            sample("system_cpu_count", &[], 48.0),
        ];
        let c = &mut p.containers[0];
        c.diagnostics.error = None;
        let now = crate::memory::native::millis();
        c.diagnostics.native = Some(crate::memory::native::Snapshot {
            sampled_at_ms: now,
            finished_at_ms: now,
            nmt_baseline_at_ms: Some(now - 600000),
            mapping_baseline_at_ms: Some(now - 600000),
            nmt_status: "ok".into(),
            smaps_status: "ok".into(),
            attribution_status: "nmt_detail_unavailable".into(),
            metrics: BTreeMap::from([
                ("mapping_rss_bytes".into(), 2600.0 * 1048576.0),
                ("mapping_anonymous_bytes".into(), 2500.0 * 1048576.0),
                ("mapping_rss_delta_bytes".into(), 85.5 * 1048576.0),
                ("mapping_anonymous_delta_bytes".into(), 85.4 * 1048576.0),
            ]),
            nmt: BTreeMap::from([
                (
                    "total".into(),
                    crate::memory::native::Allocation {
                        reserved_bytes: 3 * 1073741824,
                        committed_bytes: 1600 * 1048576,
                        committed_delta_bytes: Some(2 * 1048576),
                        ..Default::default()
                    },
                ),
                (
                    "thread".into(),
                    crate::memory::native::Allocation {
                        reserved_bytes: 600 * 1048576,
                        committed_bytes: 72 * 1048576,
                        committed_delta_bytes: Some(1048576),
                        ..Default::default()
                    },
                ),
            ]),
            mappings: vec![crate::memory::native::Mapping {
                start: "1234abcd0000".into(),
                end: "1234abdd0000".into(),
                rss_bytes: 1048576,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut second = p.clone();
        second.name = "webapp-web-deployment-fghij".into();
        second.containers[0].id = "containerd://two".into();
        m.snapshot.as_mut().unwrap().pods.push(second);
        m
    }
    #[test]
    fn summary_fits_a_normal_terminal_and_view_changes_preserve_dump() {
        use ratatui::backend::TestBackend;
        let mut model = dashboard_model();
        let capture = |m: &Model| {
            serde_json::to_value(crate::dump::capture::memory(
                &m.scope(),
                m.snapshot.as_ref().unwrap(),
            ))
            .unwrap()
        };
        let before = capture(&model);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut previous = None;
        render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
        let text = terminal.backend().to_string();
        for expected in [
            "abcde",
            "fghij",
            "2.70 GiB",
            "90.0%",
            "400.0 MiB",
            "12.5 MiB",
            "195.0 MiB",
            "200.0 MiB",
            "+85.5 MiB",
            "48",
            "Metaspace",
            "NMT",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }
        assert!(!text.contains("1234abcd0000"));
        assert!(!text.contains("reserved="));
        for tab in [
            DetailTab::Nmt,
            DetailTab::Mappings,
            DetailTab::All,
            DetailTab::Summary,
        ] {
            model.detail_tab = tab;
            model.focus = 1;
            render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
            assert_eq!(capture(&model), before);
        }
        for (w, h) in [(30, 10), (40, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut previous = None;
            for tab in [
                DetailTab::Summary,
                DetailTab::Nmt,
                DetailTab::Mappings,
                DetailTab::All,
            ] {
                model.detail_tab = tab;
                model.scroll = u16::MAX;
                render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
                assert!(!terminal.backend().to_string().is_empty());
            }
        }
    }
    #[test]
    fn detail_lines_have_explicit_width_and_no_embedded_controls() {
        let model = diagnostic_model();
        let lines = detail_lines(&model);
        assert!(lines
            .iter()
            .flat_map(|l| &l.spans)
            .all(|s| !s.content.chars().any(char::is_control)));
        assert!(lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("VmRSS:    314159 kB")));
    }
    #[test]
    fn scrolling_back_restores_the_same_korean_and_kb_content() {
        use ratatui::backend::TestBackend;
        for (width, height) in [(80, 24), (40, 16)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut model = diagnostic_model();
            let mut previous = None;
            render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
            let initial = terminal.backend().buffer().clone();
            for position in [50, 80, 20, 0] {
                model.scroll = position;
                render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
            }
            assert_eq!(*terminal.backend().buffer(), initial);
        }
    }
    #[test]
    fn viewport_moves_erase_physical_cells_but_idle_refresh_does_not() {
        use ratatui::{layout::Rect, TerminalOptions, Viewport};
        use std::{cell::RefCell, io::Write, rc::Rc};
        #[derive(Clone)]
        struct Writer(Rc<RefCell<Vec<u8>>>);
        impl Write for Writer {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        fn erased(b: &[u8]) -> bool {
            b.windows(3).any(|w| w == b"\x1b[J")
                || b.windows(4).any(|w| w == b"\x1b[0J" || w == b"\x1b[2J")
        }
        let bytes = Rc::new(RefCell::new(vec![]));
        let backend = CrosstermBackend::new(Writer(bytes.clone()));
        let mut terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
            },
        )
        .unwrap();
        let mut model = diagnostic_model();
        let mut previous = None;
        render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
        assert!(erased(&bytes.borrow()));
        bytes.borrow_mut().clear();
        render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
        assert!(!erased(&bytes.borrow()));
        for position in [70, 0] {
            bytes.borrow_mut().clear();
            model.scroll = position;
            render_frame(&mut terminal, &mut model, Duration::ZERO, &mut previous).unwrap();
            assert!(erased(&bytes.borrow()));
        }
    }
    fn sample(name: &str, labels: &[(&str, &str)], value: f64) -> Sample {
        let mut m: BTreeMap<_, _> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        m.insert("__name__".into(), name.into());
        Sample {
            labels: m,
            value,
            time: 0.0,
        }
    }
    #[test]
    fn duplicate_scrapes_do_not_double_count_pools_or_unknown_max() {
        let samples = vec![
            sample(
                "jvm_memory_used_bytes",
                &[("area", "heap"), ("id", "Eden"), ("job", "a")],
                100.0,
            ),
            sample(
                "jvm_memory_used_bytes",
                &[("area", "heap"), ("id", "Eden"), ("job", "b")],
                100.0,
            ),
            sample(
                "jvm_memory_used_bytes",
                &[("area", "heap"), ("id", "Old")],
                200.0,
            ),
            sample(
                "jvm_memory_max_bytes",
                &[("area", "heap"), ("id", "Eden")],
                -1.0,
            ),
        ];
        assert_eq!(
            metric_sum(&samples, "jvm_memory_used_bytes", &[("area", "heap")]),
            Some(300.0)
        );
        assert_eq!(metric_sum(&samples, "jvm_memory_max_bytes", &[]), None);
        assert_eq!(bytes(None), "—");
        assert_eq!(percent(Some(5.0), None), "—");
    }
    #[test]
    fn pod_cgroup_and_pause_are_excluded() {
        let p = Pod {
            name: "p".into(),
            node: "n".into(),
            phase: "Running".into(),
            deleting: false,
            containers: vec![],
            samples: vec![
                sample("container_memory_rss", &[], 1000.0),
                sample("container_memory_rss", &[("container", "POD")], 20.0),
                sample("container_memory_rss", &[("container", "web")], 500.0),
                sample("container_memory_rss", &[("container", "sidecar")], 100.0),
            ],
        };
        assert_eq!(
            container_metric(&p, "web", "container_memory_rss"),
            Some(500.0)
        );
    }
    #[test]
    fn unknown_memory_is_never_displayed_as_zero() {
        assert_eq!(bytes(None), "—");
        assert_eq!(bytes(Some(0.0)), "0.0 MiB");
    }

    #[test]
    fn different_jvm_instances_without_container_labels_are_ambiguous() {
        let a = sample(
            "jvm_memory_used_bytes",
            &[("area", "heap"), ("id", "Old"), ("instance", "pod:8080")],
            100.0,
        );
        let b = sample(
            "jvm_memory_used_bytes",
            &[("area", "heap"), ("id", "Old"), ("instance", "pod:9090")],
            200.0,
        );
        assert!(ambiguous_jvms(&[a.clone(), b]));
        assert!(!ambiguous_jvms(&[a.clone(), a]));
    }
}
