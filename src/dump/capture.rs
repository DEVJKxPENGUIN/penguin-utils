use super::model::{self, Batch, Point, Scope};
use crate::memory::data::{Diagnostics, Snapshot};

pub fn memory(scope: &Scope, snapshot: &Snapshot) -> Batch {
    let mut points = vec![Point::gauge(
        "collection_warning_count",
        Some(snapshot.warnings.len() as f64),
        "count",
    )];
    for pod in &snapshot.pods {
        for s in &pod.samples {
            let container = crate::memory::data::container_label(s);
            if s.metric().starts_with("container_")
                && !pod.containers.iter().any(|c| c.name == container)
            {
                continue;
            }
            let mut p = Point::sample(s);
            p.namespace = scope.namespace.clone();
            p.workload = scope.workload.clone();
            p.node = pod.node.clone();
            if let Some(c) = pod.containers.iter().find(|c| c.name == container) {
                let id = c.id.split_once("://").map(|(_, v)| v).unwrap_or("");
                if s.label("id").starts_with('/') && !id.is_empty() && !s.label("id").contains(id) {
                    continue;
                }
                p.container_id = c.id.clone();
            }
            points.push(p);
        }
        for c in &pod.containers {
            if !c.diagnostics.lightweight.is_empty()
                || !c.diagnostics.deep.is_empty()
                || c.diagnostics.error.is_some()
            {
                points.extend(diagnostic(scope, &pod.name, &c.name, &c.id, &c.diagnostics).points);
            }
            for (name, value, unit) in [
                ("memory_limit_bytes", c.limit, "bytes"),
                ("memory_request_bytes", c.request, "bytes"),
                (
                    "cpu_limit_cores",
                    crate::memory::data::quantity(&c.cpu_limit),
                    "cores",
                ),
                (
                    "cpu_request_cores",
                    crate::memory::data::quantity(&c.cpu_request),
                    "cores",
                ),
                ("container_restarts", Some(c.restarts as f64), "count"),
            ] {
                let mut p = Point::gauge(name, value, unit);
                p.namespace = scope.namespace.clone();
                p.workload = scope.workload.clone();
                p.pod = pod.name.clone();
                p.node = pod.node.clone();
                p.container = c.name.clone();
                p.container_id = c.id.clone();
                points.push(p);
            }
        }
    }
    let mut batch = Batch::new(points);
    batch.captured_at_ms = model::millis(snapshot.at);
    batch
}

pub fn diagnostic(scope: &Scope, pod: &str, container: &str, id: &str, d: &Diagnostics) -> Batch {
    let mut points = vec![];
    if !d.deep.is_empty() {
        let missing = d.deep.iter().any(|s| s.contains("jcmd 미설치"));
        let disabled = d.deep.iter().any(|s| s.contains("tracking is not enabled"));
        if missing || disabled {
            let mut p = Point::gauge(
                if missing {
                    "jcmd_available"
                } else {
                    "jvm_nmt_available"
                },
                Some(0.0),
                "boolean",
            );
            p.source = "jcmd".into();
            p.status = if missing {
                "client_missing"
            } else {
                "disabled"
            }
            .into();
            p.sample_at_ms = d.deep_at.map(model::millis);
            points.push(p);
        }
    }
    if let Some(error) = &d.error {
        points.push(Point::error(model::error_kind(error)));
    }
    let mut key = String::new();
    let mut section = "stat";
    for line in d.lightweight.lines() {
        let (source, line) = if let Some(line) = line.strip_prefix("STATUS: ") {
            ("proc_status", line)
        } else if let Some(line) = line.strip_prefix("SMAPS: ") {
            ("proc_smaps", line)
        } else {
            ("cgroup", line)
        };
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 1 && fields[0].starts_with("memory.") {
            key = fields[0].into();
            if key == "memory.events" {
                section = "events";
            } else {
                section = "stat";
            }
            continue;
        }
        let metric_key = if fields.len() == 1 {
            key.as_str()
        } else {
            fields.first().copied().unwrap_or("").trim_end_matches(':')
        };
        let numeric = if fields.len() == 1 {
            fields[0]
        } else {
            fields.get(1).copied().unwrap_or("")
        };
        if let Ok(mut value) = numeric.parse::<f64>() {
            let unit = if fields.last() == Some(&"kB") {
                value *= 1024.0;
                "bytes"
            } else if source == "cgroup" && section != "events" && !metric_key.contains("failcnt") {
                "bytes"
            } else {
                "count"
            };
            let name = format!("{}_{}", source, metric_key.replace('.', "_"));
            let mut p = Point::gauge(&name, Some(value), unit);
            p.source = source.into();
            p.sample_at_ms = d.light_at.map(model::millis);
            points.push(p);
        }
    }
    for line in &d.deep {
        if line.contains("reserved=") {
            let category = if line.starts_with("Total:") {
                Some("Total")
            } else if line.trim_start().starts_with('-') {
                Some(
                    line.trim_start()
                        .trim_start_matches('-')
                        .split('(')
                        .next()
                        .unwrap_or("")
                        .trim(),
                )
            } else {
                None
            };
            if let Some(category) = category {
                for field in ["reserved", "committed"] {
                    if let Some((_, after)) = line.split_once(&format!("{field}=")) {
                        let number: String =
                            after.chars().take_while(char::is_ascii_digit).collect();
                        if let Ok(v) = number.parse::<f64>() {
                            let mut p = Point::gauge(
                                &format!("jvm_nmt_{field}_bytes"),
                                Some(v * 1024.0),
                                "bytes",
                            );
                            p.source = "jcmd_nmt".into();
                            p.labels.insert("category".into(), category.into());
                            p.sample_at_ms = d.deep_at.map(model::millis);
                            points.push(p);
                        }
                    }
                }
            }
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 3 && fields[1] == "=" {
            if let Ok(mut v) = fields[2].parse::<f64>() {
                let unit = if fields[0].contains("StackSize") {
                    v *= 1024.0;
                    "bytes"
                } else if fields[0].contains("Size") {
                    "bytes"
                } else {
                    "count"
                };
                let mut p = Point::gauge(&format!("jvm_flag_{}", fields[0]), Some(v), unit);
                p.source = "jcmd_flags".into();
                p.sample_at_ms = d.deep_at.map(model::millis);
                points.push(p);
            }
        } else if let Some((count, name)) = line.trim().split_once(' ') {
            if let Ok(v) = count.parse::<f64>() {
                let mut p = Point::gauge("jvm_thread_group_count", Some(v), "count");
                p.source = "jcmd_threads".into();
                p.sample_at_ms = d.deep_at.map(model::millis);
                p.labels.insert("group".into(), name.trim().into());
                points.push(p);
            }
        }
    }
    for p in &mut points {
        p.namespace = scope.namespace.clone();
        p.workload = scope.workload.clone();
        p.pod = pod.into();
        p.container = container.into();
        p.container_id = id.into();
    }
    Batch::new(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_sizes_are_numeric_bytes_and_errors_are_categorical() {
        let scope = Scope {
            mode: "memory".into(),
            context: "c".into(),
            prometheus: "p".into(),
            namespace: "ns".into(),
            workload: "w".into(),
        };
        let d = Diagnostics {
            lightweight: "STATUS: VmRSS: 1024 kB\nmemory.current\n2097152".into(),
            deep: vec![
                "- Thread (reserved=123KB, committed=45KB)".into(),
                "ThreadStackSize = 1024".into(),
            ],
            error: Some("Upgrade request required".into()),
            ..Diagnostics::default()
        };
        let b = diagnostic(&scope, "pod", "web", "id", &d);
        assert!(b
            .points
            .iter()
            .any(|p| p.metric == "proc_status_VmRSS" && p.value == Some(1048576.0)));
        assert!(b
            .points
            .iter()
            .any(|p| p.metric == "jvm_nmt_committed_bytes" && p.value == Some(45.0 * 1024.0)));
        assert!(b.points.iter().any(|p| p.status == "upgrade_required"));
    }
}
