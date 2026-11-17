//! Version 2 memory dumps: one completed collector tick per Pod/container row.
use super::model::{self, Batch, Point, Scope};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const BASE: &[&str] = &[
    "working_set_bytes",
    "rss_bytes",
    "usage_bytes",
    "cache_bytes",
    "active_file_bytes",
    "inactive_file_bytes",
    "swap_bytes",
    "memory_request_bytes",
    "memory_limit_bytes",
    "cpu_request_cores",
    "cpu_limit_cores",
    "container_restarts",
    "os_threads",
    "os_processes",
    "oom_events",
    "heap_used_bytes",
    "heap_committed_bytes",
    "heap_max_bytes",
    "nonheap_used_bytes",
    "nonheap_committed_bytes",
    "code_cache_used_bytes",
    "code_cache_committed_bytes",
    "code_cache_max_bytes",
    "direct_buffer_used_bytes",
    "direct_buffer_capacity_bytes",
    "direct_buffer_count",
    "mapped_buffer_used_bytes",
    "mapped_buffer_capacity_bytes",
    "mapped_buffer_count",
    "mapped_nonvolatile_buffer_used_bytes",
    "mapped_nonvolatile_buffer_capacity_bytes",
    "mapped_nonvolatile_buffer_count",
    "java_threads_live",
    "java_threads_daemon",
    "java_threads_peak",
    "java_threads_runnable",
    "java_threads_waiting",
    "java_threads_timed_waiting",
    "java_threads_blocked",
    "java_threads_new",
    "java_threads_terminated",
    "jvm_cpu_count",
    "gc_live_data_bytes",
    "gc_max_data_bytes",
    "heap_post_gc_usage_ratio",
    "process_rss_bytes",
    "process_virtual_bytes",
    "proc_rss_bytes",
    "proc_rss_anon_bytes",
    "proc_rss_file_bytes",
    "proc_rss_shmem_bytes",
    "proc_swap_bytes",
    "proc_threads",
    "smaps_rss_bytes",
    "smaps_pss_bytes",
    "smaps_pss_anon_bytes",
    "smaps_pss_file_bytes",
    "smaps_private_clean_bytes",
    "smaps_private_dirty_bytes",
    "smaps_anonymous_bytes",
    "smaps_anon_huge_pages_bytes",
    "smaps_swap_bytes",
    "cgroup_current_bytes",
    "cgroup_limit_bytes",
    "cgroup_anon_bytes",
    "cgroup_file_bytes",
    "cgroup_kernel_bytes",
    "cgroup_kernel_stack_bytes",
    "cgroup_pagetables_bytes",
    "cgroup_sock_bytes",
    "cgroup_shmem_bytes",
    "cgroup_active_file_bytes",
    "cgroup_inactive_file_bytes",
    "cgroup_oom",
    "cgroup_oom_kill",
    "cgroup_failcnt",
    "jcmd_available",
    "jvm_nmt_available",
    "collection_warning_count",
];
const POOLS: &[&str] = &[
    "heap_eden",
    "heap_old",
    "heap_survivor",
    "metaspace",
    "compressed_class_space",
    "code_non_methods",
    "code_non_profiled",
    "code_profiled",
];
const NMT: &[&str] = &[
    "total",
    "java_heap",
    "class",
    "thread",
    "code",
    "gc",
    "gccardset",
    "compiler",
    "internal",
    "other",
    "symbol",
    "native_memory_tracking",
    "shared_class_space",
    "arena_chunk",
    "tracing",
    "logging",
    "statistics",
    "arguments",
    "module",
    "safepoint",
    "synchronization",
    "serviceability",
    "metaspace",
    "string_deduplication",
    "object_monitors",
];
const FLAGS: &[&str] = &[
    "InitialHeapSize",
    "MaxHeapSize",
    "SoftMaxHeapSize",
    "ThreadStackSize",
    "CompilerThreadStackSize",
    "VMThreadStackSize",
    "MetaspaceSize",
    "MaxMetaspaceSize",
    "MaxDirectMemorySize",
    "ActiveProcessorCount",
    "ParallelGCThreads",
    "ConcGCThreads",
    "CICompilerCount",
];

#[cfg(test)]
pub fn columns() -> Vec<String> {
    columns_for(2)
}
pub fn columns_for(version: u32) -> Vec<String> {
    let mut result: Vec<String> = BASE.iter().map(|s| s.to_string()).collect();
    for pool in POOLS {
        for size in ["used", "committed", "max"] {
            result.push(format!("{pool}_{size}_bytes"));
        }
    }
    for area in NMT {
        for size in ["reserved", "committed"] {
            result.push(format!("nmt_{area}_{size}_bytes"));
        }
    }
    result.extend(FLAGS.iter().map(|name| {
        format!(
            "jvm_flag_{name}_{}",
            if name.contains("Size") {
                "bytes"
            } else {
                "count"
            }
        )
    }));
    if version >= 3 {
        result.extend(crate::memory::native::COLUMNS.iter().map(|s| s.to_string()));
        for area in NMT {
            for size in ["reserved", "committed"] {
                result.push(format!("nmt_{area}_{size}_delta_bytes"));
            }
        }
    }
    result
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Row {
    pub namespace: String,
    pub workload: String,
    pub pod: String,
    pub container: String,
    pub container_id: String,
    pub node: String,
    pub status: String,
    pub runtime_scope: String,
    pub evaluation_at_ms: Option<u64>,
    pub proc_sample_at_ms: Option<u64>,
    pub jcmd_sample_at_ms: Option<u64>,
    pub metrics: BTreeMap<String, f64>,
    pub metric_status: BTreeMap<String, String>,
    pub extras: Vec<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<crate::memory::native::Snapshot>,
}

fn slug(text: &str) -> String {
    let mut result = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            result.push(c.to_ascii_lowercase());
        } else if !result.is_empty() && !result.ends_with('_') {
            result.push('_');
        }
    }
    result.trim_end_matches('_').into()
}
fn pool(id: &str) -> Option<&'static str> {
    Some(match id {
        "G1 Eden Space" | "PS Eden Space" | "Par Eden Space" | "Eden Space" => "heap_eden",
        "G1 Old Gen" | "PS Old Gen" | "CMS Old Gen" | "Tenured Gen" => "heap_old",
        "G1 Survivor Space" | "PS Survivor Space" | "Par Survivor Space" | "Survivor Space" => {
            "heap_survivor"
        }
        "Metaspace" => "metaspace",
        "Compressed Class Space" => "compressed_class_space",
        "CodeHeap 'non-nmethods'" => "code_non_methods",
        "CodeHeap 'non-profiled nmethods'" => "code_non_profiled",
        "CodeHeap 'profiled nmethods'" => "code_profiled",
        _ => return None,
    })
}
fn label<'a>(p: &'a Point, k: &str) -> &'a str {
    p.labels.get(k).map(String::as_str).unwrap_or("")
}

/// Sum distinct pools, but deduplicate identical scrape jobs before summing.
fn names(p: &Point) -> Vec<String> {
    if p.source == "smaps_mappings" {
        return vec![p.metric.clone()];
    }
    let simple = match p.metric.as_str() {
        "container_memory_working_set_bytes" => "working_set_bytes",
        "container_memory_rss" => "rss_bytes",
        "container_memory_usage_bytes" => "usage_bytes",
        "container_memory_cache" => "cache_bytes",
        "container_memory_total_active_file_bytes" => "active_file_bytes",
        "container_memory_total_inactive_file_bytes" => "inactive_file_bytes",
        "container_memory_swap" => "swap_bytes",
        "container_threads" => "os_threads",
        "container_processes" => "os_processes",
        "container_oom_events_total" => "oom_events",
        "jvm_threads_live_threads" => "java_threads_live",
        "jvm_threads_daemon_threads" => "java_threads_daemon",
        "jvm_threads_peak_threads" => "java_threads_peak",
        "system_cpu_count" => "jvm_cpu_count",
        "jvm_gc_live_data_size_bytes" => "gc_live_data_bytes",
        "jvm_gc_max_data_size_bytes" => "gc_max_data_bytes",
        "jvm_memory_usage_after_gc" => "heap_post_gc_usage_ratio",
        "process_resident_memory_bytes" => "process_rss_bytes",
        "process_virtual_memory_bytes" => "process_virtual_bytes",
        "proc_status_VmRSS" => "proc_rss_bytes",
        "proc_status_RssAnon" => "proc_rss_anon_bytes",
        "proc_status_RssFile" => "proc_rss_file_bytes",
        "proc_status_RssShmem" => "proc_rss_shmem_bytes",
        "proc_status_VmSwap" => "proc_swap_bytes",
        "proc_status_Threads" => "proc_threads",
        "proc_smaps_Rss" => "smaps_rss_bytes",
        "proc_smaps_Pss" => "smaps_pss_bytes",
        "proc_smaps_Pss_Anon" => "smaps_pss_anon_bytes",
        "proc_smaps_Pss_File" => "smaps_pss_file_bytes",
        "proc_smaps_Private_Clean" => "smaps_private_clean_bytes",
        "proc_smaps_Private_Dirty" => "smaps_private_dirty_bytes",
        "proc_smaps_Anonymous" => "smaps_anonymous_bytes",
        "proc_smaps_AnonHugePages" => "smaps_anon_huge_pages_bytes",
        "proc_smaps_Swap" => "smaps_swap_bytes",
        "cgroup_memory_current" | "cgroup_memory_usage_in_bytes" => "cgroup_current_bytes",
        "cgroup_memory_max" | "cgroup_memory_limit_in_bytes" => "cgroup_limit_bytes",
        "cgroup_anon" | "cgroup_total_rss" => "cgroup_anon_bytes",
        "cgroup_file" | "cgroup_total_cache" => "cgroup_file_bytes",
        "cgroup_kernel" => "cgroup_kernel_bytes",
        "cgroup_kernel_stack" => "cgroup_kernel_stack_bytes",
        "cgroup_pagetables" => "cgroup_pagetables_bytes",
        "cgroup_sock" => "cgroup_sock_bytes",
        "cgroup_shmem" => "cgroup_shmem_bytes",
        "cgroup_active_file" | "cgroup_total_active_file" => "cgroup_active_file_bytes",
        "cgroup_inactive_file" | "cgroup_total_inactive_file" => "cgroup_inactive_file_bytes",
        "cgroup_oom" => "cgroup_oom",
        "cgroup_oom_kill" => "cgroup_oom_kill",
        "cgroup_memory_failcnt" => "cgroup_failcnt",
        "memory_request_bytes"
        | "memory_limit_bytes"
        | "cpu_request_cores"
        | "cpu_limit_cores"
        | "container_restarts"
        | "jcmd_available"
        | "jvm_nmt_available"
        | "collection_warning_count" => &p.metric,
        _ => "",
    };
    if !simple.is_empty() {
        return vec![simple.into()];
    }
    if let Some(kind) = p
        .metric
        .strip_prefix("jvm_memory_")
        .and_then(|m| m.strip_suffix("_bytes"))
    {
        if !["used", "committed", "max"].contains(&kind) {
            return vec![];
        }
        let mut cols = vec![];
        let area = label(p, "area");
        let id = label(p, "id");
        if area == "heap" || (area == "nonheap" && kind != "max") {
            cols.push(format!("{area}_{kind}_bytes"));
        }
        if let Some(pool) = pool(id) {
            cols.push(format!("{pool}_{kind}_bytes"));
        }
        if id.starts_with("CodeHeap ") || id == "Code Cache" {
            cols.push(format!("code_cache_{kind}_bytes"));
        }
        return cols;
    }
    if p.metric.starts_with("jvm_buffer_") {
        let id = match label(p, "id") {
            "direct" => "direct",
            "mapped" => "mapped",
            "mapped - 'non-volatile memory'" => "mapped_nonvolatile",
            _ => return vec![],
        };
        let suffix = match p.metric.as_str() {
            "jvm_buffer_memory_used_bytes" => "used_bytes",
            "jvm_buffer_total_capacity_bytes" => "capacity_bytes",
            "jvm_buffer_count_buffers" => "count",
            _ => return vec![],
        };
        return vec![format!("{id}_buffer_{suffix}")];
    }
    if p.metric == "jvm_threads_states_threads" {
        return vec![format!("java_threads_{}", slug(label(p, "state")))];
    }
    if p.metric.starts_with("jvm_nmt_") {
        return vec![format!(
            "nmt_{}_{}",
            slug(label(p, "category")),
            p.metric.trim_start_matches("jvm_nmt_")
        )];
    }
    if p.metric.starts_with("jvm_flag_") {
        let flag = p.metric.trim_start_matches("jvm_flag_");
        if FLAGS.contains(&flag) {
            return vec![format!(
                "{}_{}",
                p.metric,
                if flag.contains("Size") {
                    "bytes"
                } else {
                    "count"
                }
            )];
        }
    }
    vec![]
}

fn runtime(p: &Point) -> bool {
    p.metric.starts_with("jvm_")
        || p.metric.starts_with("process_")
        || p.metric == "system_cpu_count"
}
fn coordinates(p: &Point, scope: &Scope) -> (String, String, String, String) {
    (
        if p.namespace.is_empty() {
            scope.namespace.clone()
        } else {
            p.namespace.clone()
        },
        p.pod.clone(),
        p.container.clone(),
        p.container_id.clone(),
    )
}

pub fn rows(scope: &Scope, batch: &Batch) -> Vec<Row> {
    let mut groups = BTreeMap::<(String, String, String, String), Vec<&Point>>::new();
    // Named containers establish the real row identities. Never create one row per pool.
    for p in batch
        .points
        .iter()
        .filter(|p| !p.pod.is_empty() && !p.container.is_empty())
    {
        groups.entry(coordinates(p, scope)).or_default().push(p);
    }
    for p in batch.points.iter().filter(|p| p.container.is_empty()) {
        let keys: Vec<_> = groups
            .keys()
            .filter(|(ns, pod, _, _)| {
                (p.pod.is_empty() || *pod == p.pod)
                    && (p.namespace.is_empty() || *ns == p.namespace)
            })
            .cloned()
            .collect();
        for key in keys {
            if !runtime(p)
                || groups
                    .keys()
                    .filter(|(ns, pod, _, _)| *ns == key.0 && *pod == key.1)
                    .count()
                    == 1
            {
                groups.get_mut(&key).unwrap().push(p);
            }
        }
    }
    if groups.is_empty() {
        groups.insert(
            (
                scope.namespace.clone(),
                String::new(),
                String::new(),
                String::new(),
            ),
            batch.points.iter().collect(),
        );
    }
    let allowed: BTreeSet<_> = columns_for(3).into_iter().collect();
    let mut result = vec![];
    for ((namespace, pod, container, container_id), points) in groups {
        let mut instances = BTreeMap::<(&str, &str), BTreeSet<&str>>::new();
        for p in &points {
            if p.metric == "jvm_memory_used_bytes" && !label(p, "instance").is_empty() {
                instances
                    .entry((label(p, "area"), label(p, "id")))
                    .or_default()
                    .insert(label(p, "instance"));
            }
        }
        let ambiguous_instances = instances.values().any(|v| v.len() > 1);
        let mut row = Row {
            namespace,
            workload: scope.workload.clone(),
            pod,
            container,
            container_id,
            status: "ok".into(),
            runtime_scope: "not_collected".into(),
            ..Row::default()
        };
        let mut distinct = BTreeMap::<String, &Point>::new();
        for p in points {
            if p.metric == "native_snapshot" {
                row.native = p
                    .labels
                    .get("json")
                    .and_then(|s| serde_json::from_str(s).ok());
                if let Some(native) = &row.native {
                    if native.nmt_status != "ok" {
                        row.metric_status
                            .insert("nmt".into(), native.nmt_status.clone());
                    }
                    if native.smaps_status != "ok" {
                        row.metric_status
                            .insert("smaps".into(), native.smaps_status.clone());
                    }
                    row.metric_status.insert(
                        "nmt_mapping_attribution".into(),
                        native.attribution_status.clone(),
                    );
                }
                continue;
            }
            if row.node.is_empty() {
                row.node = p.node.clone();
            }
            if p.metric == "collection_error" {
                row.metric_status
                    .insert("collection_error".into(), p.status.clone());
                continue;
            }
            if ambiguous_instances && runtime(p) && p.source == "prometheus" {
                row.runtime_scope = "ambiguous_jvm_instances".into();
                row.extras.push(p.clone());
                continue;
            }
            if runtime(p) && p.source == "prometheus" {
                let attribution = if p.container.is_empty() {
                    "pod_single_container"
                } else {
                    "container"
                };
                if row.runtime_scope == "not_collected" {
                    row.runtime_scope = attribution.into();
                }
            }
            if let Some(at) = p.evaluation_at_ms {
                row.evaluation_at_ms = Some(row.evaluation_at_ms.unwrap_or(0).max(at));
            }
            if let Some(at) = p.sample_at_ms {
                if p.source.starts_with("jcmd") {
                    row.jcmd_sample_at_ms = Some(row.jcmd_sample_at_ms.unwrap_or(0).max(at));
                } else {
                    row.proc_sample_at_ms = Some(row.proc_sample_at_ms.unwrap_or(0).max(at));
                }
            }
            let mut dimensions = p.labels.clone();
            dimensions.remove("job");
            dimensions.remove("instance");
            let key = format!(
                "{}|{}|{}",
                p.source,
                p.metric,
                serde_json::to_string(&dimensions).unwrap_or_default()
            );
            distinct
                .entry(key)
                .and_modify(|old| {
                    if p.value.unwrap_or(f64::NEG_INFINITY) > old.value.unwrap_or(f64::NEG_INFINITY)
                    {
                        *old = p;
                    }
                })
                .or_insert(p);
        }
        for p in distinct.values() {
            let mapped: Vec<_> = names(p)
                .into_iter()
                .filter(|n| allowed.contains(n))
                .collect();
            if mapped.is_empty() {
                row.extras.push((*p).clone());
                continue;
            }
            // An unfamiliar pool may still contribute to heap/non-heap totals.
            // Keep its identity and original value as well as the summary.
            if p.metric.starts_with("jvm_memory_")
                && p.metric.ends_with("_bytes")
                && !label(p, "id").is_empty()
                && pool(label(p, "id")).is_none()
                && label(p, "id") != "Code Cache"
            {
                row.extras.push((*p).clone());
            }
            for name in mapped {
                if let Some(value) = p.value.filter(|v| v.is_finite()) {
                    *row.metrics.entry(name.clone()).or_default() += value;
                    if p.status == "ok" {
                        row.metric_status.remove(&name);
                    } else {
                        row.metric_status.insert(name, p.status.clone());
                    }
                } else if !row.metrics.contains_key(&name) {
                    row.metric_status.insert(name, p.status.clone());
                }
            }
        }
        // Unattributed multi-container JVM metrics stay in the JSON extras, rather
        // than being falsely assigned to an arbitrary sidecar or duplicated.
        let ambiguous: Vec<_> = batch
            .points
            .iter()
            .filter(|p| p.pod == row.pod && p.container.is_empty() && runtime(p))
            .filter(|_| {
                batch
                    .points
                    .iter()
                    .filter(|p| p.pod == row.pod && !p.container.is_empty())
                    .map(|p| (&p.container, &p.container_id))
                    .collect::<BTreeSet<_>>()
                    .len()
                    > 1
            })
            .cloned()
            .collect();
        if !ambiguous.is_empty() {
            row.runtime_scope = "ambiguous_pod_runtime".into();
            row.extras.extend(ambiguous);
        }
        if row.metric_status.contains_key("collection_error") {
            row.status = if row.metrics.keys().any(|k| {
                ["working_set_bytes", "rss_bytes", "heap_used_bytes"].contains(&k.as_str())
            }) {
                "partial"
            } else {
                "error"
            }
            .into();
        } else if row.runtime_scope.starts_with("ambiguous")
            || row
                .native
                .as_ref()
                .is_some_and(|n| n.nmt_status != "ok" || n.smaps_status != "ok")
            || row
                .metrics
                .get("collection_warning_count")
                .is_some_and(|v| *v > 0.0)
        {
            row.status = "partial".into();
        }
        result.push(row);
    }
    result
}

#[cfg(test)]
pub fn header() -> String {
    header_for(2)
}
const NATIVE_FIELDS: &[&str] = &[
    "native_sample_at_ms",
    "native_finished_at_ms",
    "nmt_baseline_at_ms",
    "mapping_baseline_at_ms",
    "nmt_status",
    "smaps_status",
    "nmt_mapping_attribution",
    "debug_container",
    "java_pid",
    "java_process_start_ticks",
    "mappings_json",
];
pub fn header_for(version: u32) -> String {
    let mut fields: Vec<String> = [
        "dump_id",
        "tick",
        "captured_at_utc",
        "captured_at_ms",
        "context",
        "prometheus",
        "namespace",
        "workload",
        "pod",
        "container",
        "container_id",
        "node",
        "status",
        "runtime_scope",
        "prometheus_evaluation_at_ms",
        "proc_sample_at_ms",
        "jcmd_sample_at_ms",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    fields.extend(columns_for(version));
    fields.extend(["metric_status_json".into(), "extra_metrics_json".into()]);
    if version >= 3 {
        fields.extend(NATIVE_FIELDS.iter().map(|s| s.to_string()));
    }
    model::csv_row(&fields)
}
#[cfg(test)]
pub fn csv(id: &str, tick: u64, scope: &Scope, at: u64, rows: &[Row]) -> String {
    csv_for(2, id, tick, scope, at, rows)
}
pub fn csv_for(version: u32, id: &str, tick: u64, scope: &Scope, at: u64, rows: &[Row]) -> String {
    let columns = columns_for(version);
    rows.iter()
        .map(|r| {
            let mut fields = vec![
                id.into(),
                tick.to_string(),
                model::iso(at),
                at.to_string(),
                scope.context.clone(),
                scope.prometheus.clone(),
                r.namespace.clone(),
                r.workload.clone(),
                r.pod.clone(),
                r.container.clone(),
                r.container_id.clone(),
                r.node.clone(),
                r.status.clone(),
                r.runtime_scope.clone(),
                r.evaluation_at_ms
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                r.proc_sample_at_ms
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                r.jcmd_sample_at_ms
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            ];
            fields.extend(
                columns
                    .iter()
                    .map(|c| r.metrics.get(c).map(|v| v.to_string()).unwrap_or_default()),
            );
            fields.push(serde_json::to_string(&r.metric_status).unwrap_or_default());
            fields.push(serde_json::to_string(&r.extras).unwrap_or_default());
            if version >= 3 {
                if let Some(n) = &r.native {
                    fields.extend([
                        n.sampled_at_ms.to_string(),
                        n.finished_at_ms.to_string(),
                        n.nmt_baseline_at_ms
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        n.mapping_baseline_at_ms
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        n.nmt_status.clone(),
                        n.smaps_status.clone(),
                        n.attribution_status.clone(),
                        n.debug_container.clone(),
                        if n.pid > 0 {
                            n.pid.to_string()
                        } else {
                            String::new()
                        },
                        if n.process_start_ticks > 0 {
                            n.process_start_ticks.to_string()
                        } else {
                            String::new()
                        },
                        serde_json::to_string(&n.mappings).unwrap_or_default(),
                    ]);
                } else {
                    fields.extend(NATIVE_FIELDS.iter().map(|_| String::new()));
                }
            }
            model::csv_row(&fields)
        })
        .collect()
}

// SQL uses actual numeric columns for the major metrics; fixed metadata such as
// context and Prometheus lives once in the session metadata.
pub const SQL_TEXT: &[&str] = &[
    "namespace",
    "workload",
    "pod",
    "container",
    "container_id",
    "node",
    "status",
    "runtime_scope",
];
pub const SQL_TIME: &[&str] = &["evaluation_at_ms", "proc_sample_at_ms", "jcmd_sample_at_ms"];
fn table(version: u32) -> &'static str {
    if version >= 3 {
        "penguin_memory_samples_v3"
    } else {
        "penguin_memory_samples"
    }
}
pub fn sql_schema_for(version: u32) -> String {
    let mut definitions = vec![
        "session_id VARCHAR(100) NOT NULL".into(),
        "seq BIGINT NOT NULL".into(),
        "row_index BIGINT NOT NULL".into(),
        "captured_at_ms BIGINT NOT NULL".into(),
    ];
    definitions.extend(SQL_TEXT.iter().map(|c| format!("{c} TEXT NOT NULL")));
    definitions.extend(SQL_TIME.iter().map(|c| format!("{c} BIGINT NULL")));
    definitions.extend(
        columns_for(version)
            .iter()
            .map(|c| format!("{c} DOUBLE NULL")),
    );
    if version >= 3 {
        definitions.push("native_json LONGTEXT NOT NULL".into());
    }
    definitions.extend([
        "metric_status_json LONGTEXT NOT NULL".into(),
        "extras_json LONGTEXT NOT NULL".into(),
        "PRIMARY KEY(session_id,seq,row_index)".into(),
    ]);
    format!(
        "CREATE TABLE IF NOT EXISTS {} ({});",
        table(version),
        definitions.join(",")
    )
}

pub fn sql_insert_for(
    version: u32,
    id: &str,
    tick: u64,
    at: u64,
    rows: &[Row],
    literal: impl Fn(&str) -> String,
) -> String {
    let metrics = columns_for(version);
    let mut columns = vec![
        "session_id".to_string(),
        "seq".into(),
        "row_index".into(),
        "captured_at_ms".into(),
    ];
    columns.extend(SQL_TEXT.iter().map(|s| s.to_string()));
    columns.extend(SQL_TIME.iter().map(|s| s.to_string()));
    columns.extend(metrics.clone());
    columns.extend(["metric_status_json".into(), "extras_json".into()]);
    if version >= 3 {
        columns.push("native_json".into());
    }
    let values: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(index, r)| {
            let mut values = vec![
                literal(id),
                tick.to_string(),
                index.to_string(),
                at.to_string(),
            ];
            values.extend(
                [
                    &r.namespace,
                    &r.workload,
                    &r.pod,
                    &r.container,
                    &r.container_id,
                    &r.node,
                    &r.status,
                    &r.runtime_scope,
                ]
                .into_iter()
                .map(|v| literal(v)),
            );
            values.extend(
                [r.evaluation_at_ms, r.proc_sample_at_ms, r.jcmd_sample_at_ms]
                    .into_iter()
                    .map(|v| v.map(|v| v.to_string()).unwrap_or_else(|| "NULL".into())),
            );
            values.extend(metrics.iter().map(|m| {
                r.metrics
                    .get(m)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "NULL".into())
            }));
            values.push(literal(
                &serde_json::to_string(&r.metric_status).unwrap_or_default(),
            ));
            values.push(literal(
                &serde_json::to_string(&r.extras).unwrap_or_default(),
            ));
            if version >= 3 {
                values.push(literal(
                    &serde_json::to_string(&r.native).unwrap_or_default(),
                ));
            }
            format!("({})", values.join(","))
        })
        .collect();
    format!(
        "INSERT INTO {}({}) VALUES {};",
        table(version),
        columns.join(","),
        values.join(",")
    )
}
pub fn sql_select_for(
    version: u32,
    id: &str,
    tick: u64,
    literal: impl Fn(&str) -> String,
) -> String {
    let mut fields = vec!["captured_at_ms".to_string()];
    fields.extend(SQL_TEXT.iter().map(|c| format!("HEX({c})")));
    fields.extend(SQL_TIME.iter().map(|c| c.to_string()));
    fields.extend(columns_for(version));
    fields.extend(["HEX(metric_status_json)".into(), "HEX(extras_json)".into()]);
    if version >= 3 {
        fields.push("HEX(native_json)".into());
    }
    format!(
        "SELECT {} FROM {} WHERE session_id={} AND seq={tick} ORDER BY row_index;",
        fields.join(","),
        table(version),
        literal(id)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Scope {
        Scope {
            mode: "memory".into(),
            context: "ctx".into(),
            prometheus: "prom".into(),
            namespace: "ns".into(),
            workload: "web".into(),
        }
    }
    fn p(metric: &str, value: f64, container: &str) -> Point {
        let mut p = Point::gauge(metric, Some(value), "bytes");
        p.namespace = "ns".into();
        p.pod = "pod".into();
        p.container = container.into();
        p.container_id = if container.is_empty() {
            String::new()
        } else {
            format!("id-{container}")
        };
        p
    }
    #[test]
    fn metrics_become_columns_once_per_container() {
        let a = p("container_memory_rss", 100.0, "web");
        let b = p("container_memory_working_set_bytes", 120.0, "web");
        let rows = rows(
            &scope(),
            &Batch::new(vec![a, b, p("container_memory_rss", 10.0, "sidecar")]),
        );
        assert_eq!(rows.len(), 2);
        let web = rows.iter().find(|r| r.container == "web").unwrap();
        assert_eq!(web.metrics["rss_bytes"], 100.0);
        assert_eq!(web.metrics["working_set_bytes"], 120.0);
    }
    #[test]
    fn pools_are_deduplicated_and_nmt_areas_are_separate() {
        let mut a = p("jvm_memory_used_bytes", 100.0, "");
        a.source = "prometheus".into();
        a.labels = BTreeMap::from([
            ("area".into(), "heap".into()),
            ("id".into(), "G1 Old Gen".into()),
            ("job".into(), "one".into()),
        ]);
        let mut b = a.clone();
        b.labels.insert("job".into(), "two".into());
        let mut m = p("jvm_memory_used_bytes", 20.0, "");
        m.labels = BTreeMap::from([
            ("area".into(), "nonheap".into()),
            ("id".into(), "Metaspace".into()),
        ]);
        let mut n = p("jvm_nmt_committed_bytes", 30.0, "web");
        n.labels.insert("category".into(), "Thread".into());
        let row = rows(
            &scope(),
            &Batch::new(vec![p("memory_limit_bytes", 1000.0, "web"), a, b, m, n]),
        )
        .remove(0);
        assert_eq!(row.metrics["heap_used_bytes"], 100.0);
        assert_eq!(row.metrics["metaspace_used_bytes"], 20.0);
        assert_eq!(row.metrics["nmt_thread_committed_bytes"], 30.0);
    }
    #[test]
    fn ambiguous_pod_jvm_values_are_not_assigned_to_sidecars() {
        let mut j = p("jvm_memory_used_bytes", 100.0, "");
        j.labels.insert("area".into(), "heap".into());
        let rows = rows(
            &scope(),
            &Batch::new(vec![
                p("memory_limit_bytes", 1000.0, "web"),
                p("memory_limit_bytes", 200.0, "sidecar"),
                j,
            ]),
        );
        assert!(rows
            .iter()
            .all(|r| !r.metrics.contains_key("heap_used_bytes")
                && r.runtime_scope == "ambiguous_pod_runtime"));
    }
    #[test]
    fn columns_are_unique_and_missing_values_are_blank() {
        let c = columns();
        assert_eq!(c.len(), c.iter().collect::<BTreeSet<_>>().len());
        let row = rows(
            &scope(),
            &Batch::new(vec![p("memory_limit_bytes", 1000.0, "web")]),
        );
        let output = csv("id", 1, &scope(), 123, &row);
        assert_eq!(output.lines().count(), 1);
        assert!(!header().contains(",metric,"));
        assert!(header().contains(",heap_used_bytes,"));
    }
    #[test]
    fn multiple_jvm_instances_are_not_silently_merged() {
        let mut a = p("jvm_memory_used_bytes", 100.0, "");
        a.source = "prometheus".into();
        a.labels = BTreeMap::from([
            ("area".into(), "heap".into()),
            ("id".into(), "Old".into()),
            ("instance".into(), "pod:8080".into()),
        ]);
        let mut b = a.clone();
        b.labels.insert("instance".into(), "pod:9090".into());
        let row = rows(
            &scope(),
            &Batch::new(vec![p("memory_limit_bytes", 1000.0, "web"), a, b]),
        )
        .remove(0);
        assert!(!row.metrics.contains_key("heap_used_bytes"));
        assert_eq!(row.runtime_scope, "ambiguous_jvm_instances");
        assert_eq!(row.extras.len(), 2);
    }
    #[test]
    fn unknown_pools_keep_their_details_in_addition_to_heap_totals() {
        let mut unknown = p("jvm_memory_used_bytes", 42.0, "");
        unknown.labels = BTreeMap::from([
            ("area".into(), "heap".into()),
            ("id".into(), "Vendor-specific heap".into()),
        ]);
        let row = rows(
            &scope(),
            &Batch::new(vec![p("memory_limit_bytes", 1000.0, "web"), unknown]),
        )
        .remove(0);
        assert_eq!(row.metrics["heap_used_bytes"], 42.0);
        assert_eq!(row.extras.len(), 1);
    }
    #[test]
    fn extra_thread_groups_keep_their_distinct_labels() {
        let mut a = p("jvm_thread_group_count", 2.0, "web");
        a.labels.insert("group".into(), "http-worker-#".into());
        let mut b = a.clone();
        b.labels.insert("group".into(), "apm-worker-#".into());
        let row = rows(&scope(), &Batch::new(vec![a, b])).remove(0);
        assert_eq!(row.extras.len(), 2);
    }
}
