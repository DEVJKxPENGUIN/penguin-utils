//! Presentation only. Every view uses the same snapshot and dump collector.
use super::*;
use ratatui::{
    layout::Rect,
    widgets::{Cell, Row as TableRow, Table, TableState},
};

pub(super) fn targets(model: &Model) -> Vec<(&Pod, &data::Container)> {
    model
        .snapshot
        .iter()
        .flat_map(|s| &s.pods)
        .flat_map(|p| p.containers.iter().map(move |c| (p, c)))
        .collect()
}
fn selected(model: &Model) -> Option<(&Pod, &data::Container)> {
    let targets = targets(model);
    targets
        .get(model.focus.min(targets.len().saturating_sub(1)))
        .copied()
}
fn compact(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() && v >= 1073741824.0 => format!("{:.2} GiB", v / 1073741824.0),
        _ => bytes(value),
    }
}
fn proc_value(d: &Diagnostics, key: &str) -> Option<f64> {
    d.lightweight.lines().find_map(|l| {
        let l = l.strip_prefix("STATUS: ")?;
        let (name, value) = l.split_once(':')?;
        if name != key {
            return None;
        }
        let f: Vec<_> = value.split_whitespace().collect();
        let v = f.first()?.parse::<f64>().ok()?;
        v.is_finite()
            .then_some(v * if f.get(1) == Some(&"kB") { 1024.0 } else { 1.0 })
    })
}
fn mapped(c: &data::Container, key: &str) -> Option<f64> {
    c.diagnostics.native.as_ref()?.metrics.get(key).copied()
}
fn rss(p: &Pod, c: &data::Container) -> Option<f64> {
    mapped(c, "mapping_rss_bytes")
        .or_else(|| proc_value(&c.diagnostics, "VmRSS"))
        .or_else(|| container_metric(p, &c.name, "container_memory_rss"))
}
fn runtime(p: &Pod, c: &data::Container) -> Vec<Sample> {
    let samples: Vec<_> = p
        .samples
        .iter()
        .filter(|s| {
            let label = data::container_label(s);
            label == c.name || (label.is_empty() && p.containers.len() == 1)
        })
        .cloned()
        .collect();
    if ambiguous_jvms(&samples) {
        vec![]
    } else {
        samples
    }
}
fn metric_rows(p: &Pod, c: &data::Container) -> Vec<(String, String, String)> {
    let samples = runtime(p, c);
    let get = |metric: &str, labels: &[(&str, &str)]| metric_sum(&samples, metric, labels);
    let heap = get("jvm_memory_used_bytes", &[("area", "heap")]);
    let committed = get("jvm_memory_committed_bytes", &[("area", "heap")]);
    let metaspace = get("jvm_memory_used_bytes", &[("id", "Metaspace")]);
    let code: Vec<_> = samples
        .iter()
        .filter(|s| s.label("id").starts_with("CodeHeap ") || s.label("id") == "Code Cache")
        .cloned()
        .collect();
    let native = c.diagnostics.native.as_ref();
    let nmt = native.and_then(|n| n.nmt.get("total"));
    let anon =
        mapped(c, "mapping_anonymous_bytes").or_else(|| proc_value(&c.diagnostics, "RssAnon"));
    let threads = proc_value(&c.diagnostics, "Threads")
        .or_else(|| container_metric(p, &c.name, "container_threads"));
    vec![
        (
            "프로세스 RSS".into(),
            compact(rss(p, c)),
            signed_bytes(mapped(c, "mapping_rss_delta_bytes")),
        ),
        (
            "Anonymous (힙 포함)".into(),
            compact(anon),
            signed_bytes(mapped(c, "mapping_anonymous_delta_bytes")),
        ),
        (
            "Heap 사용 / 확보".into(),
            format!("{} / {}", compact(heap), compact(committed)),
            String::new(),
        ),
        (
            "GC live / Direct".into(),
            format!(
                "{} / {}",
                compact(get("jvm_gc_live_data_size_bytes", &[])),
                compact(get("jvm_buffer_memory_used_bytes", &[("id", "direct")]))
            ),
            "GC live = 최근 보고값".into(),
        ),
        (
            "Metaspace / Code".into(),
            format!(
                "{} / {}",
                compact(metaspace),
                compact(metric_sum(&code, "jvm_memory_used_bytes", &[]))
            ),
            String::new(),
        ),
        (
            "NMT 확보 (RSS 아님)".into(),
            compact(nmt.map(|n| n.committed_bytes as f64)),
            signed_bytes(nmt.and_then(|n| n.committed_delta_bytes).map(|n| n as f64)),
        ),
        (
            "OS 스레드 / JVM CPU".into(),
            format!(
                "{}개 / {}개",
                number(threads),
                number(get("system_cpu_count", &[]))
            ),
            format!(
                "CPU 요청 {} / 한도 {}",
                if c.cpu_request.is_empty() {
                    "—"
                } else {
                    &c.cpu_request
                },
                if c.cpu_limit.is_empty() {
                    "없음"
                } else {
                    &c.cpu_limit
                }
            ),
        ),
    ]
}
fn status(code: &str) -> &str {
    match code {
        "ok" => "정상",
        "disabled" => "비활성",
        "unavailable" => "미수집",
        "incomplete" => "불완전",
        "client_missing" => "도구 없음",
        "attach_failed" => "연결 실패",
        "image_pull_failed" => "이미지 pull 실패",
        "forbidden" => "권한 없음",
        "debug_pending" => "이미지 준비 중",
        "target_changed" => "대상 교체",
        "target_identity_unavailable" => "Java PID 확인 불가",
        "policy_denied" => "정책 차단",
        "app_exec_failed" => "exec 실패",
        "debug_failed" => "진단 실패",
        _ => code,
    }
}
fn elapsed(ms: Option<u64>) -> String {
    ms.filter(|v| *v > 0)
        .and_then(|v| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(v)))
        .map(age)
        .unwrap_or_else(|| "—".into())
}
fn growth(c: &data::Container) -> String {
    let Some(native) = &c.diagnostics.native else {
        return "NMT 증가 비교: 진단 대기 중 · 4 전체에서 기존 exec 확인".into();
    };
    if native.nmt_status != "ok" {
        return format!(
            "NMT 증가 비교: {} · 자세한 상태는 2 NMT",
            status(&native.nmt_status)
        );
    }
    let mut changes: Vec<_> = native
        .nmt
        .iter()
        .filter(|(name, _)| name.as_str() != "total")
        .filter_map(|(name, n)| n.committed_delta_bytes.map(|v| (name, v)))
        .collect();
    if changes.is_empty() {
        return "NMT 증가 비교: 기준 수집 대기 중".into();
    }
    changes.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
    let positive: Vec<_> = changes
        .iter()
        .filter(|(_, v)| *v > 0)
        .take(2)
        .map(|(name, value)| format!("{} {}", name, signed_bytes(Some(*value as f64))))
        .collect();
    if positive.is_empty() {
        "NMT 확보량: 기준 대비 증가 없음 (RSS 증가와 별도)".into()
    } else {
        format!("NMT 확보 증가: {}", positive.join(" · "))
    }
}
fn collection_status(c: &data::Container) -> String {
    if let Some(n) = &c.diagnostics.native {
        format!(
            "NMT {} / 매핑 {} · 수집 {} · 기준 NMT {} / RSS {}",
            status(&n.nmt_status),
            status(&n.smaps_status),
            elapsed(Some(n.sampled_at_ms)),
            elapsed(n.nmt_baseline_at_ms),
            elapsed(n.mapping_baseline_at_ms)
        )
    } else if c.diagnostics.error.is_some() {
        "exec 진단 오류 · Prometheus 값 표시 중 · 4 전체에서 오류 확인".into()
    } else if c
        .diagnostics
        .deep
        .iter()
        .any(|l| l.contains("tracking is not enabled"))
    {
        "NMT 비활성 · 매핑 미수집 · 4 전체에서 기존 exec 확인".into()
    } else {
        "NMT / 매핑 진단 대기 또는 미사용 · 4 전체에서 기존 exec 확인".into()
    }
}
fn normalize(mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    for line in &mut lines {
        for span in &mut line.spans {
            span.content = clean(&span.content)
                .replace('\t', "    ")
                .replace('\n', " ")
                .into();
        }
    }
    lines
}
fn simple_lines(m: &Model) -> Vec<Line<'static>> {
    let mut lines = vec![heading("컨테이너 사용량 · Tab 대상 선택")];
    for (index, (p, c)) in targets(m).iter().enumerate() {
        let ws = container_metric(p, &c.name, "container_memory_working_set_bytes");
        lines.push(Line::from(format!(
            "{} {} / {} · WS {} ({})",
            if index == m.focus { "›" } else { " " },
            p.name.rsplit('-').next().unwrap_or(&p.name),
            c.name,
            compact(ws),
            percent(ws, c.limit)
        )));
    }
    if let Some((p, c)) = selected(m) {
        lines.push(heading(format!(
            "{} / {} · 재시작 {}회 {}",
            p.name, c.name, c.restarts, c.last_reason
        )));
        for (label, value, extra) in metric_rows(p, c) {
            lines.push(Line::from(format!("{label}: {value}  {extra}")))
        }
        lines.push(Line::from(growth(c)));
        lines.push(Line::from(collection_status(c)));
    } else {
        lines.push(Line::from("대상 컨테이너 조회 중"));
    }
    normalize(lines)
}

pub(super) fn draw(frame: &mut ratatui::Frame<'_>, model: &mut Model, area: Rect) {
    model.focus = model.focus.min(targets(model).len().saturating_sub(1));
    let block = Block::default()
        .borders(Borders::ALL)
        .title("1 요약 · 2 NMT · 3 매핑 · 4 전체 · Tab 대상 선택");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 73 || inner.height < 15 {
        let p = Paragraph::new(simple_lines(model)).wrap(Wrap { trim: false });
        model.scroll = model.scroll.min(
            p.line_count(inner.width)
                .saturating_sub(inner.height as usize)
                .min(u16::MAX as usize) as u16,
        );
        frame.render_widget(p.scroll((model.scroll, 0)), inner);
        return;
    }
    model.scroll = 0;
    let targets = targets(model);
    let overview_height = (targets.len() + 1).clamp(2, 4) as u16;
    let areas = Layout::vertical([
        Constraint::Length(overview_height),
        Constraint::Length(1),
        Constraint::Length(8),
        Constraint::Min(1),
    ])
    .split(inner);
    let header = TableRow::new([
        "Pod / 컨테이너",
        "Working set / limit",
        "RSS",
        "RSS 기준 대비",
    ])
    .style(Style::default().fg(Color::Gray));
    let rows = targets.iter().map(|(p, c)| {
        let ws = container_metric(p, &c.name, "container_memory_working_set_bytes");
        let color = match ws.zip(c.limit) {
            Some((v, l)) if l > 0.0 && v / l >= 0.9 => Color::LightRed,
            Some((v, l)) if l > 0.0 && v / l >= 0.85 => Color::Yellow,
            _ => Color::White,
        };
        TableRow::new(vec![
            Cell::from(format!(
                "{} / {}",
                p.name.rsplit('-').next().unwrap_or(&p.name),
                c.name
            )),
            Cell::from(format!(
                "{} / {} ({})",
                compact(ws),
                compact(c.limit),
                percent(ws, c.limit)
            ))
            .style(Style::default().fg(color)),
            Cell::from(compact(rss(p, c))),
            Cell::from(signed_bytes(mapped(c, "mapping_rss_delta_bytes"))),
        ])
    });
    frame.render_stateful_widget(
        Table::new(
            rows,
            [
                Constraint::Min(10),
                Constraint::Length(32),
                Constraint::Length(12),
                Constraint::Length(13),
            ],
        )
        .header(header)
        .column_spacing(1)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› "),
        areas[0],
        &mut TableState::default().with_selected((!targets.is_empty()).then_some(model.focus)),
    );
    let Some((p, c)) = selected(model) else {
        frame.render_widget(Paragraph::new("대상 컨테이너 조회 중"), areas[1]);
        return;
    };
    frame.render_widget(
        Paragraph::new(format!(
            "{} / {} · 재시작 {}회 {}{}",
            p.name,
            c.name,
            c.restarts,
            c.last_reason,
            if p.deleting {
                " · 종료 중"
            } else if c.running {
                ""
            } else {
                " · 실행 중 아님"
            }
        ))
        .style(Style::default().fg(Color::Cyan)),
        areas[1],
    );
    let rows = metric_rows(p, c)
        .into_iter()
        .map(|(label, value, delta)| TableRow::new([label, value, delta]));
    frame.render_widget(
        Table::new(
            rows,
            [
                Constraint::Percentage(29),
                Constraint::Percentage(39),
                Constraint::Percentage(32),
            ],
        )
        .header(
            TableRow::new(["핵심 항목", "현재", "기준 대비 / 보조 정보"])
                .style(Style::default().fg(Color::Gray)),
        )
        .column_spacing(1),
        areas[2],
    );
    let advisory = if let Some(count) =
        container_metric(p, &c.name, "container_oom_events_total").filter(|v| *v > 0.0)
    {
        Line::styled(
            format!(
                "OOM 이벤트 누적 {count:.0}회 · 최근 종료 원인 {}",
                if c.last_reason.is_empty() {
                    "미수집"
                } else {
                    &c.last_reason
                }
            ),
            Style::default().fg(Color::Yellow),
        )
    } else if let Some(warning) = model.snapshot.as_ref().and_then(|s| s.warnings.first()) {
        Line::styled(
            format!("수집 참고: {}", clean(warning)),
            Style::default().fg(Color::Yellow),
        )
    } else {
        Line::styled(
            "— 미수집 · NMT 확보량과 RSS는 다른 기준이며 누수 판정값이 아닙니다",
            Style::default().fg(Color::DarkGray),
        )
    };
    let notes = normalize(vec![
        Line::from(growth(c)),
        Line::from(collection_status(c)),
        advisory,
    ]);
    frame.render_widget(Paragraph::new(notes), areas[3]);
}

pub(super) fn nmt_lines(model: &Model) -> Vec<Line<'static>> {
    let Some((p, c)) = selected(model) else {
        return vec![Line::from("대상 컨테이너 조회 중")];
    };
    let mut lines = vec![
        heading(format!("{} / {} · Tab 대상 변경", p.name, c.name)),
        Line::from(collection_status(c)),
    ];
    let Some(n) = &c.diagnostics.native else {
        lines.push(Line::from(
            "임시 JDK 진단 미수집 · 기존 앱 exec 결과는 4 전체에서 확인",
        ));
        return normalize(lines);
    };
    lines.push(Line::from(format!(
        "NMT 기준 {} / 매핑 기준 {} · PID {}",
        elapsed(n.nmt_baseline_at_ms),
        elapsed(n.mapping_baseline_at_ms),
        n.pid
    )));
    lines.push(Line::from(
        "NMT는 JVM 확보량입니다. RSS와 합산하거나 차이를 누수량으로 해석하지 마세요.",
    ));
    lines.push(Line::from(""));
    lines.push(heading(format!(
        "{:<24} {:>13} {:>13} {:>16}",
        "Area", "committed", "reserved", "committed Δ"
    )));
    if let Some(total) = n.nmt.get("total") {
        lines.push(Line::from(format!(
            "{:<24} {:>13} {:>13} {:>16}",
            "TOTAL",
            compact(Some(total.committed_bytes as f64)),
            compact(Some(total.reserved_bytes as f64)),
            signed_bytes(total.committed_delta_bytes.map(|v| v as f64))
        )));
    }
    let mut categories: Vec<_> = n
        .nmt
        .iter()
        .filter(|(key, _)| key.as_str() != "total")
        .collect();
    categories.sort_by_key(|(_, n)| std::cmp::Reverse(n.committed_delta_bytes.unwrap_or(0)));
    for (category, value) in categories {
        lines.push(Line::from(format!(
            "{:<24} {:>13} {:>13} {:>16}",
            category,
            compact(Some(value.committed_bytes as f64)),
            compact(Some(value.reserved_bytes as f64)),
            signed_bytes(value.committed_delta_bytes.map(|v| v as f64))
        )));
    }
    if let Some(error) = &c.diagnostics.error {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            clean(error),
            Style::default().fg(Color::Yellow),
        ));
    }
    normalize(lines)
}

pub(super) fn mapping_lines(model: &Model) -> Vec<Line<'static>> {
    let Some((p, c)) = selected(model) else {
        return vec![Line::from("대상 컨테이너 조회 중")];
    };
    let mut lines = vec![
        heading(format!("{} / {} · Tab 대상 변경", p.name, c.name)),
        Line::from(collection_status(c)),
    ];
    let Some(n) = &c.diagnostics.native else {
        lines.push(Line::from("매핑별 RSS 미수집 · 4 전체에서 exec 상태 확인"));
        return normalize(lines);
    };
    lines.push(Line::from(if n.attribution_status=="nmt_detail_unavailable"{"NMT summary: 주소별 JVM 영역은 미식별. NativeMemoryTracking=detail로 시작하면 귀속 가능."}else{"NMT 주소 범위 안에 매핑 전체가 포함될 때만 귀속합니다. 경계가 겹치면 미식별입니다."}));
    for (label, key) in [
        ("전체 매핑 RSS", "mapping_rss_bytes"),
        ("Anonymous 페이지", "mapping_anonymous_bytes"),
        ("익명 매핑 RSS (Java heap 포함)", "mapping_anon_rss_bytes"),
        (
            "[heap] RSS (Java heap 아님)",
            "mapping_native_heap_rss_bytes",
        ),
        ("파일 매핑 RSS", "mapping_file_rss_bytes"),
        (
            "Java Heap RSS (NMT 주소 확인)",
            "mapping_nmt_java_heap_rss_bytes",
        ),
        (
            "Thread Stack RSS (NMT 주소 확인)",
            "mapping_nmt_thread_stack_rss_bytes",
        ),
    ] {
        lines.push(row(label, compact(n.metrics.get(key).copied())));
    }
    lines.push(Line::from(""));
    lines.push(heading(format!(
        "RSS 상위 매핑 · 전체 {}개는 dump에 보존",
        n.mappings.len()
    )));
    let mut mappings: Vec<_> = n.mappings.iter().collect();
    mappings.sort_by_key(|m| std::cmp::Reverse(m.rss_bytes));
    for mapping in mappings.into_iter().take(30) {
        lines.push(Line::from(format!(
            "{}-{} {} · RSS {} · anon {} · {} {}",
            mapping.start,
            mapping.end,
            mapping.permissions,
            compact(Some(mapping.rss_bytes as f64)),
            compact(Some(mapping.anonymous_bytes as f64)),
            mapping.nmt_category.as_deref().unwrap_or("영역 미식별"),
            mapping.name
        )));
    }
    if let Some(error) = &c.diagnostics.error {
        lines.push(Line::styled(
            clean(error),
            Style::default().fg(Color::Yellow),
        ));
    }
    normalize(lines)
}
