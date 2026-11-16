use super::{
    data::{self, Report, Row, Severity},
    HealthArgs,
};
use crate::{
    command::{clean, policy_denied, Runner},
    memory::data::{self as kube, Cluster, Discovery, Prometheus},
};
use anyhow::{bail, Result};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{
        Block, Borders, List, ListItem, ListState, Paragraph, Row as TableRow, Table, TableState,
        Wrap,
    },
    Terminal,
};
use std::{
    io::{self, IsTerminal},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

enum Action {
    Clusters,
    Prometheus(String),
    Report(String, Prometheus, HealthArgs),
}
enum Reply {
    Clusters(Vec<Cluster>),
    Prometheus(Discovery<Prometheus>),
    Report(Report),
}
struct Job {
    rx: Receiver<std::result::Result<Reply, String>>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}
impl Job {
    fn start(action: Action) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let r = Runner::new(cancel.clone());
        let handle = std::thread::spawn(move || {
            let response = match action {
                Action::Clusters => kube::clusters(&r).map(Reply::Clusters),
                Action::Prometheus(ctx) => kube::prometheuses(&r, &ctx).map(Reply::Prometheus),
                Action::Report(ctx, p, args) => {
                    data::collect(&r, &ctx, &p, &args).map(Reply::Report)
                }
            };
            let _ = tx.send(response.map_err(|e| format!("{e:#}")));
        });
        Self {
            rx,
            cancel,
            handle: Some(handle),
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Clusters,
    Prometheus,
    Dashboard,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Alerts,
    Nodes,
    Apps,
}
struct Model {
    args: HealthArgs,
    page: Page,
    tab: Tab,
    clusters: Vec<Cluster>,
    prometheuses: Vec<Prometheus>,
    context: String,
    prometheus: Option<Prometheus>,
    report: Option<Report>,
    error: Option<String>,
    notices: Vec<String>,
    job: Option<Job>,
    next: Instant,
    selected: usize,
    filter: String,
    searching: bool,
    detail_focus: bool,
    scroll: u16,
    stopped: bool,
    recording: crate::dump::Control,
}
impl Model {
    fn new(args: HealthArgs) -> Self {
        let recording = crate::dump::Control::new(args.dump);
        Self {
            args,
            page: Page::Clusters,
            tab: Tab::Alerts,
            clusters: vec![],
            prometheuses: vec![],
            context: String::new(),
            prometheus: None,
            report: None,
            error: None,
            notices: vec![],
            job: Some(Job::start(Action::Clusters)),
            next: Instant::now(),
            selected: 0,
            filter: String::new(),
            searching: false,
            detail_focus: false,
            scroll: 0,
            stopped: false,
            recording,
        }
    }
    fn rows(&self) -> Vec<&Row> {
        let Some(report) = &self.report else {
            return vec![];
        };
        let filter = self.filter.to_lowercase();
        let mut rows: Vec<_> = match self.tab {
            Tab::Alerts => report
                .nodes
                .iter()
                .chain(&report.apps)
                .filter(|r| r.severity >= Severity::Unknown)
                .collect(),
            Tab::Nodes => report.nodes.iter().collect(),
            Tab::Apps => report.apps.iter().collect(),
        };
        rows.retain(|r| r.name.to_lowercase().contains(&filter));
        rows.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.name.cmp(&b.name)));
        rows
    }
    fn labels(&self) -> Vec<String> {
        let filter = self.filter.to_lowercase();
        match self.page {
            Page::Clusters => self
                .clusters
                .iter()
                .map(|c| {
                    format!(
                        "{}{} · {}",
                        if c.current { "● " } else { "  " },
                        c.context,
                        c.cluster
                    )
                })
                .filter(|s| s.to_lowercase().contains(&filter))
                .collect(),
            Page::Prometheus => self
                .prometheuses
                .iter()
                .map(Prometheus::label)
                .filter(|s| s.to_lowercase().contains(&filter))
                .collect(),
            Page::Dashboard => vec![],
        }
    }
    fn reset(&mut self) {
        self.selected = 0;
        self.scroll = 0;
        self.filter.clear();
        self.searching = false;
        self.detail_focus = false;
        self.error = None;
    }
    fn scope(&self) -> crate::dump::model::Scope {
        crate::dump::model::Scope {
            mode: "health".into(),
            context: self.context.clone(),
            prometheus: self
                .prometheus
                .as_ref()
                .map(Prometheus::label)
                .unwrap_or_default(),
            namespace: String::new(),
            workload: String::new(),
        }
    }
    fn refresh(&mut self) {
        if self.job.is_some() || self.stopped {
            return;
        }
        if self.page != Page::Dashboard || self.report.is_none() {
            self.error = None;
        }
        self.job = Some(Job::start(match self.page {
            Page::Clusters => Action::Clusters,
            Page::Prometheus => Action::Prometheus(self.context.clone()),
            Page::Dashboard => Action::Report(
                self.context.clone(),
                self.prometheus.clone().unwrap(),
                self.args.clone(),
            ),
        }));
    }
    fn enter(&mut self) {
        if self.job.is_some() || self.stopped {
            return;
        }
        match self.page {
            Page::Clusters => {
                let filtered: Vec<_> = self
                    .clusters
                    .iter()
                    .filter(|c| {
                        format!("{} {}", c.context, c.cluster)
                            .to_lowercase()
                            .contains(&self.filter.to_lowercase())
                    })
                    .collect();
                let Some(c) = filtered.get(self.selected) else {
                    return;
                };
                self.context = c.context.clone();
                self.prometheus = None;
                self.report = None;
                self.page = Page::Prometheus;
                self.reset();
                self.refresh();
            }
            Page::Prometheus => {
                let filtered: Vec<_> = self
                    .prometheuses
                    .iter()
                    .filter(|p| {
                        p.label()
                            .to_lowercase()
                            .contains(&self.filter.to_lowercase())
                    })
                    .collect();
                let Some(p) = filtered.get(self.selected) else {
                    return;
                };
                self.prometheus = Some((*p).clone());
                self.report = None;
                self.page = Page::Dashboard;
                self.reset();
                self.refresh();
            }
            Page::Dashboard => {
                self.detail_focus = !self.detail_focus;
            }
        }
    }
    fn poll(&mut self) {
        let result = self.job.as_ref().map(|j| j.rx.try_recv());
        match result {
            Some(Ok(reply)) => {
                self.job.take();
                self.next = Instant::now() + Duration::from_secs(5);
                match reply {
                    Ok(Reply::Clusters(v)) => self.clusters = v,
                    Ok(Reply::Prometheus(d)) => {
                        self.prometheuses = d.items;
                        self.notices = d.warnings;
                        if self.prometheuses.is_empty() {
                            self.error=Some("접근 가능한 Prometheus가 없습니다. Service 목록·services/proxy 권한과 수집 구성을 확인하세요.".into());
                        } else if self.prometheuses.len() == 1 {
                            self.enter();
                        }
                    }
                    Ok(Reply::Report(v)) => {
                        self.recording.record(
                            self.scope(),
                            crate::dump::model::Batch {
                                captured_at_ms: crate::dump::model::millis(v.at),
                                points: v.observations.clone(),
                            },
                        );
                        self.error = None;
                        // Keep the selected resource stable when severity sorting changes.
                        let selected = self.rows().get(self.selected).map(|r| r.name.clone());
                        self.notices = v.notices.clone();
                        self.report = Some(v);
                        if let Some(name) = selected {
                            if let Some(i) = self.rows().iter().position(|r| r.name == name) {
                                self.selected = i;
                            }
                        }
                    }
                    Err(e) => {
                        if self.page == Page::Dashboard {
                            self.recording.error(self.scope(), &e);
                        }
                        self.stopped = policy_denied(&e);
                        self.error = Some(clean(&e));
                    }
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.job.take();
                self.next = Instant::now() + Duration::from_secs(5);
                self.error = Some("조회 작업이 예기치 않게 종료되었습니다".into());
            }
            _ => {}
        }
        let count = if self.page == Page::Dashboard {
            self.rows().len()
        } else {
            self.labels().len()
        };
        self.selected = self.selected.min(count.saturating_sub(1));
        if self.page == Page::Dashboard && self.job.is_none() && Instant::now() >= self.next {
            self.refresh();
        }
    }
    fn back(&mut self) {
        self.recording.leave();
        self.job.take();
        self.page = match self.page {
            Page::Dashboard => Page::Prometheus,
            _ => Page::Clusters,
        };
        self.reset();
    }
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

pub fn run(args: HealthArgs, cancel: Arc<AtomicBool>) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("penguin k8s health는 대화형 터미널(TTY)에서 실행하세요");
    }
    enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    let mut model = Model::new(args);
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        model.poll();
        model.recording.poll();
        terminal.draw(|f| draw(f, &mut model, start.elapsed()))?;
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
        if model.searching {
            match key.code {
                KeyCode::Enter => model.searching = false,
                KeyCode::Esc => {
                    model.searching = false;
                    model.filter.clear();
                }
                KeyCode::Backspace => {
                    model.filter.pop();
                }
                KeyCode::Char(c) => model.filter.push(c),
                _ => {}
            }
            model.selected = 0;
            model.scroll = 0;
            continue;
        }
        match key.code {
            KeyCode::Char('q') => break,
            KeyCode::Esc | KeyCode::Backspace => {
                if model.detail_focus {
                    model.detail_focus = false;
                } else if model.page == Page::Clusters {
                    break;
                } else {
                    model.back();
                }
            }
            KeyCode::Enter => model.enter(),
            KeyCode::Char('r') => model.refresh(),
            KeyCode::Char('d') if model.page == Page::Dashboard => {
                model.recording.toggle();
                if let Some(report) = &model.report {
                    model.recording.record(
                        model.scope(),
                        crate::dump::model::Batch {
                            captured_at_ms: crate::dump::model::millis(report.at),
                            points: report.observations.clone(),
                        },
                    );
                }
            }
            KeyCode::Char('/') => model.searching = true,
            KeyCode::Char('1' | '2' | '3') | KeyCode::Tab if model.page == Page::Dashboard => {
                model.tab = match key.code {
                    KeyCode::Char('1') => Tab::Alerts,
                    KeyCode::Char('2') => Tab::Nodes,
                    KeyCode::Char('3') => Tab::Apps,
                    _ => match model.tab {
                        Tab::Alerts => Tab::Nodes,
                        Tab::Nodes => Tab::Apps,
                        Tab::Apps => Tab::Alerts,
                    },
                };
                let error = model.error.clone();
                model.reset();
                model.error = error;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if model.detail_focus {
                    model.scroll = model.scroll.saturating_sub(1);
                } else {
                    model.selected = model.selected.saturating_sub(1);
                    model.scroll = 0;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if model.detail_focus {
                    model.scroll = model.scroll.saturating_add(1);
                } else {
                    let n = if model.page == Page::Dashboard {
                        model.rows().len()
                    } else {
                        model.labels().len()
                    };
                    model.selected = (model.selected + 1).min(n.saturating_sub(1));
                    model.scroll = 0;
                }
            }
            KeyCode::PageUp => model.scroll = model.scroll.saturating_sub(10),
            KeyCode::PageDown => model.scroll = model.scroll.saturating_add(10),
            KeyCode::Home => {
                model.scroll = 0;
                model.selected = 0;
            }
            KeyCode::End if model.detail_focus => model.scroll = u16::MAX,
            _ => {}
        }
    }
    model.job.take();
    let saved = model.recording.finish();
    drop(model);
    saved?;
    Ok(())
}

fn color(severity: Severity) -> Color {
    match severity {
        Severity::Critical => Color::LightRed,
        Severity::Warning => Color::Yellow,
        Severity::Unknown => Color::LightMagenta,
        Severity::Info => Color::Gray,
        Severity::Ok => Color::Green,
    }
}

fn draw(f: &mut ratatui::Frame<'_>, m: &mut Model, elapsed: Duration) {
    let dashboard = m.page == Page::Dashboard;
    let compact = f.area().height < 16;
    let regions = Layout::vertical([
        Constraint::Length(if dashboard && !compact { 5 } else { 3 }),
        Constraint::Min(1),
        Constraint::Length(if compact { 2 } else { 4 }),
    ])
    .split(f.area());
    let title = match m.page {
        Page::Clusters => "클러스터 선택",
        Page::Prometheus => "Prometheus 선택",
        Page::Dashboard => "클러스터 건강성",
    };
    let mut header = vec![Line::from(format!(
        "{} › {}",
        if m.context.is_empty() {
            "context"
        } else {
            &m.context
        },
        m.prometheus
            .as_ref()
            .map(Prometheus::label)
            .unwrap_or_else(|| "Prometheus".into())
    ))];
    if let Some(report) = &m.report {
        if dashboard {
            let rows: Vec<_> = report.nodes.iter().chain(&report.apps).collect();
            let count = |s| rows.iter().filter(|r| r.severity == s).count();
            header.push(Line::from(format!("위험 {} · 경고 {} · 미확인 {} · 정상 {} · 참고 {} | 노드 {} / 앱 {} | 조회 {}초 전",count(Severity::Critical),count(Severity::Warning),count(Severity::Unknown),count(Severity::Ok),count(Severity::Info),report.nodes.len(),report.apps.len(),report.at.elapsed().unwrap_or_default().as_secs())));
            header.push(Line::from(format!("5분 평균 판정 · 앱 Mem {:.0}/{:.0}% · 노드 CPU {:.0}/{:.0}% · 노드 Mem {:.0}/{:.0}% (경고/위험)",m.args.app_memory_warning,m.args.app_memory_critical,m.args.node_cpu_warning,m.args.node_cpu_critical,m.args.node_memory_warning,m.args.node_memory_critical)));
        }
    }
    f.render_widget(
        Paragraph::new(header).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("🐧 penguin k8s health · {title}")),
        ),
        regions[0],
    );
    if dashboard {
        draw_dashboard(f, m, regions[1]);
    } else {
        let items: Vec<_> = m
            .labels()
            .into_iter()
            .map(|s| ListItem::new(clean(&s)))
            .collect();
        let empty = items.is_empty();
        let mut state = ListState::default().with_selected((!empty).then_some(m.selected));
        f.render_stateful_widget(
            List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!("↑↓ 선택 · Enter 확인 · / 검색 {}", m.filter)),
                )
                .highlight_symbol("› ")
                .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan)),
            regions[1],
            &mut state,
        );
    }
    let status = if let Some(error) = &m.error {
        format!(
            "오류 · {}{}",
            if m.report.is_some() {
                "이전 결과 유지 (현재 건강성 미확인) · "
            } else {
                ""
            },
            error
        )
    } else if m.job.is_some() {
        format!(
            "{} 조회 중 · 클러스터 설정은 변경하지 않습니다",
            ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
                [(elapsed.as_millis() / 100) as usize % 10]
        )
    } else if !m.notices.is_empty() {
        format!("부분 조회 · {}", m.notices.join(" | "))
    } else if m.searching {
        format!("검색 중: {} · Enter 완료 / Esc 해제", m.filter)
    } else if dashboard {
        "5초 자동 갱신 · 미확인 ≠ 정상 · CPU 현재값은 최근 두 scrape 간 평균 · 5분 창의 가용 샘플로 평균 계산".into()
    } else {
        "Prometheus와 기존 kubectl 인증을 사용합니다".into()
    };
    let keys = if dashboard {
        "1 이상 / 2 노드 / 3 앱 · Enter 상세 · d dump 시작/중지 · r 갱신 · q 종료"
    } else {
        "↑↓ 선택 · Enter 확인 · / 검색 · r 갱신 · Esc 이전 · q 종료"
    };
    f.render_widget(
        Paragraph::new(format!(
            "{}\n{}\n{keys}",
            clean(&status),
            clean(&m.recording.status())
        ))
        .style(Style::default().fg(if m.error.is_some() {
            Color::LightRed
        } else {
            Color::Gray
        }))
        .wrap(Wrap { trim: false }),
        regions[2],
    );
}

fn draw_dashboard(f: &mut ratatui::Frame<'_>, m: &mut Model, area: ratatui::layout::Rect) {
    let areas = if area.width >= 140 {
        Layout::horizontal([Constraint::Percentage(57), Constraint::Percentage(43)]).split(area)
    } else {
        Layout::vertical([Constraint::Percentage(52), Constraint::Percentage(48)]).split(area)
    };
    let rows = m.rows();
    let title = format!(
        "{} · {}개 {}",
        match m.tab {
            Tab::Alerts => "[1 이상] 2 노드 3 앱",
            Tab::Nodes => "1 이상 [2 노드] 3 앱",
            Tab::Apps => "1 이상 2 노드 [3 앱]",
        },
        rows.len(),
        if m.filter.is_empty() {
            String::new()
        } else {
            format!("검색: {}", m.filter)
        }
    );
    let cells: Vec<_> = rows
        .iter()
        .map(|r| {
            TableRow::new([r.severity.name(), &r.name, &r.current, &r.average])
                .style(Style::default().fg(color(r.severity)))
        })
        .collect();
    let table = Table::new(
        cells,
        [
            Constraint::Length(6),
            Constraint::Percentage(42),
            Constraint::Percentage(24),
            Constraint::Percentage(26),
        ],
    )
    .header(
        TableRow::new(["상태", "대상", "현재", "5분 평균 / 최악 비율"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(Style::default().fg(if m.detail_focus {
                Color::Gray
            } else {
                Color::Cyan
            })),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("› ");
    let mut state = TableState::default().with_selected((!rows.is_empty()).then_some(m.selected));
    f.render_stateful_widget(table, areas[0], &mut state);
    let lines = if let Some(row) = rows.get(m.selected) {
        let mut lines = vec![Line::styled(
            format!("[{}] {}", row.severity.name(), clean(&row.name)),
            Style::default().fg(color(row.severity)),
        )];
        lines.extend(row.detail.iter().map(|s| Line::from(clean(s))));
        lines
    } else {
        vec![Line::from(if m.report.is_none() {
            "지표를 수집하고 있습니다…"
        } else if m.tab == Tab::Alerts && m.filter.is_empty() && m.notices.is_empty() {
            "수집된 지표에서 임계값 초과·미확인 항목이 없습니다. 노드·앱 탭에서 전체 결과를 확인하세요."
        } else {
            "표시할 항목이 없습니다. 검색 조건과 수집 상태를 확인하세요."
        })]
    };
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let count = paragraph.line_count(areas[1].width.saturating_sub(2));
    m.scroll = m.scroll.min(
        count
            .saturating_sub(areas[1].height.saturating_sub(2) as usize)
            .min(u16::MAX as usize) as u16,
    );
    f.render_widget(
        paragraph.scroll((m.scroll, 0)).block(
            Block::default()
                .borders(Borders::ALL)
                .title(if m.detail_focus {
                    "상세 · ↑↓/PgUp/PgDn · Esc 목록"
                } else {
                    "상세 · Enter로 스크롤"
                })
                .border_style(Style::default().fg(if m.detail_focus {
                    Color::Cyan
                } else {
                    Color::Gray
                })),
        ),
        areas[1],
    );
}
