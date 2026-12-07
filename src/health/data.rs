use super::HealthArgs;
use crate::{
    command::{policy_denied, Runner},
    memory::data::{self as kube, items_at, quantity, text, Prometheus, Sample},
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

const STALE_SECS: f64 = 90.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Ok,
    Info,
    Unknown,
    Warning,
    Critical,
}
impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "정상",
            Self::Info => "참고",
            Self::Unknown => "미확인",
            Self::Warning => "경고",
            Self::Critical => "위험",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Row {
    pub severity: Severity,
    pub name: String,
    pub current: String,
    pub average: String,
    pub detail: Vec<String>,
}

#[derive(Clone)]
pub struct Report {
    pub nodes: Vec<Row>,
    pub apps: Vec<Row>,
    pub at: SystemTime,
    pub notices: Vec<String>,
    pub observations: Vec<crate::dump::model::Point>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct App {
    namespace: String,
    kind: String,
    name: String,
}
impl App {
    fn label(&self) -> String {
        format!("{}/{} / {}", self.namespace, self.kind, self.name)
    }
}

fn alias(expr: &str, name: &str) -> String {
    format!("label_replace(({expr}),\"__name__\",\"health_{name}\",\"\",\"\")")
}

pub fn memory_query() -> String {
    [
        "{__name__=~\"container_memory_working_set_bytes|container_memory_rss|container_memory_cache|container_start_time_seconds|jvm_memory_used_bytes|jvm_memory_committed_bytes|jvm_buffer_memory_used_bytes\"}".to_string(),
        alias("avg_over_time(container_memory_working_set_bytes[5m])","memory_avg"),
        alias("timestamp(container_memory_working_set_bytes)","memory_ts"),
    ].join(" or on(__name__) ")
}

pub fn node_query(cluster_labels: &[String]) -> String {
    let mut parts = vec!["node_uname_info".to_string()];
    for (prefix, counter) in [
        ("root_cpu", "container_cpu_usage_seconds_total{id=\"/\"}"),
        ("kubelet_cpu", "node_cpu_usage_seconds_total"),
    ] {
        parts.push(alias(
            &format!("irate({counter}[5m])"),
            &format!("{prefix}_now"),
        ));
        parts.push(alias(
            &format!("rate({counter}[5m])"),
            &format!("{prefix}_avg"),
        ));
        parts.push(alias(
            &format!("timestamp({counter})"),
            &format!("{prefix}_ts"),
        ));
    }
    let grouping = ["instance", "job", "node"]
        .into_iter()
        .chain(cluster_labels.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(",");
    for (suffix, rate) in [("now", "irate"), ("avg", "rate")] {
        parts.push(alias(
            &format!(
                "sum by({grouping}) (1 - {rate}(node_cpu_seconds_total{{mode=\"idle\"}}[5m]))"
            ),
            &format!("exporter_cpu_{suffix}"),
        ));
    }
    parts.push(alias(
        &format!("max by({grouping}) (timestamp(node_cpu_seconds_total{{mode=\"idle\"}}))"),
        "exporter_cpu_ts",
    ));
    parts.push(alias("node_memory_working_set_bytes", "kubelet_memory_now"));
    parts.push(alias(
        "avg_over_time(node_memory_working_set_bytes[5m])",
        "kubelet_memory_avg",
    ));
    parts.push(alias(
        "timestamp(node_memory_working_set_bytes)",
        "kubelet_memory_ts",
    ));
    parts.push(alias(
        "node_memory_MemTotal_bytes - node_memory_MemAvailable_bytes",
        "exporter_memory_now",
    ));
    parts.push(alias("avg_over_time(node_memory_MemTotal_bytes[5m]) - avg_over_time(node_memory_MemAvailable_bytes[5m])","exporter_memory_avg"));
    parts.push(alias(
        "timestamp(node_memory_MemAvailable_bytes)",
        "exporter_memory_ts",
    ));
    // Set operators normally ignore the metric name. Include it explicitly so
    // current/average/timestamp vectors with identical scrape labels all survive.
    parts.join(" or on(__name__) ")
}

fn list(r: &Runner, ctx: &str, resource: &str) -> Result<Vec<Value>> {
    let d = kube::kubectl(r, ctx, &["get", resource, "-A", "-o", "json"])?;
    Ok(items_at(&d, "/items").to_vec())
}

pub fn collect(r: &Runner, ctx: &str, p: &Prometheus, args: &HealthArgs) -> Result<Report> {
    let nodes = list(r, ctx, "nodes")?;
    let pods = list(r, ctx, "pods")?;
    let rs = list(r, ctx, "replicasets.apps")?;
    let mut inventory = vec![];
    let mut notices = vec![];
    for (resource, kind) in [
        ("deployments.apps", "Deployment"),
        ("rollouts.argoproj.io", "Rollout"),
        ("statefulsets.apps", "StatefulSet"),
        ("daemonsets.apps", "DaemonSet"),
        ("jobs.batch", "Job"),
    ] {
        match list(r, ctx, resource) {
            Ok(items) => {
                for item in items {
                    inventory.push((kind.to_string(), item));
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if policy_denied(&msg) {
                    return Err(e);
                }
                if resource == "rollouts.argoproj.io"
                    && (msg.contains("doesn't have a resource type")
                        || msg.contains("could not find the requested resource"))
                {
                    continue;
                }
                notices.push(format!(
                    "{kind} 전체 목록 조회 실패 · 소유 정보는 Pod 기준으로 표시: {msg}"
                ));
            }
        }
    }
    let memory = kube::query(r, ctx, p, &memory_query())?;
    let node = kube::query(r, ctx, p, &node_query(&args.cluster_labels))?;
    kube::validate_cluster(memory.iter().chain(&node), &args.cluster_labels)?;
    let app_rows = app_rows(&pods, &rs, &inventory, &memory, args);
    let node_rows = node_rows(&nodes, &memory, &node, args);
    let mut observations = dump_observations(
        &pods,
        &rs,
        &inventory,
        &nodes,
        &memory,
        &node,
        &args.cluster_labels,
    );
    for (name, value) in [
        ("app_memory_warning_percent", args.app_memory_warning),
        ("app_memory_critical_percent", args.app_memory_critical),
        ("node_cpu_warning_percent", args.node_cpu_warning),
        ("node_cpu_critical_percent", args.node_cpu_critical),
        ("node_memory_warning_percent", args.node_memory_warning),
        ("node_memory_critical_percent", args.node_memory_critical),
    ] {
        observations.push(crate::dump::model::Point::gauge(
            name,
            Some(value),
            "percent",
        ));
    }
    for row in app_rows.iter().chain(&node_rows) {
        let mut p = crate::dump::model::Point::gauge(
            "health_severity",
            Some(row.severity as u8 as f64),
            "severity_code",
        );
        p.workload = row.name.clone();
        p.status = match row.severity {
            Severity::Ok => "ok",
            Severity::Info => "info",
            Severity::Unknown => "unknown",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
        .into();
        observations.push(p);
    }
    if memory.is_empty() {
        notices.push(
            "앱 메모리 지표가 수집되지 않습니다. 미확인은 정상으로 간주하지 않습니다.".into(),
        );
    }
    observations.push(crate::dump::model::Point::gauge(
        "collection_warning_count",
        Some(notices.len() as f64),
        "count",
    ));
    Ok(Report {
        nodes: node_rows,
        apps: app_rows,
        at: SystemTime::now(),
        notices,
        observations,
    })
}

fn dump_observations(
    pods: &[Value],
    rs: &[Value],
    inventory: &[(String, Value)],
    nodes: &[Value],
    memory: &[Sample],
    node: &[Sample],
    cluster_labels: &[String],
) -> Vec<crate::dump::model::Point> {
    use crate::dump::model::Point;
    let owners = owner_map(rs, inventory);
    let mut points = vec![];
    for sample in memory.iter().chain(node) {
        let mut p = Point::sample(sample, cluster_labels);
        if !p.pod.is_empty() {
            let Some(pod) = pods.iter().find(|v| {
                text(v, "/metadata/namespace") == p.namespace && text(v, "/metadata/name") == p.pod
            }) else {
                continue;
            };
            if sample.metric().starts_with("container_")
                && (p.container.is_empty() || p.container == "POD")
            {
                continue;
            }
            p.workload = pod_app(pod, &owners).label();
            p.node = text(pod, "/spec/nodeName").into();
            if let Some(status) = items_at(pod, "/status/containerStatuses")
                .iter()
                .chain(items_at(pod, "/status/initContainerStatuses"))
                .chain(items_at(pod, "/status/ephemeralContainerStatuses"))
                .find(|v| text(v, "/name") == p.container)
            {
                let id = text(status, "/containerID");
                let suffix = id.split_once("://").map(|(_, s)| s).unwrap_or("");
                if sample.label("id").starts_with('/')
                    && !suffix.is_empty()
                    && !sample.label("id").contains(suffix)
                {
                    continue;
                }
                p.container_id = id.into();
            }
        }
        points.push(p);
    }
    for pod in pods {
        let app = pod_app(pod, &owners);
        for c in items_at(pod, "/spec/containers")
            .iter()
            .chain(items_at(pod, "/spec/initContainers"))
        {
            for (metric, pointer, unit) in [
                ("memory_limit_bytes", "/resources/limits/memory", "bytes"),
                (
                    "memory_request_bytes",
                    "/resources/requests/memory",
                    "bytes",
                ),
                ("cpu_limit_cores", "/resources/limits/cpu", "cores"),
                ("cpu_request_cores", "/resources/requests/cpu", "cores"),
            ] {
                let mut p = Point::gauge(
                    metric,
                    c.pointer(pointer)
                        .and_then(Value::as_str)
                        .and_then(quantity),
                    unit,
                );
                p.namespace = app.namespace.clone();
                p.workload = app.label();
                p.pod = text(pod, "/metadata/name").into();
                p.container = text(c, "/name").into();
                p.container_id = items_at(pod, "/status/containerStatuses")
                    .iter()
                    .chain(items_at(pod, "/status/initContainerStatuses"))
                    .find(|s| text(s, "/name") == p.container)
                    .map(|s| text(s, "/containerID").to_string())
                    .unwrap_or_default();
                p.node = text(pod, "/spec/nodeName").into();
                points.push(p);
            }
        }
    }
    for node in nodes {
        for (metric, pointer, unit) in [
            ("node_cpu_capacity_cores", "/status/capacity/cpu", "cores"),
            (
                "node_memory_capacity_bytes",
                "/status/capacity/memory",
                "bytes",
            ),
            (
                "node_memory_allocatable_bytes",
                "/status/allocatable/memory",
                "bytes",
            ),
        ] {
            let mut p = Point::gauge(metric, quantity(text(node, pointer)), unit);
            p.node = text(node, "/metadata/name").into();
            points.push(p);
        }
    }
    points
}

pub fn assess(
    average: Option<f64>,
    capacity: Option<f64>,
    timestamp: Option<f64>,
    warning: f64,
    critical: f64,
    now: f64,
) -> (Severity, String) {
    let Some(timestamp) = timestamp else {
        return (Severity::Unknown, "샘플 수집 시각 미확인".into());
    };
    if now - timestamp > STALE_SECS || timestamp > now + 30.0 {
        return (
            Severity::Unknown,
            format!(
                "샘플이 오래되었거나 시각이 잘못됨 ({:.0}초)",
                now - timestamp
            ),
        );
    }
    let Some(capacity) = capacity.filter(|v| v.is_finite() && *v > 0.0) else {
        return (
            Severity::Unknown,
            "limit/용량 미설정 · 비율 판정 생략".into(),
        );
    };
    let Some(average) = average.filter(|v| v.is_finite() && *v >= 0.0) else {
        return (Severity::Unknown, "5분 평균 미수집".into());
    };
    let pct = 100.0 * average / capacity;
    if pct >= critical {
        (
            Severity::Critical,
            format!("5분 평균 {pct:.1}% ≥ 위험 {critical:.1}%"),
        )
    } else if pct >= warning {
        (
            Severity::Warning,
            format!("5분 평균 {pct:.1}% ≥ 경고 {warning:.1}%"),
        )
    } else {
        (Severity::Ok, format!("5분 평균 {pct:.1}%"))
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn namespace(s: &Sample) -> &str {
    ["namespace", "kubernetes_namespace", "k8s_namespace_name"]
        .iter()
        .map(|k| s.label(k))
        .find(|v| !v.is_empty())
        .unwrap_or("")
}
fn max_metric<'a>(samples: impl Iterator<Item = &'a Sample>, metric: &str) -> Option<f64> {
    samples
        .filter(|s| s.metric() == metric && s.value.is_finite() && s.value >= 0.0)
        .map(|s| s.value)
        .reduce(f64::max)
}
pub fn mib(n: Option<f64>) -> String {
    n.filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| format!("{:.1}MiB", v / 1048576.0))
        .unwrap_or_else(|| "—".into())
}
fn ratio(n: Option<f64>, d: Option<f64>) -> String {
    match (n, d) {
        (Some(n), Some(d)) if d > 0.0 => format!("{:.1}%", 100.0 * n / d),
        _ => "—".into(),
    }
}
fn controller(v: &Value) -> Option<&Value> {
    items_at(v, "/metadata/ownerReferences")
        .iter()
        .find(|o| o["controller"].as_bool() == Some(true))
}

fn owner_map(rs: &[Value], inventory: &[(String, Value)]) -> BTreeMap<(String, String), App> {
    let mut owners = BTreeMap::new();
    for (kind, item) in inventory {
        owners.insert(
            (
                text(item, "/metadata/namespace").into(),
                text(item, "/metadata/uid").into(),
            ),
            App {
                namespace: text(item, "/metadata/namespace").into(),
                kind: kind.clone(),
                name: text(item, "/metadata/name").into(),
            },
        );
    }
    for set in rs {
        let ns = text(set, "/metadata/namespace");
        let app = controller(set).map(|o| {
            owners
                .get(&(ns.into(), text(o, "/uid").into()))
                .cloned()
                .unwrap_or_else(|| App {
                    namespace: ns.into(),
                    kind: text(o, "/kind").into(),
                    name: text(o, "/name").into(),
                })
        });
        if let Some(app) = app {
            owners.insert((ns.into(), text(set, "/metadata/uid").into()), app);
        }
    }
    owners
}

fn pod_app(pod: &Value, owners: &BTreeMap<(String, String), App>) -> App {
    let ns = text(pod, "/metadata/namespace");
    controller(pod)
        .map(|o| {
            owners
                .get(&(ns.into(), text(o, "/uid").into()))
                .cloned()
                .unwrap_or_else(|| App {
                    namespace: ns.into(),
                    kind: text(o, "/kind").into(),
                    name: text(o, "/name").into(),
                })
        })
        .unwrap_or_else(|| App {
            namespace: ns.into(),
            kind: "Pod".into(),
            name: text(pod, "/metadata/name").into(),
        })
}

pub fn app_rows(
    pods: &[Value],
    rs: &[Value],
    inventory: &[(String, Value)],
    samples: &[Sample],
    args: &HealthArgs,
) -> Vec<Row> {
    let owners = owner_map(rs, inventory);
    let mut apps = BTreeMap::<App, Vec<&Value>>::new();
    for (kind, item) in inventory {
        apps.entry(App {
            namespace: text(item, "/metadata/namespace").into(),
            kind: kind.clone(),
            name: text(item, "/metadata/name").into(),
        })
        .or_default();
    }
    for pod in pods {
        apps.entry(pod_app(pod, &owners)).or_default().push(pod);
    }
    let mut rows = vec![];
    let epoch = now();
    for (app, pods) in apps {
        let mut severity = Severity::Ok;
        let mut details = vec![];
        let mut current = 0.0;
        let mut average = 0.0;
        let mut limit_sum = 0.0;
        let mut limit_count = 0;
        let mut current_count = 0;
        let mut avg_count = 0;
        let mut active = 0;
        let mut completed = 0;
        let mut peak: Option<f64> = None;
        for pod in &pods {
            let phase = text(pod, "/status/phase");
            let pn = text(pod, "/metadata/name");
            let node = text(pod, "/spec/nodeName");
            if matches!(phase, "Succeeded" | "Failed") {
                completed += 1;
                details.push(format!(
                    "{pn} · {phase} · 종료 Pod는 현재 사용량·임계값 판정에서 제외"
                ));
                continue;
            }
            let containers: Vec<_> = items_at(pod, "/spec/containers")
                .iter()
                .chain(items_at(pod, "/spec/initContainers"))
                .chain(items_at(pod, "/spec/ephemeralContainers"))
                .collect();
            for container in containers {
                let cn = text(container, "/name");
                let status = items_at(pod, "/status/containerStatuses")
                    .iter()
                    .chain(items_at(pod, "/status/initContainerStatuses"))
                    .chain(items_at(pod, "/status/ephemeralContainerStatuses"))
                    .find(|s| text(s, "/name") == cn);
                if status.is_none_or(|s| s.pointer("/state/running").is_none()) {
                    if items_at(pod, "/spec/containers")
                        .iter()
                        .any(|c| text(c, "/name") == cn)
                    {
                        severity = severity.max(Severity::Unknown);
                        details.push(format!("{pn}/{cn} · {phase} · 미실행/상태 미확인"));
                    }
                    continue;
                }
                active += 1;
                let id = status
                    .map(|s| text(s, "/containerID"))
                    .and_then(|s| s.split_once("://").map(|(_, id)| id));
                let relevant: Vec<_> = samples
                    .iter()
                    .filter(|s| {
                        namespace(s) == app.namespace
                            && s.pod() == pn
                            && kube::container_label(s) == cn
                            && id.is_none_or(|id| {
                                !s.label("id").starts_with('/') || s.label("id").contains(id)
                            })
                    })
                    .collect();
                let get = |metric| max_metric(relevant.iter().copied(), metric);
                let ws = get("container_memory_working_set_bytes");
                let avg = get("health_memory_avg");
                let ts = get("health_memory_ts");
                let limit = container
                    .pointer("/resources/limits/memory")
                    .and_then(Value::as_str)
                    .and_then(quantity)
                    .filter(|v| *v > 0.0);
                let (state, reason) = assess(
                    avg,
                    limit,
                    ts,
                    args.app_memory_warning,
                    args.app_memory_critical,
                    epoch,
                );
                severity = severity.max(state);
                if let Some(v) = ws {
                    current += v;
                    current_count += 1;
                }
                if let Some(v) = avg {
                    average += v;
                    avg_count += 1;
                }
                if let Some(v) = limit {
                    limit_sum += v;
                    limit_count += 1;
                }
                if let (Some(v), Some(l)) = (avg, limit) {
                    peak = Some(peak.map_or(100.0 * v / l, |p| p.max(100.0 * v / l)));
                }
                details.push(format!("[{}] {pn}/{cn} · node={node}", state.name()));
                details.push(format!(
                    "  현재 WS {} ({}) · 5분 평균 {} ({}) · limit {} · RSS {} · cache {}",
                    mib(ws),
                    ratio(ws, limit),
                    mib(avg),
                    ratio(avg, limit),
                    mib(limit),
                    mib(get("container_memory_rss")),
                    mib(get("container_memory_cache"))
                ));
                details.push(format!(
                    "  {reason} · 샘플 경과 {}",
                    ts.map(|ts| format!("{:.0}초", (epoch - ts).max(0.0)))
                        .unwrap_or_else(|| "미확인".into())
                ));
            }
            // Runtime metrics are informational and never substitute for cgroup memory.
            let runtime: Vec<_> = samples
                .iter()
                .filter(|s| {
                    namespace(s) == app.namespace && s.pod() == pn && s.metric().starts_with("jvm_")
                })
                .collect();
            let mut pools = BTreeMap::<(String, String, String, String), f64>::new();
            for s in runtime {
                pools
                    .entry((
                        s.metric().into(),
                        s.label("area").into(),
                        s.label("id").into(),
                        kube::container_label(s).into(),
                    ))
                    .and_modify(|v| *v = v.max(s.value))
                    .or_insert(s.value);
            }
            if !pools.is_empty() {
                let sum = |metric: &str, area: &str| {
                    let values: Vec<_> = pools
                        .iter()
                        .filter(|((m, a, _, _), _)| m == metric && a == area)
                        .map(|(_, v)| *v)
                        .collect();
                    (!values.is_empty()).then(|| values.iter().sum())
                };
                details.push(format!("  {pn} JVM (Pod 단위 참고): heap used/committed {}/{} · non-heap used/committed {}/{} · direct {}",mib(sum("jvm_memory_used_bytes","heap")),mib(sum("jvm_memory_committed_bytes","heap")),mib(sum("jvm_memory_used_bytes","nonheap")),mib(sum("jvm_memory_committed_bytes","nonheap")),mib(pools.iter().filter(|((m,_,id,_),_)|m=="jvm_buffer_memory_used_bytes" && id=="direct").map(|(_,v)|*v).reduce(|a,b|a+b))));
            }
        }
        if active == 0 && severity == Severity::Ok {
            severity = Severity::Info;
            details.push(if pods.is_empty() {
                "소유 Pod 없음 · 0 replica/아직 생성되지 않은 앱".into()
            } else {
                format!("실행 중인 컨테이너 없음 · 종료 Pod {completed}개")
            });
        }
        if active > 0 {
            details.insert(0,format!("실행 컨테이너 {active}개 · 현재 수집 {current_count}개 · 평균 수집 {avg_count}개 · 설정된 limit 합계 {} ({limit_count}/{active}개) · 최악 컨테이너 5분 비율 {}",mib((limit_count>0).then_some(limit_sum)),peak.map(|v|format!("{v:.1}%")).unwrap_or_else(||"—".into())));
        }
        if current_count < active || avg_count < active {
            details.insert(
                0,
                "주의: 합계는 수집된 컨테이너만 포함합니다. 미수집을 0으로 해석하지 마세요.".into(),
            );
        }
        rows.push(Row {
            severity,
            name: app.label(),
            current: mib((current_count > 0).then_some(current)),
            average: format!(
                "{} / {}",
                mib((avg_count > 0).then_some(average)),
                peak.map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| "—".into())
            ),
            detail: details,
        });
    }
    sort(&mut rows);
    rows
}

fn node_for<'a>(s: &Sample, nodes: &'a [Value], infos: &[Sample]) -> Option<&'a str> {
    let instance = s.label("instance");
    let mut candidates = vec![s.label("node"), s.label("kubernetes_node"), instance];
    let host = instance
        .rsplit_once(':')
        .filter(|(_, p)| p.parse::<u16>().is_ok())
        .map(|(h, _)| h.trim_matches(['[', ']']));
    if let Some(host) = host {
        candidates.push(host);
    }
    for info in infos
        .iter()
        .filter(|i| i.metric() == "node_uname_info" && i.label("instance") == instance)
    {
        candidates.push(info.label("nodename"));
    }
    let matches: BTreeSet<_> = nodes
        .iter()
        .filter(|n| {
            let name = text(n, "/metadata/name");
            candidates.iter().filter(|v| !v.is_empty()).any(|v| {
                *v == name
                    || items_at(n, "/status/addresses")
                        .iter()
                        .any(|a| text(a, "/address") == *v)
            })
        })
        .map(|n| text(n, "/metadata/name"))
        .collect();
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

fn node_value(samples: &[Sample], nodes: &[Value], node: &str, metric: &str) -> Option<f64> {
    let relevant: Vec<_> = samples
        .iter()
        .filter(|s| s.metric() == metric && node_for(s, nodes, samples) == Some(node))
        .collect();
    // cAdvisor can expose either cpu="total" or per-CPU counters. Never add both.
    if metric.contains("root_cpu") && !metric.ends_with("_ts") {
        if relevant.iter().any(|s| s.label("cpu") == "total") {
            return max_metric(
                relevant.into_iter().filter(|s| s.label("cpu") == "total"),
                metric,
            );
        }
        let mut cpus = BTreeMap::<&str, f64>::new();
        for s in relevant {
            cpus.entry(s.label("cpu"))
                .and_modify(|v| *v = v.max(s.value))
                .or_insert(s.value);
        }
        return (!cpus.is_empty()).then(|| cpus.values().sum());
    }
    max_metric(relevant.into_iter(), metric)
}

fn node_rows(
    nodes: &[Value],
    memory: &[Sample],
    samples: &[Sample],
    args: &HealthArgs,
) -> Vec<Row> {
    let mut rows = vec![];
    let epoch = now();
    for node in nodes {
        let name = text(node, "/metadata/name");
        let mut detail = vec![];
        let cpu = quantity(text(node, "/status/capacity/cpu"));
        let capacity = quantity(text(node, "/status/capacity/memory"));
        let allocatable = quantity(text(node, "/status/allocatable/memory"));
        let mut cpu_source = "미수집";
        let mut cpu_now = None;
        let mut cpu_avg = None;
        let mut cpu_ts = None;
        for prefix in ["kubelet_cpu", "root_cpu", "exporter_cpu"] {
            let a = node_value(samples, nodes, name, &format!("health_{prefix}_avg"));
            let t = node_value(samples, nodes, name, &format!("health_{prefix}_ts"));
            if a.is_some() && t.is_some_and(|ts| epoch - ts <= STALE_SECS) {
                cpu_source = prefix;
                cpu_now = node_value(samples, nodes, name, &format!("health_{prefix}_now"));
                cpu_avg = a;
                cpu_ts = t;
                break;
            }
        }
        let mut mem_source = "미수집";
        let mut mem_now = None;
        let mut mem_avg = None;
        let mut mem_ts = None;
        for prefix in ["exporter_memory", "kubelet_memory"] {
            let a = node_value(samples, nodes, name, &format!("health_{prefix}_avg"));
            let t = node_value(samples, nodes, name, &format!("health_{prefix}_ts"));
            if a.is_some() && t.is_some_and(|ts| epoch - ts <= STALE_SECS) {
                mem_source = prefix;
                mem_now = node_value(samples, nodes, name, &format!("health_{prefix}_now"));
                mem_avg = a;
                mem_ts = t;
                break;
            }
        }
        if mem_avg.is_none() {
            let root: Vec<_> = memory
                .iter()
                .filter(|s| {
                    s.label("id") == "/"
                        && s.pod().is_empty()
                        && node_for(s, nodes, samples) == Some(name)
                })
                .collect();
            mem_now = max_metric(root.iter().copied(), "container_memory_working_set_bytes");
            mem_avg = max_metric(root.iter().copied(), "health_memory_avg");
            mem_ts = max_metric(root.iter().copied(), "health_memory_ts");
            if mem_avg.is_some() {
                mem_source = "cAdvisor root working set";
            }
        }
        let (cs, cr) = assess(
            cpu_avg,
            cpu,
            cpu_ts,
            args.node_cpu_warning,
            args.node_cpu_critical,
            epoch,
        );
        let (ms, mr) = assess(
            mem_avg,
            allocatable,
            mem_ts,
            args.node_memory_warning,
            args.node_memory_critical,
            epoch,
        );
        let mut severity = cs.max(ms);
        detail.push(format!("CPU · {} · {cr} · source={cpu_source}", cs.name()));
        detail.push(format!(
            "  현재 {} cores ({}) · 5분 평균 {} cores ({}) · capacity {} cores",
            cpu_now
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "—".into()),
            ratio(cpu_now, cpu),
            cpu_avg
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "—".into()),
            ratio(cpu_avg, cpu),
            cpu.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
        ));
        detail.push(format!(
            "Memory · {} · {mr} · source={mem_source}",
            ms.name()
        ));
        detail.push(format!(
            "  현재 {} ({}) · 5분 평균 {} ({}) · allocatable {} · physical capacity {}",
            mib(mem_now),
            ratio(mem_now, allocatable),
            mib(mem_avg),
            ratio(mem_avg, allocatable),
            mib(allocatable),
            mib(capacity)
        ));
        for cond in items_at(node, "/status/conditions") {
            let kind = text(cond, "/type");
            let value = text(cond, "/status");
            detail.push(format!("조건 {kind}={value} · {}", text(cond, "/reason")));
            if kind == "Ready" && value != "True" {
                severity = severity.max(Severity::Critical);
            }
            if matches!(kind, "MemoryPressure" | "DiskPressure" | "PIDPressure") && value == "True"
            {
                severity = severity.max(Severity::Critical);
            }
        }
        rows.push(Row {
            severity,
            name: name.into(),
            current: format!(
                "CPU {} · Mem {}",
                ratio(cpu_now, cpu),
                ratio(mem_now, allocatable)
            ),
            average: format!(
                "CPU {} · Mem {}",
                ratio(cpu_avg, cpu),
                ratio(mem_avg, allocatable)
            ),
            detail,
        });
    }
    sort(&mut rows);
    rows
}

fn sort(rows: &mut [Row]) {
    rows.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.name.cmp(&b.name)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args() -> HealthArgs {
        HealthArgs {
            cluster_labels: vec!["cluster".into()],
            dump: false,
            app_memory_warning: 80.0,
            app_memory_critical: 90.0,
            node_cpu_warning: 80.0,
            node_cpu_critical: 90.0,
            node_memory_warning: 80.0,
            node_memory_critical: 90.0,
        }
    }
    fn sample(metric: &str, value: f64, labels: &[(&str, &str)]) -> Sample {
        let mut labels: BTreeMap<_, _> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        labels.insert("__name__".into(), metric.into());
        Sample {
            labels,
            value,
            time: now(),
        }
    }
    fn pod() -> Value {
        json!({"metadata":{"name":"web-abc-1","namespace":"demo","ownerReferences":[{"uid":"rs-1","controller":true,"kind":"ReplicaSet","name":"web-abc"}]},"spec":{"nodeName":"node-a","containers":[{"name":"web","resources":{"limits":{"memory":"1000Mi"}}}]},"status":{"phase":"Running","containerStatuses":[{"name":"web","containerID":"containerd://current","state":{"running":{}}}]}})
    }
    fn rs() -> Vec<Value> {
        vec![
            json!({"metadata":{"uid":"rs-1","name":"web-abc","namespace":"demo","ownerReferences":[{"uid":"app-1","kind":"Rollout","name":"web","controller":true}]}}),
        ]
    }
    fn inventory() -> Vec<(String, Value)> {
        vec![(
            "Rollout".into(),
            json!({"metadata":{"uid":"app-1","name":"web","namespace":"demo"}}),
        )]
    }
    fn metrics(current: f64, avg: f64) -> Vec<Sample> {
        let labels = [
            ("namespace", "demo"),
            ("pod", "web-abc-1"),
            ("container", "web"),
        ];
        vec![
            sample(
                "container_memory_working_set_bytes",
                current * 1048576.0,
                &labels,
            ),
            sample("health_memory_avg", avg * 1048576.0, &labels),
            sample("health_memory_ts", now(), &labels),
        ]
    }

    #[test]
    fn thresholds_are_inclusive_and_unknown_is_not_healthy() {
        assert_eq!(
            assess(Some(80.0), Some(100.0), Some(1000.0), 80.0, 90.0, 1001.0).0,
            Severity::Warning
        );
        assert_eq!(
            assess(Some(90.0), Some(100.0), Some(1000.0), 80.0, 90.0, 1001.0).0,
            Severity::Critical
        );
        assert_eq!(
            assess(Some(79.9), Some(100.0), Some(1000.0), 80.0, 90.0, 1001.0).0,
            Severity::Ok
        );
        for (avg, limit, ts) in [
            (None, Some(100.0), Some(1000.0)),
            (Some(10.0), None, Some(1000.0)),
            (Some(10.0), Some(0.0), Some(1000.0)),
            (Some(10.0), Some(100.0), Some(1.0)),
            (Some(10.0), Some(100.0), None),
        ] {
            assert_eq!(
                assess(avg, limit, ts, 80.0, 90.0, 1001.0).0,
                Severity::Unknown
            );
        }
    }

    #[test]
    fn averages_drive_app_health_instead_of_current_spikes() {
        let rows = app_rows(
            &[pod()],
            &rs(),
            &inventory(),
            &metrics(990.0, 700.0),
            &args(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "demo/Rollout / web");
        assert_eq!(rows[0].severity, Severity::Ok);
        assert!(rows[0].current.contains("990.0"));
        assert!(rows[0].average.contains("700.0"));
        let rows = app_rows(
            &[pod()],
            &rs(),
            &inventory(),
            &metrics(500.0, 950.0),
            &args(),
        );
        assert_eq!(rows[0].severity, Severity::Critical);
    }

    #[test]
    fn worst_container_cannot_be_hidden_by_a_large_sidecar_limit() {
        let mut p = pod();
        p["spec"]["containers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"sidecar","resources":{"limits":{"memory":"10000Mi"}}}));
        p["status"]["containerStatuses"].as_array_mut().unwrap().push(json!({"name":"sidecar","containerID":"containerd://sidecar","state":{"running":{}}}));
        let mut s = metrics(950.0, 950.0);
        for mut v in metrics(1.0, 1.0) {
            v.labels.insert("container".into(), "sidecar".into());
            s.push(v);
        }
        let row = app_rows(&[p], &rs(), &inventory(), &s, &args()).remove(0);
        assert_eq!(row.severity, Severity::Critical);
        assert!(row.average.contains("95.0%"));
    }

    #[test]
    fn missing_limits_and_metrics_remain_visible() {
        let mut p = pod();
        p["spec"]["containers"][0]["resources"] = json!({});
        let row = app_rows(&[p], &rs(), &inventory(), &metrics(100.0, 100.0), &args()).remove(0);
        assert_eq!(row.severity, Severity::Unknown);
        assert!(row.detail.iter().any(|s| s.contains("미설정")));
        let row = app_rows(&[pod()], &rs(), &inventory(), &[], &args()).remove(0);
        assert_eq!(row.severity, Severity::Unknown);
        assert_eq!(row.current, "—");
    }

    #[test]
    fn completed_jobs_have_no_current_memory_and_zero_replica_apps_are_listed() {
        let mut p = pod();
        p["metadata"]["ownerReferences"] =
            json!([{"uid":"job-1","name":"batch","kind":"Job","controller":true}]);
        p["status"]["phase"] = json!("Succeeded");
        let rows = app_rows(&[p], &rs(), &inventory(), &metrics(900.0, 900.0), &args());
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|r| r.severity == Severity::Info && r.current == "—"));
    }

    #[test]
    fn direct_stateful_daemon_and_job_owners_are_kept_separate_across_namespaces() {
        let pods: Vec<_> = [("StatefulSet", "one"), ("DaemonSet", "two"), ("Job", "one")]
            .into_iter()
            .map(|(kind, ns)| {
                let mut p = pod();
                p["metadata"]["namespace"] = json!(ns);
                p["metadata"]["ownerReferences"] =
                    json!([{"uid":kind,"name":"same","kind":kind,"controller":true}]);
                p
            })
            .collect();
        let rows = app_rows(&pods, &[], &[], &[], &args());
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().any(|r| r.name == "one/StatefulSet / same"));
        assert!(rows.iter().any(|r| r.name == "two/DaemonSet / same"));
        assert!(rows.iter().any(|r| r.name == "one/Job / same"));
    }

    #[test]
    fn old_container_cgroup_samples_do_not_mask_a_restart() {
        let mut samples = metrics(100.0, 100.0);
        for s in &mut samples {
            s.labels
                .insert("id".into(), "/kubepods/cri-containerd-old.scope".into());
        }
        let row = app_rows(&[pod()], &rs(), &inventory(), &samples, &args()).remove(0);
        assert_eq!(row.severity, Severity::Unknown);
        assert_eq!(row.current, "—");
    }

    fn node() -> Value {
        json!({"metadata":{"name":"node-a"},"status":{"capacity":{"cpu":"10","memory":"12000Mi"},"allocatable":{"memory":"10000Mi"},"addresses":[{"address":"10.0.0.1","type":"InternalIP"}],"conditions":[{"type":"Ready","status":"True"}]}})
    }
    fn node_samples() -> Vec<Sample> {
        vec![
            sample(
                "health_root_cpu_now",
                1.0,
                &[("node", "node-a"), ("cpu", "total")],
            ),
            sample(
                "health_root_cpu_avg",
                8.0,
                &[("node", "node-a"), ("cpu", "total")],
            ),
            sample(
                "health_root_cpu_ts",
                now(),
                &[("node", "node-a"), ("cpu", "total")],
            ),
        ]
    }
    #[test]
    fn nodes_use_real_cpu_capacity_and_memory_allocatable() {
        let memory = vec![
            sample(
                "container_memory_working_set_bytes",
                8500.0 * 1048576.0,
                &[("node", "node-a"), ("id", "/")],
            ),
            sample(
                "health_memory_avg",
                9500.0 * 1048576.0,
                &[("node", "node-a"), ("id", "/")],
            ),
            sample(
                "health_memory_ts",
                now(),
                &[("node", "node-a"), ("id", "/")],
            ),
        ];
        let rows = node_rows(&[node()], &memory, &node_samples(), &args());
        let r = &rows[0];
        assert_eq!(r.severity, Severity::Critical);
        assert!(r.current.contains("10.0%"));
        assert!(r.average.contains("80.0%"));
        assert!(r.average.contains("95.0%"));
        assert!(r.detail.iter().any(|s| s.contains("cAdvisor root")));
    }

    #[test]
    fn exporter_ip_is_mapped_to_the_kubernetes_node() {
        let s = sample(
            "health_exporter_cpu_avg",
            5.0,
            &[("instance", "10.0.0.1:9100")],
        );
        let n = vec![node()];
        assert_eq!(node_for(&s, &n, &[]), Some("node-a"));
        let s = sample(
            "health_exporter_cpu_avg",
            5.0,
            &[("instance", "unknown:9100")],
        );
        assert_eq!(node_for(&s, &n, &[]), None);
    }

    #[test]
    fn no_node_metrics_is_unknown_and_pressure_is_an_explicit_critical_condition() {
        assert_eq!(
            node_rows(&[node()], &[], &[], &args())[0].severity,
            Severity::Unknown
        );
        let mut n = node();
        n["status"]["conditions"].as_array_mut().unwrap().push(json!({"type":"MemoryPressure","status":"True","reason":"KubeletHasInsufficientMemory"}));
        assert_eq!(
            node_rows(&[n], &[], &[], &args())[0].severity,
            Severity::Critical
        );
    }

    #[test]
    fn thresholds_reject_nan_inverted_or_out_of_range_values() {
        let mut a = args();
        assert!(a.validate().is_ok());
        a.node_cpu_warning = f64::NAN;
        assert!(a.validate().is_err());
        a = args();
        a.node_memory_warning = 95.0;
        assert!(a.validate().is_err());
        a = args();
        a.app_memory_critical = 101.0;
        assert!(a.validate().is_err());
    }

    #[test]
    fn federated_clusters_are_not_combined() {
        let a = sample("health_memory_avg", 1.0, &[("site_cluster", "a")]);
        let b = sample("health_memory_avg", 1.0, &[("site_cluster", "b")]);
        let labels = vec!["cluster".into(), "site_cluster".into()];
        assert!(kube::validate_cluster([&a, &b].into_iter(), &labels).is_err());
        assert!(node_query(&labels).contains("sum by(instance,job,node,cluster,site_cluster)"));
        let point = crate::dump::model::Point::sample(&a, &labels);
        assert_eq!(
            point.labels.get("site_cluster").map(String::as_str),
            Some("a")
        );
    }

    #[test]
    fn query_unions_keep_current_average_and_timestamp_metrics_distinct() {
        // PromQL set matching excludes __name__ by default; a bare `or` would
        // silently discard the averages and timestamps with the same labels.
        for query in [memory_query(), node_query(&["cluster".into()])] {
            assert!(query.contains(" or on(__name__) "));
            assert!(!query.replace(" or on(__name__) ", " ").contains(" or "));
        }
    }
}
