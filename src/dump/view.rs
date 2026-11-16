use super::{
    config::Paths,
    model::{self, Meta},
    store,
};
use crate::command::{clean, Runner};
use anyhow::{bail, Result};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Style},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Terminal,
};
use std::{
    io::{self, IsTerminal},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

struct Restore;
struct ExportJob {
    handle: Option<std::thread::JoinHandle<()>>,
    receiver: mpsc::Receiver<Result<String, String>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}
pub fn run(paths: Paths, cancel: Arc<AtomicBool>) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("penguin dump는 터미널에서 실행하세요. 직접 export: penguin dump export <id>");
    }
    let mut items = store::catalog(&paths)?;
    let mut selected = 0usize;
    let mut filter = String::new();
    let mut searching = false;
    let mut message =
        "↑↓ 선택 · Enter 현재 디렉터리로 CSV export · / 검색 · r 목록 갱신 · q 종료".to_string();
    let mut export: Option<ExportJob> = None;
    enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        if let Some(job) = &export {
            match job.receiver.try_recv() {
                Ok(result) => {
                    message = result.unwrap_or_else(|e| format!("Export 실패: {e}"));
                    export.take();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    message = "Export 작업이 종료되었습니다".into();
                    export.take();
                }
                _ => {}
            }
        }
        let visible: Vec<&Meta> = items
            .iter()
            .filter(|m| {
                format!(
                    "{} {} {} {}",
                    m.id, m.scope.context, m.scope.namespace, m.scope.workload
                )
                .to_lowercase()
                .contains(&filter.to_lowercase())
            })
            .collect();
        selected = selected.min(visible.len().saturating_sub(1));
        terminal.draw(|f|{
            let areas=Layout::vertical([Constraint::Length(3),Constraint::Min(1),Constraint::Length(5)]).split(f.area());
            f.render_widget(Paragraph::new(format!("{}개 · config: {} · {}",visible.len(),paths.config().display(),if searching{format!("검색 중: {filter}")}else{filter.clone()})).block(Block::default().borders(Borders::ALL).title("🐧 penguin dump · 저장된 시계열 기록")),areas[0]);
            let rows:Vec<_>=visible.iter().map(|m|ListItem::new(clean(&format!("{} | {} | {} | {} {} | {}행 | {} | {}",model::iso(m.started_at_ms),m.backend,m.scope.mode,m.scope.context,m.scope.workload,m.points,if m.status=="open"{"진행/미종료"}else{&m.status},m.id)))).collect();
            let mut state=ListState::default().with_selected((!rows.is_empty()).then_some(selected));
            f.render_stateful_widget(List::new(rows).block(Block::default().borders(Borders::ALL).title("시작 시각(UTC) · 저장소 · 종류 · 대상 · 지표 수 · 상태 · ID")).highlight_symbol("› ").highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan)),areas[1],&mut state);
            f.render_widget(Paragraph::new(format!("{}\n설정: penguin dump config · DB profile은 과거 export를 위해 config에 유지하세요",if export.is_some(){"CSV export 중 · q로 취소"}else{&message})).wrap(Wrap{trim:false}),areas[2]);
        })?;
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
        if searching {
            match key.code {
                KeyCode::Enter => searching = false,
                KeyCode::Esc => {
                    searching = false;
                    filter.clear();
                }
                KeyCode::Backspace => {
                    filter.pop();
                }
                KeyCode::Char(c) => filter.push(c),
                _ => {}
            }
            selected = 0;
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => break,
            KeyCode::Char('/') => searching = true,
            KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                selected = (selected + 1).min(visible.len().saturating_sub(1))
            }
            KeyCode::Char('r') => items = store::catalog(&paths)?,
            KeyCode::Enter if export.is_none() => {
                if let Some(meta) = visible.get(selected) {
                    let meta = (*meta).clone();
                    let paths = paths.clone();
                    let destination = std::env::current_dir()?
                        .join(format!("penguin-{}-{}.csv", meta.scope.mode, meta.id));
                    let stop = Arc::new(AtomicBool::new(false));
                    let r = Runner::new(stop.clone());
                    let (tx, rx) = mpsc::channel();
                    let h = std::thread::spawn(move || {
                        let result = store::export(&paths, &meta, &destination, &r)
                            .map(|count| {
                                format!("Export 완료: {} · {count}행", destination.display())
                            })
                            .map_err(|e| format!("{e:#}"));
                        let _ = tx.send(result);
                    });
                    export = Some(ExportJob {
                        handle: Some(h),
                        receiver: rx,
                        cancel: stop,
                    });
                }
            }
            _ => {}
        }
    }
    drop(export);
    Ok(())
}
