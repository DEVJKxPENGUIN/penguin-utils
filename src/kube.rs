use crate::{
    command::{strings, Poll, Runner},
    pause,
    ui::{Event, Row, State},
    Environment,
};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

pub struct Cluster {
    pub context: String,
    apps: Vec<String>,
    resources: HashMap<String, Vec<Value>>,
    core: Option<Core>,
}
struct Core {
    temp: tempfile::TempDir,
    config: PathBuf,
}

fn kubectl(r: &Runner, ctx: &str, namespace: &str, args: &[&str]) -> Result<Value> {
    let mut command = strings(&["--context", ctx, "--request-timeout=15s", "-n", namespace]);
    command.extend(strings(args));
    command.extend(strings(&["-o", "json"]));
    let out = r.run("kubectl", &command, None)?;
    serde_json::from_str(&out).context("kubectl JSON 해석 실패")
}

fn application_list(r: &Runner, ctx: &str, ns: &str) -> Result<Vec<Value>> {
    let data = kubectl(r, ctx, ns, &["get", "applications.argoproj.io"])?;
    data["items"]
        .as_array()
        .cloned()
        .context("Argo CD Application 목록이 없습니다")
}

fn probe_core(r: &Runner, ctx: &str, ns: &str) -> Result<Core> {
    let config = r.run(
        "kubectl",
        &strings(&[
            "--context",
            ctx,
            "config",
            "view",
            "--minify",
            "--raw",
            "-o",
            "json",
        ]),
        None,
    )?;
    let mut config: Value = serde_json::from_str(&config)?;
    let context = config
        .get_mut("contexts")
        .and_then(Value::as_array_mut)
        .and_then(|contexts| contexts.first_mut())
        .and_then(|context| context.get_mut("context"))
        .and_then(Value::as_object_mut)
        .context("kubeconfig에 현재 context가 없습니다")?;
    context.insert("namespace".into(), Value::String(ns.into()));
    let temp = tempfile::Builder::new()
        .prefix("penguin-argocd-")
        .tempdir()?;
    let path = temp.path().join("kubeconfig");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(serde_json::to_string(&config)?.as_bytes())?;
    let core = Core { temp, config: path };
    core.list(r, ctx, ns)?;
    Ok(core)
}

impl Core {
    fn list(&self, r: &Runner, ctx: &str, ns: &str) -> Result<Vec<Value>> {
        let out = r.output(
            "argocd",
            &strings(&[
                "--core",
                "--config",
                &self.temp.path().join("argo-config").to_string_lossy(),
                "--kube-context",
                ctx,
                "app",
                "list",
                "--app-namespace",
                ns,
                "-o",
                "json",
            ]),
            None,
            &[(
                OsString::from("KUBECONFIG"),
                self.config.as_os_str().to_owned(),
            )],
            Duration::from_secs(25),
        )?;
        if !out.success {
            bail!(
                "Argo CD core 사용 불가: {}",
                crate::command::clean(&out.error)
            );
        }
        serde_json::from_str(&out.text).context("Argo CD 목록 해석 실패")
    }
}

pub fn discover(
    r: &Runner,
    contexts: &[String],
    ns: &str,
    environment: Environment,
    project: &str,
    requested: &[String],
    tx: &Sender<Event>,
) -> Result<Vec<Cluster>> {
    let mut clusters = vec![];
    let prefix = format!("{}-{project}-", environment.name());
    for ctx in contexts {
        let items = application_list(r, ctx, ns)
            .with_context(|| format!("{ctx} 사전 점검 실패 · push하지 않았습니다"))?;
        let mut apps = vec![];
        let mut known_resources = HashMap::new();
        for item in &items {
            let name = item["metadata"]["name"].as_str().unwrap_or("");
            if !name.starts_with(&prefix) {
                continue;
            }
            if !requested.is_empty() && !requested.iter().any(|s| s == name) {
                continue;
            }
            apps.push(name.to_string());
            // Preflight the actual workload read permissions before any push.
            let resources = item["status"]["resources"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for resource in resources
                .iter()
                .filter(|resource| workload_kind(resource["kind"].as_str().unwrap_or("")).is_some())
            {
                read_workload(r, ctx, resource)?;
            }
            known_resources.insert(
                name.to_string(),
                resources
                    .into_iter()
                    .filter(|res| workload_kind(res["kind"].as_str().unwrap_or("")).is_some())
                    .collect::<Vec<_>>(),
            );
        }
        apps.sort();
        if apps.is_empty() {
            bail!("{ctx}: {prefix}* 배포 앱이 없습니다. --app 및 context를 확인하세요");
        }
        if known_resources.values().all(Vec::is_empty) {
            bail!("{ctx}: 선택한 앱에서 배포 workload를 찾지 못했습니다");
        }
        if !requested.is_empty() {
            for name in requested {
                if !apps.contains(name) {
                    bail!("{ctx}: 요청한 앱 {name}을 찾을 수 없습니다");
                }
            }
        }
        let _ = tx.send(Event::Log(format!("{ctx} · {}", apps.join(", "))));
        let core = match probe_core(r, ctx, ns) {
            Ok(core) => {
                let _ = tx.send(Event::Log(format!("{ctx} · Argo CD core 인증 성공")));
                Some(core)
            }
            Err(e) => {
                if crate::command::policy_denied(&format!("{e:#}")) {
                    return Err(e);
                }
                let _ = tx.send(Event::Log(format!(
                    "{ctx} · kubectl 사용 (core: {})",
                    crate::command::clean(&e.to_string())
                        .lines()
                        .next()
                        .unwrap_or("사용 불가")
                )));
                None
            }
        };
        clusters.push(Cluster {
            context: ctx.clone(),
            apps,
            resources: known_resources,
            core,
        });
    }
    Ok(clusters)
}

fn workload_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "Rollout" => Some("rollouts.argoproj.io"),
        "Deployment" => Some("deployments.apps"),
        "StatefulSet" => Some("statefulsets.apps"),
        "DaemonSet" => Some("daemonsets.apps"),
        "CronJob" => Some("cronjobs.batch"),
        "Job" => Some("jobs.batch"),
        _ => None,
    }
}
fn read_workload(r: &Runner, ctx: &str, resource: &Value) -> Result<Value> {
    let kind =
        workload_kind(resource["kind"].as_str().unwrap_or("")).context("지원하지 않는 workload")?;
    let name = resource["name"].as_str().context("resource name 없음")?;
    let ns = resource["namespace"].as_str().unwrap_or("default");
    kubectl(r, ctx, ns, &["get", kind, name])
}

pub fn image_matches(image: &str, env: &str, sha: &str) -> bool {
    let Some((_, tag)) = image.rsplit_once(':') else {
        return false;
    };
    let Some(short) = tag.strip_prefix(&format!("{env}-")) else {
        return false;
    };
    short.len() >= 7
        && short.len() <= sha.len()
        && short.chars().all(|c| c.is_ascii_hexdigit())
        && sha.starts_with(short)
}

fn number(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}
fn condition(v: &Value, name: &str) -> bool {
    v["status"]["conditions"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|c| c["type"] == name && c["status"] == "True")
    })
}

pub fn workload_status(workload: &Value, project: &str, env: &str, sha: &str) -> (bool, String) {
    let kind = workload["kind"].as_str().unwrap_or("");
    let spec = &workload["spec"];
    let pod = if kind == "CronJob" {
        &spec["jobTemplate"]["spec"]["template"]["spec"]
    } else {
        &spec["template"]["spec"]
    };
    let containers = pod["containers"].as_array().cloned().unwrap_or_default();
    let project_prefix = format!("{project}-");
    let images: Vec<_> = containers
        .iter()
        .filter_map(|c| c["image"].as_str())
        .filter(|image| {
            let base = image
                .rsplit('/')
                .next()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            base == project || base.starts_with(&project_prefix)
        })
        .collect();
    if images.is_empty() {
        return (false, "프로젝트 이미지 매핑 없음".into());
    }
    if !images.iter().all(|image| image_matches(image, env, sha)) {
        return (false, format!("새 이미지 대기 · {}", images.join(", ")));
    }
    if kind == "CronJob" {
        return (
            false,
            "새 CronJob 템플릿 확인 · 스케줄 실행 전에는 배포 성공을 확정할 수 없습니다".into(),
        );
    }
    if kind == "Job" {
        return (
            condition(workload, "Complete"),
            format!(
                "Job · succeeded {}",
                number(&workload["status"]["succeeded"])
            ),
        );
    }
    let status = &workload["status"];
    let observed =
        number(&status["observedGeneration"]) >= number(&workload["metadata"]["generation"]);
    let desired = if kind == "DaemonSet" {
        number(&status["desiredNumberScheduled"])
    } else {
        spec["replicas"].as_u64().unwrap_or(1)
    };
    let updated = if kind == "DaemonSet" {
        number(&status["updatedNumberScheduled"])
    } else {
        number(&status["updatedReplicas"])
    };
    let ready = if kind == "DaemonSet" {
        number(&status["numberReady"])
    } else {
        number(&status["readyReplicas"])
    };
    let available = if kind == "StatefulSet" {
        ready
    } else if kind == "DaemonSet" {
        number(&status["numberAvailable"])
    } else {
        number(&status["availableReplicas"])
    };
    let kind_ready = match kind {
        "Rollout" => {
            status["phase"] == "Healthy"
                && condition(workload, "Completed")
                && status["currentPodHash"] == status["stableRS"]
                && number(&status["replicas"]) == desired
        }
        "StatefulSet" => status["currentRevision"] == status["updateRevision"],
        "Deployment" => {
            number(&status["replicas"]) == desired && number(&status["unavailableReplicas"]) == 0
        }
        "DaemonSet" => number(&status["numberUnavailable"]) == 0,
        _ => false,
    };
    let healthy =
        observed && updated == desired && ready == desired && available >= desired && kind_ready;
    (
        healthy,
        format!(
            "{kind} · {ready}/{desired} ready · {updated} updated · {}",
            if healthy {
                "새 이미지 준비 완료"
            } else {
                "rollout 대기"
            }
        ),
    )
}

pub struct Target<'a> {
    pub namespace: &'a str,
    pub project: &'a str,
    pub environment: Environment,
    pub sha: &'a str,
}

pub fn watch(
    r: &Runner,
    clusters: &mut [Cluster],
    target: Target<'_>,
    poll: Poll,
    tx: &Sender<Event>,
) -> Result<()> {
    let Target {
        namespace: ns,
        project,
        environment: env,
        sha,
    } = target;
    let Poll { timeout, interval } = poll;
    let start = Instant::now();
    loop {
        if start.elapsed() > timeout {
            bail!("배포 확인 제한 시간 초과 · push와 빌드는 완료되었습니다. SHA: {sha}");
        }
        let mut rows = vec![];
        let mut all_ready = true;
        let mut workloads = 0;
        for cluster in clusters.iter_mut() {
            let apps = if let Some(core) = &cluster.core {
                match core.list(r, &cluster.context, ns) {
                    Ok(items) => items,
                    Err(e) => {
                        if crate::command::policy_denied(&format!("{e:#}")) {
                            return Err(e);
                        }
                        let _ = tx.send(Event::Log(format!(
                            "{} · core 조회 실패, kubectl로 상태 확인: {e}",
                            cluster.context
                        )));
                        cluster.core = None;
                        application_list(r, &cluster.context, ns)?
                    }
                }
            } else {
                application_list(r, &cluster.context, ns)?
            };
            for name in &cluster.apps {
                let app = apps
                    .iter()
                    .find(|a| a["metadata"]["name"] == *name)
                    .with_context(|| format!("{}: 앱 {name}이 사라졌습니다", cluster.context))?;
                let sync = app["status"]["sync"]["status"]
                    .as_str()
                    .unwrap_or("Unknown");
                let health = app["status"]["health"]["status"]
                    .as_str()
                    .unwrap_or("Unknown");
                let operation = app["status"]["operationState"]["phase"]
                    .as_str()
                    .unwrap_or("");
                if health == "Degraded" || matches!(operation, "Failed" | "Error") {
                    bail!(
                        "{} / {name}: {health}, operation {operation}",
                        cluster.context
                    );
                }
                let mut resources = app["status"]["resources"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                // Keep preflight workload references even if Argo's status temporarily omits them.
                for known in cluster.resources.get(name).into_iter().flatten() {
                    if !resources.iter().any(|res| {
                        res["kind"] == known["kind"]
                            && res["name"] == known["name"]
                            && res["namespace"] == known["namespace"]
                    }) {
                        resources.push(known.clone());
                    }
                }
                let mut ready = sync == "Synced"
                    && health == "Healthy"
                    && !matches!(operation, "Running" | "Terminating");
                let mut details = vec![format!("{sync} / {health}")];
                for resource in resources
                    .iter()
                    .filter(|res| workload_kind(res["kind"].as_str().unwrap_or("")).is_some())
                {
                    workloads += 1;
                    let workload = read_workload(r, &cluster.context, resource)?;
                    if workload["status"]["phase"] == "Degraded" || condition(&workload, "Failed") {
                        bail!("{} / {name}: workload 실패", cluster.context);
                    }
                    let (ok, detail) = workload_status(&workload, project, env.name(), sha);
                    ready &= ok;
                    details.push(detail);
                }
                all_ready &= ready;
                let site = cluster
                    .context
                    .strip_prefix("billing-")
                    .unwrap_or(&cluster.context)
                    .trim_end_matches("-context");
                rows.push(Row {
                    name: format!("{site} / {name}"),
                    state: if ready { State::Done } else { State::Running },
                    detail: details.join(" · "),
                });
            }
        }
        let complete = rows.iter().filter(|r| r.state == State::Done).count();
        let _ = tx.send(Event::Detail(format!(
            "{complete}/{} 앱 준비 · 새 이미지 + Synced + Healthy + rollout",
            rows.len()
        )));
        let _ = tx.send(Event::Rows(rows));
        if workloads == 0 {
            bail!("감시 앱에서 workload를 찾지 못했습니다. 배포 성공을 확정할 수 없습니다");
        }
        if all_ready {
            return Ok(());
        }
        pause(&r.cancel, interval)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn rollout() -> Value {
        json!({"kind":"Rollout","metadata":{"generation":8},"spec":{"replicas":2,"template":{"spec":{"containers":[{"image":"registry/evian-payment:sandbox-abcdef1234"},{"image":"registry/apm:2"}]}}},"status":{"phase":"Healthy","observedGeneration":"8","replicas":2,"updatedReplicas":2,"readyReplicas":2,"availableReplicas":2,"currentPodHash":"new","stableRS":"new","conditions":[{"type":"Completed","status":"True"}]}})
    }
    #[test]
    fn rejects_stale_images_even_if_healthy() {
        assert!(workload_status(&rollout(), "evian", "sandbox", "abcdef1234567890").0);
        assert!(!workload_status(&rollout(), "evian", "sandbox", "bbbbbb1234567890").0);
        assert!(!workload_status(&rollout(), "evian", "beta", "abcdef1234567890").0);
        assert!(!image_matches(
            "repo/image:sandbox-abc",
            "sandbox",
            "abcdef"
        ));
    }
    #[test]
    fn waits_for_controller_and_stable_replicaset() {
        let mut r = rollout();
        r["status"]["observedGeneration"] = json!(7);
        assert!(!workload_status(&r, "evian", "sandbox", "abcdef1234567890").0);
        r["status"]["observedGeneration"] = json!(8);
        r["status"]["stableRS"] = json!("old");
        assert!(!workload_status(&r, "evian", "sandbox", "abcdef1234567890").0);
    }
    #[test]
    fn deployment_waits_for_old_pods_to_leave() {
        let mut r = rollout();
        r["kind"] = json!("Deployment");
        r["status"]["replicas"] = json!(3);
        assert!(!workload_status(&r, "evian", "sandbox", "abcdef1234567890").0);
        r["status"]["replicas"] = json!(2);
        assert!(workload_status(&r, "evian", "sandbox", "abcdef1234567890").0);
    }
}
