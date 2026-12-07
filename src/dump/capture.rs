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
            let mut p = Point::sample(s, &snapshot.cluster_labels);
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
    for line in d.lightweight.lines() {
        if line.starts_with("IDENTITY ") {
            continue;
        }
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
            } else {
                lightweight_unit(source, metric_key)
            };
            let name = format!("{}_{}", source, metric_key.replace('.', "_"));
            let mut p = Point::gauge(&name, Some(value), unit);
            p.source = source.into();
            p.sample_at_ms = d.light_at.map(model::millis);
            points.push(p);
        }
    }
    for line in &d.deep {
        if d.native.is_none() && line.contains("reserved=") {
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
    if let Some(native) = &d.native {
        for (metric, value, status) in [
            (
                "jcmd_available",
                match native.nmt_status.as_str() {
                    "ok" | "disabled" | "attach_failed" => Some(1.0),
                    "client_missing" => Some(0.0),
                    _ => None,
                },
                native.nmt_status.as_str(),
            ),
            (
                "jvm_nmt_available",
                match native.nmt_status.as_str() {
                    "ok" => Some(1.0),
                    "disabled" => Some(0.0),
                    _ => None,
                },
                native.nmt_status.as_str(),
            ),
        ] {
            let mut p = Point::gauge(metric, value, "boolean");
            p.source = "jcmd".into();
            p.sample_at_ms = Some(native.sampled_at_ms);
            if value.is_none() || value == Some(0.0) {
                p.status = status.into();
            }
            points.push(p);
        }
        let mut payload = Point::gauge("native_snapshot", None, "json");
        payload.status = "ok".into();
        payload.source = "native".into();
        payload.sample_at_ms = Some(native.sampled_at_ms);
        payload.labels.insert(
            "json".into(),
            serde_json::to_string(native).unwrap_or_default(),
        );
        points.push(payload);
        for (metric, value) in &native.metrics {
            let mut p = Point::gauge(
                metric,
                Some(*value),
                if metric.ends_with("_bytes") {
                    "bytes"
                } else {
                    "count"
                },
            );
            p.source = "smaps_mappings".into();
            p.sample_at_ms = Some(native.sampled_at_ms);
            points.push(p);
        }
        for (category, allocation) in &native.nmt {
            for (field, value) in [
                ("reserved_bytes", Some(allocation.reserved_bytes as f64)),
                ("committed_bytes", Some(allocation.committed_bytes as f64)),
                (
                    "reserved_delta_bytes",
                    allocation.reserved_delta_bytes.map(|v| v as f64),
                ),
                (
                    "committed_delta_bytes",
                    allocation.committed_delta_bytes.map(|v| v as f64),
                ),
            ] {
                let mut p = Point::gauge(&format!("jvm_nmt_{field}"), value, "bytes");
                p.source = "jcmd_nmt".into();
                p.sample_at_ms = Some(native.sampled_at_ms);
                p.labels.insert("category".into(), category.clone());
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

fn lightweight_unit(source: &str, key: &str) -> &'static str {
    // The diagnostic display may omit memory.stat's header. Classify fields by
    // meaning, rather than carrying memory.events' units into subsequent stats.
    if source == "cgroup" {
        match key.strip_prefix("total_").unwrap_or(key) {
            "memory.current"
            | "memory.max"
            | "memory.usage_in_bytes"
            | "memory.limit_in_bytes"
            | "anon"
            | "file"
            | "kernel"
            | "kernel_stack"
            | "pagetables"
            | "sock"
            | "shmem"
            | "file_mapped"
            | "file_dirty"
            | "file_writeback"
            | "inactive_anon"
            | "active_anon"
            | "inactive_file"
            | "active_file"
            | "slab_reclaimable"
            | "slab_unreclaimable"
            | "rss"
            | "cache" => "bytes",
            "PID" | "memory.failcnt" | "low" | "high" | "max" | "oom" | "oom_kill"
            | "oom_group_kill" => "count",
            _ => "unknown",
        }
    } else if source == "proc_status" && key == "Threads" {
        "count"
    } else {
        "unknown"
    }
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

    #[test]
    fn diagnostic_units_do_not_leak_from_events_into_memory_stats() {
        let scope = Scope {
            mode: "memory".into(),
            context: "c".into(),
            prometheus: "p".into(),
            namespace: "ns".into(),
            workload: "w".into(),
        };
        let lightweight = "PID 1\nSTATUS: Threads: 613\nSTATUS: RssAnon: 2048 kB\nSMAPS: Pss: 1024 kB\nmemory.current\n3145728\nmemory.max\n3221225472\nmemory.events\nlow 0\nhigh 1\nmax 2\noom 3\noom_kill 1\nanon 2097152\nactive_anon 2097152\nfile_dirty 4096\nslab_reclaimable 8192\nslab_unreclaimable 16384\nfuture_metric 7";
        // Both the raw header and the display format that omits it must work.
        for text in [
            lightweight.to_string(),
            lightweight.replace("\nanon ", "\nmemory.stat\nanon "),
        ] {
            let d = Diagnostics {
                lightweight: text,
                ..Diagnostics::default()
            };
            let batch = diagnostic(&scope, "pod", "web", "id", &d);
            for (metric, value, unit) in [
                ("cgroup_PID", 1.0, "count"),
                ("proc_status_Threads", 613.0, "count"),
                ("proc_status_RssAnon", 2097152.0, "bytes"),
                ("proc_smaps_Pss", 1048576.0, "bytes"),
                ("cgroup_memory_current", 3145728.0, "bytes"),
                ("cgroup_memory_max", 3221225472.0, "bytes"),
                ("cgroup_high", 1.0, "count"),
                ("cgroup_max", 2.0, "count"),
                ("cgroup_oom", 3.0, "count"),
                ("cgroup_oom_kill", 1.0, "count"),
                ("cgroup_anon", 2097152.0, "bytes"),
                ("cgroup_active_anon", 2097152.0, "bytes"),
                ("cgroup_file_dirty", 4096.0, "bytes"),
                ("cgroup_slab_reclaimable", 8192.0, "bytes"),
                ("cgroup_slab_unreclaimable", 16384.0, "bytes"),
                ("cgroup_future_metric", 7.0, "unknown"),
            ] {
                let point = batch.points.iter().find(|p| p.metric == metric).unwrap();
                assert_eq!(point.unit, unit, "{metric}");
                assert_eq!(point.value, Some(value), "{metric}");
            }
        }
        let d = Diagnostics {
            lightweight: "PID 1\nmemory.usage_in_bytes\n2097152\nmemory.limit_in_bytes\n3221225472\nmemory.failcnt\n3\ntotal_rss 1048576\ntotal_cache 4096\ntotal_inactive_file 2048".into(),
            ..Diagnostics::default()
        };
        let batch = diagnostic(&scope, "pod", "web", "id", &d);
        assert!(batch.points.iter().all(|p| p.unit
            == if ["cgroup_PID", "cgroup_memory_failcnt"].contains(&p.metric.as_str()) {
                "count"
            } else {
                "bytes"
            }));
    }
}
