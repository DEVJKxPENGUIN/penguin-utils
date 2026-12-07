use crate::command::clean;
use anyhow::{bail, Result};
use crossterm::{
    event::{self, Event as TerminalEvent, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, Paragraph, Row as TableRow, Table, Wrap},
    Terminal,
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Running,
    Done,
    Failed,
}
#[derive(Clone, Debug)]
pub struct Row {
    pub name: String,
    pub state: State,
    pub detail: String,
}
pub enum Event {
    Title(String),
    Stage(usize, String),
    Detail(String),
    Log(String),
    Rows(Vec<Row>),
    Finished(bool, String),
}

const STEPS: [&str; 6] = [
    "사전 점검",
    "원격 갱신",
    "피쳐 머지",
    "브랜치 push",
    "Actions 빌드",
    "배포 확인",
];
const WATCH_STEPS: [&str; 3] = ["감시 대상 확인", "Actions 빌드", "배포 확인"];
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
struct Model {
    steps: &'static [&'static str],
    title: String,
    stage: usize,
    detail: String,
    logs: VecDeque<String>,
    rows: Vec<Row>,
    finished: Option<(bool, String)>,
    start: Instant,
    offset: usize,
}
impl Model {
    fn new(watch: bool) -> Self {
        Self {
            steps: if watch { &WATCH_STEPS } else { &STEPS },
            title: "준비 중".into(),
            stage: 0,
            detail: String::new(),
            logs: VecDeque::new(),
            rows: vec![],
            finished: None,
            start: Instant::now(),
            offset: 0,
        }
    }
    fn apply(&mut self, e: Event) -> Option<String> {
        let output = match e {
            Event::Title(t) => {
                self.title = clean(&t);
                Some(self.title.clone())
            }
            Event::Stage(i, d) => {
                self.stage = i;
                self.detail = clean(&d);
                self.rows.clear();
                self.offset = 0;
                Some(format!(
                    "[{} / {}] {} · {}",
                    i + 1,
                    self.steps.len(),
                    self.steps[i],
                    self.detail
                ))
            }
            Event::Detail(d) => {
                let d = clean(&d);
                if self.detail == d {
                    None
                } else {
                    self.detail = d.clone();
                    Some(d)
                }
            }
            Event::Log(l) => {
                let l = clean(&l);
                self.logs.push_back(l.clone());
                if self.logs.len() > 120 {
                    self.logs.pop_front();
                }
                Some(l)
            }
            Event::Rows(rows) => {
                let changed = rows.len() != self.rows.len()
                    || rows.iter().zip(&self.rows).any(|(a, b)| {
                        a.detail != b.detail || a.state != b.state || a.name != b.name
                    });
                self.rows = rows
                    .into_iter()
                    .map(|r| Row {
                        name: clean(&r.name),
                        detail: clean(&r.detail),
                        ..r
                    })
                    .collect();
                if changed {
                    Some(
                        self.rows
                            .iter()
                            .map(|r| format!("  {} {} · {}", symbol(r.state, 0), r.name, r.detail))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                } else {
                    None
                }
            }
            Event::Finished(ok, msg) => {
                self.finished = Some((ok, clean(&msg)));
                Some(format!("{} {}", if ok { "✓" } else { "✗" }, clean(&msg)))
            }
        };
        output
    }
}

fn color(state: State) -> Color {
    match state {
        State::Pending => Color::DarkGray,
        State::Running => Color::Cyan,
        State::Done => Color::Green,
        State::Failed => Color::Red,
    }
}
fn symbol(state: State, tick: usize) -> &'static str {
    match state {
        State::Pending => "○",
        State::Running => SPINNER[tick % 10],
        State::Done => "✓",
        State::Failed => "✗",
    }
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

pub fn run(rx: Receiver<Event>, cancel: Arc<AtomicBool>, plain: bool, watch: bool) -> Result<()> {
    let mut model = Model::new(watch);
    if plain {
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => {
                    if let Some(line) = model.apply(event) {
                        println!("{line}");
                    }
                    if model.finished.is_some() {
                        return Ok(());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("작업 채널이 종료되었습니다"),
            }
        }
    }
    enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    let mut tick = 0;
    let mut done_at = None;
    loop {
        while let Ok(e) = rx.try_recv() {
            model.apply(e);
        }
        if model.finished.is_some() && done_at.is_none() {
            done_at = Some(Instant::now());
        }
        terminal.draw(|f| {
            let area = f.area();
            if area.width < 35 || area.height < 13 {
                f.render_widget(
                    Paragraph::new(format!(
                        "penguin · {}\n{}\n터미널 창을 넓혀주세요",
                        model.title, model.detail
                    )),
                    area,
                );
                return;
            }
            let chunks = Layout::vertical([
                Constraint::Length(4),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(3),
                Constraint::Length(5),
                Constraint::Length(2),
            ])
            .split(area);
            let elapsed = model.start.elapsed().as_secs();
            let header = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(
                        "  penguin ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "/ developer utilities",
                        Style::default().fg(Color::DarkGray),
                    ),
                ]),
                Line::from(format!(
                    "  {}   ·   {:02}:{:02}",
                    model.title,
                    elapsed / 60,
                    elapsed % 60
                )),
            ])
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(Color::DarkGray)),
            );
            f.render_widget(header, chunks[0]);
            let stages: Vec<Span> = model
                .steps
                .iter()
                .enumerate()
                .flat_map(|(i, label)| {
                    let state = if i < model.stage {
                        State::Done
                    } else if i == model.stage {
                        match model.finished {
                            Some((true, _)) => State::Done,
                            Some((false, _)) => State::Failed,
                            None => State::Running,
                        }
                    } else {
                        State::Pending
                    };
                    vec![
                        Span::styled(
                            format!(" {} {label} ", symbol(state, tick)),
                            Style::default().fg(color(state)),
                        ),
                        Span::raw(" "),
                    ]
                })
                .collect();
            f.render_widget(
                Paragraph::new(Line::from(stages)).wrap(Wrap { trim: false }),
                chunks[1],
            );
            let ratio = if matches!(model.finished, Some((true, _))) {
                1.0
            } else {
                model.stage as f64 / model.steps.len() as f64
            };
            f.render_widget(
                Gauge::default()
                    .block(
                        Block::bordered()
                            .title(" pipeline ")
                            .border_style(Style::default().fg(Color::DarkGray)),
                    )
                    .gauge_style(Style::default().fg(Color::Cyan).bg(Color::Black))
                    .ratio(ratio)
                    .label(if model.finished.is_some() {
                        "finished".to_string()
                    } else {
                        format!("{} {}", SPINNER[tick % 10], model.detail)
                    }),
                chunks[2],
            );
            let height = chunks[3].height.saturating_sub(3) as usize;
            let offset = model.offset.min(model.rows.len().saturating_sub(height));
            let rows = model.rows.iter().skip(offset).take(height).map(|r| {
                TableRow::new(vec![
                    symbol(r.state, tick).to_string(),
                    r.name.clone(),
                    r.detail.clone(),
                ])
                .style(Style::default().fg(color(r.state)))
            });
            let table = Table::new(
                rows,
                [
                    Constraint::Length(3),
                    Constraint::Percentage(40),
                    Constraint::Fill(1),
                ],
            )
            .header(
                TableRow::new(["", "TARGET / JOB", "STATUS"])
                    .style(Style::default().fg(Color::DarkGray)),
            )
            .block(
                Block::bordered()
                    .title(format!(" live status · {} targets ", model.rows.len()))
                    .border_style(Style::default().fg(Color::DarkGray)),
            );
            f.render_widget(table, chunks[3]);
            let log = if let Some((_, message)) = &model.finished {
                message.clone()
            } else {
                model
                    .logs
                    .iter()
                    .rev()
                    .take(3)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            f.render_widget(
                Paragraph::new(log).wrap(Wrap { trim: false }).block(
                    Block::bordered()
                        .title(" activity ")
                        .border_style(Style::default().fg(Color::DarkGray)),
                ),
                chunks[4],
            );
            f.render_widget(
                Paragraph::new(if cancel.load(Ordering::SeqCst) {
                    "  취소 처리 중 · worktree 정리 중"
                } else {
                    "  ↑↓ scroll    q / Ctrl-C cancel    ·    push 후 변경은 유지됩니다"
                })
                .style(Style::default().fg(Color::DarkGray)),
                chunks[5],
            );
        })?;
        if event::poll(Duration::from_millis(80))? {
            if let TerminalEvent::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => {
                            if model.finished.is_some() {
                                break;
                            }
                            cancel.store(true, Ordering::SeqCst);
                        }
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if model.finished.is_some() {
                                break;
                            }
                            cancel.store(true, Ordering::SeqCst);
                        }
                        KeyCode::Down => model.offset = model.offset.saturating_add(1),
                        KeyCode::Up => model.offset = model.offset.saturating_sub(1),
                        _ => {}
                    }
                }
            }
        }
        tick += 1;
        if done_at.is_some_and(|time| time.elapsed() > Duration::from_millis(1200)) {
            break;
        }
    }
    drop(terminal);
    drop(_restore);
    println!("penguin · {}", model.title);
    for log in model.logs {
        println!("{log}");
    }
    if let Some((ok, message)) = model.finished {
        println!("{} {message}", if ok { "✓" } else { "✗" });
    }
    Ok(())
}
