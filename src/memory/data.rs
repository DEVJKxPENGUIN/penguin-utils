use crate::command::{clean, policy_denied, strings, Runner};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct Cluster {
    pub context: String,
    pub cluster: String,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub struct Prometheus {
    pub namespace: String,
    pub service: String,
    pub port: String,
}

impl Prometheus {
    pub fn label(&self) -> String {
        format!("{}/{}:{}", self.namespace, self.service, self.port)
    }
    fn path(&self) -> String {
        format!(
            "/api/v1/namespaces/{}/services/{}:{}/proxy",
            self.namespace, self.service, self.port
        )
    }
}

#[derive(Clone, Debug)]
pub struct Workload {
    pub kind: String,
    pub name: String,
    pub uid: String,
    pub pod_names: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub labels: BTreeMap<String, String>,
    pub value: f64,
    pub time: f64,
}

impl Sample {
    pub fn label(&self, name: &str) -> &str {
        self.labels.get(name).map(String::as_str).unwrap_or("")
    }
    pub fn pod(&self) -> &str {
        [
            "pod",
            "kubernetes_pod_name",
            "kubernetes_pod",
            "k8s_pod_name",
        ]
        .iter()
        .map(|key| self.label(key))
        .find(|v| !v.is_empty())
        .unwrap_or("")
    }
    pub fn metric(&self) -> &str {
        self.label("__name__")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    pub lightweight: String,
    pub light_at: Option<SystemTime>,
    pub deep: Vec<String>,
    pub deep_at: Option<SystemTime>,
    pub error: Option<String>,
    pub native: Option<super::native::Snapshot>,
}

#[derive(Clone, Debug)]
pub struct Pod {
    pub name: String,
    pub node: String,
    pub phase: String,
    pub deleting: bool,
    pub containers: Vec<Container>,
    pub samples: Vec<Sample>,
}

#[derive(Clone, Debug)]
pub struct Container {
    pub name: String,
    pub id: String,
    pub limit: Option<f64>,
    pub request: Option<f64>,
    pub cpu_limit: String,
    pub cpu_request: String,
    pub running: bool,
    pub restarts: u64,
    pub last_reason: String,
    pub flags: Vec<String>,
    pub diagnostics: Diagnostics,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub cluster_labels: Vec<String>,
    pub pods: Vec<Pod>,
    pub at: SystemTime,
    pub warnings: Vec<String>,
}

pub struct Discovery<T> {
    pub items: Vec<T>,
    pub warnings: Vec<String>,
}

pub fn kubectl(r: &Runner, context: &str, args: &[&str]) -> Result<Value> {
    let mut command = strings(&["--context", context, "--request-timeout=12s"]);
    command.extend(strings(args));
    let out = r.output("kubectl", &command, None, &[], Duration::from_secs(20))?;
    if !out.success {
        // Keep authorization/proxy failures visible; never retry through another route.
        bail!("{}", clean(&out.error));
    }
    serde_json::from_str(&out.text).context("kubectl 응답이 JSON이 아닙니다")
}

pub fn clusters(r: &Runner) -> Result<Vec<Cluster>> {
    // No --raw: credentials never leave kubectl's normal authentication path.
    let d = r.run("kubectl", &strings(&["config", "view", "-o", "json"]), None)?;
    let d: Value = serde_json::from_str(&d)?;
    let current = text(&d, "/current-context");
    let mut contexts: Vec<_> = items_at(&d, "/contexts")
        .iter()
        .map(|v| Cluster {
            context: text(v, "/name").into(),
            cluster: text(v, "/context/cluster").into(),
            current: text(v, "/name") == current,
        })
        .filter(|c| !c.context.is_empty())
        .collect();
    contexts.sort_by(|a, b| a.context.cmp(&b.context));
    Ok(contexts)
}

pub fn namespaces(r: &Runner, context: &str) -> Result<Vec<String>> {
    let d = kubectl(r, context, &["get", "namespaces", "-o", "json"])?;
    let mut names: Vec<_> = items_at(&d, "/items")
        .iter()
        .map(|v| text(v, "/metadata/name").to_string())
        .collect();
    names.sort();
    Ok(names)
}

pub fn prometheuses(r: &Runner, context: &str) -> Result<Discovery<Prometheus>> {
    let d = kubectl(r, context, &["get", "services", "-A", "-o", "json"])?;
    let mut found = vec![];
    let mut warnings = vec![];
    for service in items_at(&d, "/items") {
        let name = text(service, "/metadata/name");
        let labels = service.pointer("/metadata/labels").unwrap_or(&Value::Null);
        let labelled = [
            "app",
            "app.kubernetes.io/name",
            "app.kubernetes.io/component",
        ]
        .iter()
        .any(|k| labels.get(k).and_then(Value::as_str) == Some("prometheus"));
        for port in items_at(service, "/spec/ports") {
            let n = port.get("port").and_then(Value::as_u64).unwrap_or(0);
            let pn = text(port, "/name");
            if !(labelled || name.contains("prometheus") || n == 9090 || pn == "prometheus")
                || name.contains("alertmanager")
                || name.contains("node-exporter")
                || name.contains("kube-state-metrics")
            {
                continue;
            }
            let p = Prometheus {
                namespace: text(service, "/metadata/namespace").into(),
                service: name.into(),
                port: n.to_string(),
            };
            // Verify the Prometheus query API rather than trusting a service name/port.
            match query(r, context, &p, "vector(1)") {
                Ok(_) => {
                    found.push(p);
                    break;
                }
                Err(e) => {
                    if policy_denied(&e.to_string()) {
                        return Err(e);
                    }
                    warnings.push(format!("{}: {e}", p.label()));
                }
            }
        }
    }
    found.sort_by_key(Prometheus::label);
    Ok(Discovery {
        items: found,
        warnings,
    })
}

pub fn query(r: &Runner, ctx: &str, p: &Prometheus, expr: &str) -> Result<Vec<Sample>> {
    let params: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("query", expr)
        .finish();
    let path = format!("{}/api/v1/query?{params}", p.path());
    let d = kubectl(r, ctx, &["get", "--raw", &path])?;
    if d["status"] != "success" {
        bail!(
            "Prometheus: {} {}",
            text(&d, "/errorType"),
            text(&d, "/error")
        );
    }
    if d.pointer("/data/resultType").and_then(Value::as_str) != Some("vector") {
        bail!("Prometheus instant vector 응답이 필요합니다");
    }
    Ok(parse_samples(&d))
}

fn parse_samples(d: &Value) -> Vec<Sample> {
    items_at(d, "/data/result")
        .iter()
        .filter_map(|v| {
            let value = v.pointer("/value/1")?.as_str()?.parse::<f64>().ok()?;
            let time = v.pointer("/value/0")?.as_f64()?;
            if !value.is_finite() || !time.is_finite() {
                return None;
            }
            let labels = v["metric"]
                .as_object()?
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.into())))
                .collect();
            Some(Sample {
                labels,
                value,
                time,
            })
        })
        .collect()
}

const METRICS: &str = "container_memory_working_set_bytes|container_memory_rss|container_memory_usage_bytes|container_memory_cache|container_memory_swap|container_memory_total_active_file_bytes|container_memory_total_inactive_file_bytes|container_threads|container_processes|container_oom_events_total|jvm_memory_used_bytes|jvm_memory_committed_bytes|jvm_memory_max_bytes|jvm_buffer_memory_used_bytes|jvm_buffer_total_capacity_bytes|jvm_buffer_count_buffers|jvm_threads_live_threads|jvm_threads_daemon_threads|jvm_threads_peak_threads|jvm_threads_states_threads|jvm_gc_live_data_size_bytes|jvm_gc_max_data_size_bytes|jvm_memory_usage_after_gc|process_resident_memory_bytes|process_virtual_memory_bytes|process_start_time_seconds|system_cpu_count|jvm_info|go_memstats_alloc_bytes|go_memstats_heap_inuse_bytes";

fn metric_expr(ns: &str, pods: Option<&BTreeSet<String>>) -> Result<String> {
    let ns = serde_json::to_string(ns)?;
    // Namespace/pod labels are attached by the common Kubernetes scrape configurations.
    // Exact namespace fallback variants avoid reading unrelated namespaces.
    let pod_selector = if let Some(pods) = pods {
        // Kubernetes names contain no regex metacharacters except '.', which must be escaped.
        let regex = pods
            .iter()
            .map(|p| p.replace('.', "\\."))
            .collect::<Vec<_>>()
            .join("|");
        Some(serde_json::to_string(&regex)?)
    } else {
        None
    };
    let mut parts = vec![];
    for (namespace, pod) in [
        ("namespace", "pod"),
        ("kubernetes_namespace", "kubernetes_pod_name"),
        ("kubernetes_namespace", "kubernetes_pod"),
        ("k8s_namespace_name", "k8s_pod_name"),
    ] {
        let pod = pod_selector
            .as_ref()
            .map(|s| format!(",{pod}=~{s}"))
            .unwrap_or_default();
        parts.push(format!("{{__name__=~\"{METRICS}\",{namespace}={ns}{pod}}}"));
    }
    Ok(parts.join(" or "))
}

fn owner(v: &Value, uid: &str) -> bool {
    items_at(v, "/metadata/ownerReferences").iter().any(|o| {
        text(o, "/uid") == uid && o.get("controller").and_then(Value::as_bool) == Some(true)
    })
}

pub fn owned_pods<'a>(
    workload: &Workload,
    pods: &'a [Value],
    replicasets: &[Value],
) -> Vec<&'a Value> {
    let rs: BTreeSet<_> = replicasets
        .iter()
        .filter(|rs| owner(rs, &workload.uid))
        .map(|rs| text(rs, "/metadata/uid"))
        .collect();
    pods.iter()
        .filter(|pod| owner(pod, &workload.uid) || rs.iter().any(|uid| owner(pod, uid)))
        .collect()
}

pub fn workloads(r: &Runner, ctx: &str, ns: &str, p: &Prometheus) -> Result<Discovery<Workload>> {
    let samples = query(r, ctx, p, &metric_expr(ns, None)?)?;
    let monitored: BTreeSet<_> = samples
        .iter()
        .filter(|s| {
            s.metric().contains("memory")
                || s.metric() == "go_memstats_alloc_bytes"
                || s.metric() == "go_memstats_heap_inuse_bytes"
        })
        .map(|s| s.pod().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut resources = vec![];
    let mut warnings = vec![];
    for (resource, kind) in [
        ("deployments.apps", "Deployment"),
        ("rollouts.argoproj.io", "Rollout"),
    ] {
        match kubectl(r, ctx, &["-n", ns, "get", resource, "-o", "json"]) {
            Ok(d) => {
                for v in items_at(&d, "/items") {
                    resources.push(Workload {
                        kind: kind.into(),
                        name: text(v, "/metadata/name").into(),
                        uid: text(v, "/metadata/uid").into(),
                        pod_names: BTreeSet::new(),
                    });
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if policy_denied(&msg) {
                    return Err(e);
                }
                if resource.starts_with("rollouts")
                    && (msg.contains("doesn't have a resource type")
                        || msg.contains("could not find the requested resource"))
                {
                    continue;
                }
                warnings.push(format!("{kind} 목록 조회 실패: {msg}"));
            }
        }
    }
    let pods = kubectl(r, ctx, &["-n", ns, "get", "pods", "-o", "json"])?;
    let rs = kubectl(r, ctx, &["-n", ns, "get", "replicasets.apps", "-o", "json"])?;
    for w in &mut resources {
        w.pod_names = owned_pods(w, items_at(&pods, "/items"), items_at(&rs, "/items"))
            .iter()
            .map(|p| text(p, "/metadata/name").to_string())
            .collect();
    }
    resources.retain(|w| !w.uid.is_empty() && w.pod_names.iter().any(|p| monitored.contains(p)));
    resources.sort_by(|a, b| (&a.name, &a.kind).cmp(&(&b.name, &b.kind)));
    Ok(Discovery {
        items: resources,
        warnings,
    })
}

pub fn snapshot(
    r: &Runner,
    ctx: &str,
    ns: &str,
    p: &Prometheus,
    w: &Workload,
    cluster_labels: Vec<String>,
) -> Result<Snapshot> {
    let pods = kubectl(r, ctx, &["-n", ns, "get", "pods", "-o", "json"])?;
    let rs = kubectl(r, ctx, &["-n", ns, "get", "replicasets.apps", "-o", "json"])?;
    // Verify the selected workload UID still exists: do not silently attach a replacement.
    let resource = if w.kind == "Rollout" {
        "rollouts.argoproj.io"
    } else {
        "deployments.apps"
    };
    let current = kubectl(r, ctx, &["-n", ns, "get", resource, &w.name, "-o", "json"])?;
    if text(&current, "/metadata/uid") != w.uid {
        bail!("앱이 재생성되었습니다. 앱 목록에서 다시 선택하세요");
    }
    let owned = owned_pods(w, items_at(&pods, "/items"), items_at(&rs, "/items"));
    let names = owned
        .iter()
        .map(|v| text(v, "/metadata/name").to_string())
        .collect();
    let samples = if owned.is_empty() {
        vec![]
    } else {
        query(r, ctx, p, &metric_expr(ns, Some(&names))?)?
    };
    let mut warnings = vec![];
    validate_cluster(samples.iter(), &cluster_labels)?;
    if samples.is_empty() {
        warnings.push("선택한 앱의 최신 메모리 지표가 없습니다. 0으로 해석하지 마세요.".into());
    }
    let now = epoch_now();
    if samples.iter().any(|s| now - s.time > 90.0) {
        warnings.push("90초 이상 지난 Prometheus 샘플이 포함되어 있습니다.".into());
    }
    let mut result = vec![];
    for pod in owned {
        let name = text(pod, "/metadata/name").to_string();
        let pod_samples: Vec<_> = samples
            .iter()
            .filter(|s| s.pod() == name)
            .cloned()
            .collect();
        let count = items_at(pod, "/spec/containers").len();
        if count > 1
            && pod_samples
                .iter()
                .any(|s| s.metric().starts_with("jvm_") && container_label(s).is_empty())
        {
            warnings.push(format!("{name}: JVM 지표에 container 라벨이 없어 Pod 단위로 표시합니다. 사이드카와 합산하지 않습니다."));
        }
        let containers = items_at(pod, "/spec/containers")
            .iter()
            .map(|c| {
                let cname = text(c, "/name");
                let status = items_at(pod, "/status/containerStatuses")
                    .iter()
                    .find(|s| text(s, "/name") == cname);
                Container {
                    name: cname.into(),
                    id: status
                        .map(|s| text(s, "/containerID").to_string())
                        .unwrap_or_default(),
                    cpu_limit: text(c, "/resources/limits/cpu").into(),
                    cpu_request: text(c, "/resources/requests/cpu").into(),
                    limit: c
                        .pointer("/resources/limits/memory")
                        .and_then(Value::as_str)
                        .and_then(quantity),
                    request: c
                        .pointer("/resources/requests/memory")
                        .and_then(Value::as_str)
                        .and_then(quantity),
                    running: status.is_some_and(|s| s.pointer("/state/running").is_some()),
                    restarts: status.and_then(|s| s["restartCount"].as_u64()).unwrap_or(0),
                    last_reason: status
                        .map(|s| text(s, "/lastState/terminated/reason").to_string())
                        .unwrap_or_default(),
                    flags: configured_flags(c),
                    diagnostics: Diagnostics::default(),
                }
            })
            .collect();
        result.push(Pod {
            name,
            node: text(pod, "/spec/nodeName").into(),
            phase: text(pod, "/status/phase").into(),
            deleting: pod
                .pointer("/metadata/deletionTimestamp")
                .is_some_and(|v| !v.is_null()),
            containers,
            samples: pod_samples,
        });
    }
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Snapshot {
        cluster_labels,
        pods: result,
        at: SystemTime::now(),
        warnings,
    })
}

pub fn validate_cluster<'a>(
    samples: impl Iterator<Item = &'a Sample> + Clone,
    cluster_labels: &[String],
) -> Result<()> {
    for key in cluster_labels {
        let values: BTreeSet<_> = samples
            .clone()
            .map(|sample| sample.label(key))
            .filter(|value| !value.is_empty())
            .collect();
        if values.len() > 1 {
            let names = values.into_iter().collect::<Vec<_>>().join(", ");
            bail!("Prometheus에 여러 {key} 지표가 섞여 있습니다 · {names} · 클러스터 전용 Prometheus를 선택하세요");
        }
    }
    Ok(())
}

pub fn configured_flags(container: &Value) -> Vec<String> {
    let mut args: Vec<&str> = items_at(container, "/args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    args.extend(
        items_at(container, "/env")
            .iter()
            .filter(|e| {
                matches!(
                    text(e, "/name"),
                    "JAVA_OPTS" | "JAVA_TOOL_OPTIONS" | "JDK_JAVA_OPTIONS" | "_JAVA_OPTIONS"
                )
            })
            .filter_map(|e| e["value"].as_str()),
    );
    args.into_iter()
        .flat_map(str::split_whitespace)
        .filter(|arg| {
            [
                "-Xmx",
                "-Xms",
                "-Xss",
                "-XX:MaxMetaspaceSize=",
                "-XX:MetaspaceSize=",
                "-XX:MaxDirectMemorySize=",
                "-XX:NativeMemoryTracking=",
                "-XX:ActiveProcessorCount=",
            ]
            .iter()
            .any(|prefix| arg.starts_with(prefix))
        })
        .map(|s| clean(s).trim_matches(['\'', '"']).into())
        .collect()
}

pub fn container_label(s: &Sample) -> &str {
    let name = s.label("container");
    if name.is_empty() {
        s.label("container_name")
    } else {
        name
    }
}

/// Kubernetes quantities, including fractional decimal/exponent and binary SI.
pub fn quantity(s: &str) -> Option<f64> {
    let suffixes = [
        ("Ki", 1024.0),
        ("Mi", 1024f64.powi(2)),
        ("Gi", 1024f64.powi(3)),
        ("Ti", 1024f64.powi(4)),
        ("Pi", 1024f64.powi(5)),
        ("Ei", 1024f64.powi(6)),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let value = if let Some((suffix, mul)) = suffixes.iter().find(|(suffix, _)| s.ends_with(suffix))
    {
        s.strip_suffix(suffix)?.parse::<f64>().ok()? * mul
    } else {
        s.parse::<f64>().ok()?
    };
    (value.is_finite() && value >= 0.0).then_some(value)
}

pub fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}
pub fn items_at<'a>(v: &'a Value, pointer: &str) -> &'a [Value] {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}
pub fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_kubernetes_memory_quantities() {
        for (input, expected) in [
            ("3Gi", 3221225472.0),
            ("1.5Gi", 1610612736.0),
            ("512M", 512000000.0),
            ("1000m", 1.0),
            ("12e6", 12000000.0),
            ("0", 0.0),
        ] {
            assert_eq!(quantity(input), Some(expected), "{input}");
        }
        for input in ["unknown", "-1", "NaN", "inf", ""] {
            assert_eq!(quantity(input), None, "{input}");
        }
    }

    #[test]
    fn only_controller_owned_pods_are_included_through_replicasets() {
        let w = Workload {
            kind: "Rollout".into(),
            name: "web".into(),
            uid: "roll-uid".into(),
            pod_names: BTreeSet::new(),
        };
        let rs = vec![
            json!({"metadata":{"uid":"rs-old","ownerReferences":[{"uid":"roll-uid","controller":true}]}}),
            json!({"metadata":{"uid":"rs-canary","ownerReferences":[{"uid":"roll-uid","controller":true}]}}),
        ];
        let pods = vec![
            json!({"metadata":{"name":"stable","ownerReferences":[{"uid":"rs-old","controller":true}]}}),
            json!({"metadata":{"name":"canary","ownerReferences":[{"uid":"rs-canary","controller":true}]}}),
            json!({"metadata":{"name":"same-label-unrelated","labels":{"app":"web"},"ownerReferences":[{"uid":"rs-other","controller":true}]}}),
            json!({"metadata":{"name":"noncontroller","ownerReferences":[{"uid":"roll-uid","controller":false}]}}),
        ];
        let selected = owned_pods(&w, &pods, &rs);
        assert_eq!(
            selected
                .iter()
                .map(|p| text(p, "/metadata/name"))
                .collect::<Vec<_>>(),
            vec!["stable", "canary"]
        );
    }

    #[test]
    fn ignores_nonfinite_samples_and_keeps_real_zero() {
        let d = json!({"data":{"result":[{"metric":{"__name__":"x","pod":"p"},"value":[1,"NaN"]},{"metric":{"__name__":"x","pod":"p"},"value":[1,"+Inf"]},{"metric":{"__name__":"x","pod":"p"},"value":[1,"0"]}]}});
        let samples = parse_samples(&d);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].value, 0.0);
    }

    #[test]
    fn does_not_display_unrelated_or_secret_java_options() {
        let c = json!({"env":[{"name":"JAVA_OPTS","value":"-Xmx1G -XX:MaxMetaspaceSize=256M -javaagent:/path -Dpassword=secret"},{"name":"TOKEN","value":"secret"}]});
        assert_eq!(
            configured_flags(&c),
            vec!["-Xmx1G", "-XX:MaxMetaspaceSize=256M"]
        );
    }

    #[test]
    fn namespace_and_pod_selectors_are_escaped_and_scoped() {
        let expr = metric_expr("demo", Some(&BTreeSet::from(["web.test-1".to_string()]))).unwrap();
        assert!(expr.contains("namespace=\"demo\""));
        assert!(expr.contains("pod=~\"web\\\\.test-1\""));
        assert!(!expr.contains("pod=~\".*\""));
    }
}
