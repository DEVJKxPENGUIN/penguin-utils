use crate::memory::data::Sample;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

pub const HEADER:&str="dump_id,sequence,captured_at_utc,captured_at_ms,mode,context,prometheus,namespace,workload,pod,container,container_id,node,source,metric,value,unit,sample_at_ms,evaluation_at_ms,labels,status\r\n";

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Scope {
    pub mode: String,
    pub context: String,
    pub prometheus: String,
    pub namespace: String,
    pub workload: String,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Point {
    pub namespace: String,
    pub workload: String,
    pub pod: String,
    pub container: String,
    pub container_id: String,
    pub node: String,
    pub source: String,
    pub metric: String,
    pub value: Option<f64>,
    pub unit: String,
    pub sample_at_ms: Option<u64>,
    #[serde(default)]
    pub evaluation_at_ms: Option<u64>,
    pub labels: BTreeMap<String, String>,
    pub status: String,
}
impl Point {
    pub fn gauge(metric: &str, value: Option<f64>, unit: &str) -> Self {
        let value = value.filter(|v| v.is_finite());
        Self {
            namespace: String::new(),
            workload: String::new(),
            pod: String::new(),
            container: String::new(),
            container_id: String::new(),
            node: String::new(),
            source: "kubernetes".into(),
            metric: metric.into(),
            value,
            unit: unit.into(),
            sample_at_ms: None,
            evaluation_at_ms: None,
            labels: BTreeMap::new(),
            status: if value.is_some() { "ok" } else { "missing" }.into(),
        }
    }
    pub fn sample(sample: &Sample) -> Self {
        let mut p = Self::gauge(sample.metric(), Some(sample.value), unit(sample.metric()));
        p.source = "prometheus".into();
        p.namespace = ["namespace", "kubernetes_namespace", "k8s_namespace_name"]
            .iter()
            .map(|k| sample.label(k))
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .into();
        p.pod = sample.pod().into();
        if sample.metric().ends_with("_max_bytes") && sample.value < 0.0 {
            p.value = None;
            p.status = "undefined_max".into();
        }
        p.container = crate::memory::data::container_label(sample).into();
        p.node = sample.label("node").into();
        // Prometheus evaluation time is not necessarily the scrape time.
        // Keep time out of the series labels so successive values have the same identity.
        p.evaluation_at_ms = Some((sample.time * 1000.0).max(0.0) as u64);
        for key in [
            "id",
            "area",
            "state",
            "job",
            "instance",
            "billing_cluster",
            "cluster",
            "cpu",
            "vendor",
            "version",
        ] {
            let value = sample.label(key);
            if !value.is_empty() {
                p.labels.insert(key.into(), value.into());
            }
        }
        p
    }
    pub fn error(category: &str) -> Self {
        let mut p = Self::gauge("collection_error", None, "event");
        p.source = "collector".into();
        p.status = category.into();
        p
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Batch {
    pub captured_at_ms: u64,
    pub points: Vec<Point>,
}
impl Batch {
    pub fn new(points: Vec<Point>) -> Self {
        Self {
            captured_at_ms: millis(SystemTime::now()),
            points,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Meta {
    pub version: u32,
    pub id: String,
    pub scope: Scope,
    pub profile_id: String,
    pub backend: String,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub status: String,
    pub batches: u64,
    pub points: u64,
    pub committed_bytes: u64,
}

pub fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
pub fn iso(ms: u64) -> String {
    let seconds = (ms / 1000) as libc::time_t;
    let mut result = std::mem::MaybeUninit::<libc::tm>::uninit();
    // gmtime_r writes only to our local tm and does not mutate process timezone state.
    let tm = unsafe {
        if libc::gmtime_r(&seconds, result.as_mut_ptr()).is_null() {
            return ms.to_string();
        }
        result.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        ms % 1000
    )
}
pub fn unit(metric: &str) -> &'static str {
    if metric.ends_with("_ts") || metric.ends_with("_time_seconds") {
        "unix_seconds"
    } else if metric.contains("bytes")
        || [
            "container_memory_rss",
            "container_memory_cache",
            "container_memory_swap",
            "container_memory_mapped_file",
            "container_memory_kernel_usage",
        ]
        .contains(&metric)
        || metric == "health_memory_avg"
        || metric.contains("memory_now")
        || metric.contains("memory_avg")
    {
        "bytes"
    } else if metric.contains("cpu_now") || metric.contains("cpu_avg") {
        "cores"
    } else if metric.contains("usage_after_gc") {
        "ratio"
    } else {
        "count"
    }
}
pub fn csv_row(fields: &[String]) -> String {
    fields
        .iter()
        .map(|s| {
            // Text from Kubernetes labels must remain text in spreadsheet applications.
            let protected = if s.starts_with(['=', '+', '@'])
                || (s.starts_with('-') && s.parse::<f64>().is_err())
            {
                format!("'{s}")
            } else {
                s.clone()
            };
            if protected.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", protected.replace('"', "\"\""))
            } else {
                protected
            }
        })
        .collect::<Vec<_>>()
        .join(",")
        + "\r\n"
}
pub fn csv(id: &str, sequence: u64, scope: &Scope, batch: &Batch) -> String {
    let captured = iso(batch.captured_at_ms);
    batch
        .points
        .iter()
        .map(|p| {
            csv_row(&[
                id.into(),
                sequence.to_string(),
                captured.clone(),
                batch.captured_at_ms.to_string(),
                scope.mode.clone(),
                scope.context.clone(),
                scope.prometheus.clone(),
                if p.namespace.is_empty() {
                    scope.namespace.clone()
                } else {
                    p.namespace.clone()
                },
                if p.workload.is_empty() {
                    scope.workload.clone()
                } else {
                    p.workload.clone()
                },
                p.pod.clone(),
                p.container.clone(),
                p.container_id.clone(),
                p.node.clone(),
                p.source.clone(),
                p.metric.clone(),
                p.value
                    .filter(|v| v.is_finite())
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                p.unit.clone(),
                p.sample_at_ms.map(|v| v.to_string()).unwrap_or_default(),
                p.evaluation_at_ms
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                serde_json::to_string(&p.labels).unwrap_or_default(),
                p.status.clone(),
            ])
        })
        .collect()
}
/// Persist only categorical errors. Raw transport errors may contain URLs,
/// credentials or environment-specific proxy information.
pub fn error_kind(error: &str) -> &'static str {
    for category in [
        "db_auth_failed",
        "db_not_found",
        "db_connection_failed",
        "db_locked",
        "mysql_client_missing",
        "sqlite_client_missing",
        "batch_too_large",
        "disk_full",
        "storage_permission_denied",
    ] {
        if error.contains(category) {
            return category;
        }
    }
    if error.contains("mysql 실행 불가") {
        return "mysql_client_missing";
    }
    if error.contains("sqlite3 실행 불가") {
        return "sqlite_client_missing";
    }
    if error.contains("2MiB") {
        return "batch_too_large";
    }
    if error.contains("No space left on device") {
        return "disk_full";
    }
    if error.contains("Permission denied") {
        return "storage_permission_denied";
    }
    if error.contains("Upgrade request required") {
        "upgrade_required"
    } else if error.contains("Access denied") {
        "db_auth_failed"
    } else if error.contains("Unknown database") {
        "db_not_found"
    } else if error.contains("Can't connect") {
        "db_connection_failed"
    } else if error.contains("locked") {
        "db_locked"
    } else if error.contains("Forbidden") {
        "forbidden"
    } else if error.contains("Unauthorized") {
        "unauthorized"
    } else if error.contains("timeout") || error.contains("제한 시간") {
        "timeout"
    } else if crate::command::policy_denied(error) {
        "policy_denied"
    } else {
        "collection_failed"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps_are_utc() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_000), "1970-01-01T00:00:01.000Z");
    }
    #[test]
    fn csv_preserves_quotes_newlines_and_numeric_values() {
        assert_eq!(
            csv_row(&["a,b".into(), "a\"b".into(), "-1".into()]),
            "\"a,b\",\"a\"\"b\",-1\r\n"
        );
        assert!(csv_row(&["=1+1".into()]).starts_with('\''));
    }
    #[test]
    fn changing_time_does_not_change_the_series_labels() {
        let mut sample = Sample {
            labels: BTreeMap::from([
                ("__name__".into(), "jvm_memory_used_bytes".into()),
                ("id".into(), "Metaspace".into()),
            ]),
            value: 1.0,
            time: 1.0,
        };
        let a = Point::sample(&sample);
        sample.time = 2.0;
        sample.value = 2.0;
        let b = Point::sample(&sample);
        assert_eq!(a.labels, b.labels);
        assert_ne!(a.evaluation_at_ms, b.evaluation_at_ms);
    }
}
