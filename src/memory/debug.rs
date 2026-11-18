use super::{data::Diagnostics, diagnostic, native};
use crate::command::{clean, policy_denied, strings, Runner};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

// This is the debug container's own /tmp, not the application's filesystem.
const KEEPALIVE: &str = r#"umask 077
mkdir -p /tmp/penguin-memory-debug || exit 1
date +%s > /tmp/penguin-memory-debug/lease
last=$(date +%s)
while [ ! -f /tmp/penguin-memory-debug/stop ]; do
  if IFS= read -r renewed < /tmp/penguin-memory-debug/lease; then
    case "$renewed" in ''|*[!0-9]*) ;; *) last=$renewed ;; esac
  fi
  now=$(date +%s)
  [ "$((now-last))" -lt 300 ] || { printf '%s\n' 'penguin debug lease expired' >&2; exit 0; }
  sleep 2
done
"#;
static NEXT: AtomicU64 = AtomicU64::new(0);
#[derive(Clone, Debug)]
pub struct Options {
    pub image: String,
    pub enabled: bool,
}
struct Session {
    ctx: String,
    ns: String,
    pod: String,
    uid: String,
    container: String,
    id: String,
    name: String,
    baseline: Option<native::Snapshot>,
    failure: Option<String>,
}
pub struct Collector {
    options: Options,
    sessions: BTreeMap<String, Session>,
    halted: bool,
}
impl Collector {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            sessions: BTreeMap::new(),
            halted: false,
        }
    }
    pub fn enabled(&self) -> bool {
        self.options.enabled
    }
    pub fn clear(&mut self) {
        if !self.halted {
            for s in self.sessions.values() {
                stop(s)
            }
        }
        self.sessions.clear();
    }
    pub fn retain(&mut self, ctx: &str, ns: &str, pods: &[super::data::Pod]) {
        let removed: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.ctx == ctx
                    && s.ns == ns
                    && !pods.iter().any(|p| {
                        p.name == s.pod
                            && p.containers
                                .iter()
                                .any(|c| c.name == s.container && c.id == s.id && c.running)
                    })
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in removed {
            if let Some(s) = self.sessions.remove(&key) {
                if !self.halted {
                    stop(&s)
                }
            }
        }
    }
    pub fn collect(&mut self, r: &Runner, target: Target<'_>, deep: bool, d: &mut Diagnostics) {
        if !self.options.enabled || self.halted {
            return;
        }
        if !d.lightweight.lines().any(|line| {
            line.starts_with("STATUS: Name:") && line.split_whitespace().last() == Some("java")
        }) {
            return;
        }
        let result = self.collect_inner(r, &target, deep, d);
        if let Err(error) = result {
            let message = format!("{error:#}");
            if policy_denied(&message) {
                self.halted = true;
                d.error = Some(clean(&message));
            }
            // Dump only categorical errors. The original is visible in the TUI.
            d.native = Some(native::Snapshot {
                sampled_at_ms: native::millis(),
                finished_at_ms: native::millis(),
                nmt_status: failure_kind(&message).into(),
                smaps_status: "unavailable".into(),
                attribution_status: "unavailable".into(),
                ..native::Snapshot::default()
            });
            d.error = Some(format!("임시 JDK 진단: {}", clean(&message)));
        }
    }
    fn collect_inner(
        &mut self,
        r: &Runner,
        t: &Target<'_>,
        deep: bool,
        d: &mut Diagnostics,
    ) -> Result<()> {
        let identity = d
            .lightweight
            .lines()
            .find_map(|line| line.strip_prefix("IDENTITY "))
            .context("Java PID 신원 확인 불가")?;
        let parts: Vec<_> = identity
            .split_whitespace()
            .map(str::parse::<u64>)
            .collect::<std::result::Result<_, _>>()?;
        if parts.len() != 4 || parts[0] == 0 {
            bail!("Java PID 신원 확인 불가")
        }
        let (pid, uid, gid, start) = (parts[0], parts[1], parts[2], parts[3]);
        let key = format!("{}/{}/{}/{}", t.ctx, t.ns, t.pod, t.id);
        if !self.sessions.contains_key(&key) {
            let old: Vec<_> = self
                .sessions
                .iter()
                .filter(|(_, s)| {
                    s.ctx == t.ctx && s.ns == t.ns && s.pod == t.pod && s.container == t.container
                })
                .map(|(k, _)| k.clone())
                .collect();
            for key in old {
                if let Some(session) = self.sessions.remove(&key) {
                    stop(&session)
                }
            }
            let pod = get_pod(r, t.ctx, t.ns, t.pod)?;
            validate(&pod, t)?;
            let image = image(&self.options.image, t.version)?;
            let name = format!(
                "penguin-jdk-{}-{}",
                native::millis(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let pod_uid = pod["metadata"]["uid"]
                .as_str()
                .context("Pod UID 없음")?
                .to_string();
            let entry = json!({"name":name,"image":image,"imagePullPolicy":"IfNotPresent","targetContainerName":t.container,
                "command":["sh","-c",KEEPALIVE],"securityContext":{"runAsUser":uid,"runAsGroup":gid,"allowPrivilegeEscalation":false,
                "capabilities":{"drop":["ALL"],"add":["SYS_PTRACE"]},"seccompProfile":{"type":"RuntimeDefault"}}});
            let mut entries = pod["spec"]["ephemeralContainers"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            entries.push(entry);
            let patch = json!([{"op":"test","path":"/metadata/uid","value":pod_uid},
                {"op":"test","path":"/metadata/resourceVersion","value":pod["metadata"]["resourceVersion"]},
                {"op":"add","path":"/spec/ephemeralContainers","value":entries}]);
            // Cache before mutation: an interrupted API response must never cause
            // an automatic second container to be created on the next refresh.
            self.sessions.insert(
                key.clone(),
                Session {
                    ctx: t.ctx.into(),
                    ns: t.ns.into(),
                    pod: t.pod.into(),
                    uid: pod_uid,
                    container: t.container.into(),
                    id: t.id.into(),
                    name: name.clone(),
                    baseline: None,
                    failure: None,
                },
            );
            let response = r.output(
                "kubectl",
                &strings(&[
                    "--context",
                    t.ctx,
                    "--request-timeout=15s",
                    "-n",
                    t.ns,
                    "patch",
                    "pod",
                    t.pod,
                    "--subresource=ephemeralcontainers",
                    "--type=json",
                    "-p",
                    &patch.to_string(),
                    "-o",
                    "name",
                ]),
                None,
                &[],
                Duration::from_secs(20),
            );
            match response {
                Ok(out) if out.success => {}
                Ok(out) => {
                    let message = clean(&out.error);
                    self.sessions.get_mut(&key).unwrap().failure = Some(message.clone());
                    bail!("{message}")
                }
                Err(e) => {
                    self.sessions.get_mut(&key).unwrap().failure = Some(e.to_string());
                    return Err(e);
                }
            }
        }
        let session = self.sessions.get_mut(&key).unwrap();
        if let Some(failure) = &session.failure {
            bail!("{failure}")
        }
        let wait = Instant::now();
        loop {
            let pod = get_pod(r, t.ctx, t.ns, t.pod)?;
            validate(&pod, t)?;
            if pod["metadata"]["uid"].as_str() != Some(&session.uid) {
                bail!("대상 Pod가 교체되었습니다")
            }
            let state = pod["status"]["ephemeralContainerStatuses"]
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .find(|s| s["name"].as_str() == Some(&session.name))
                })
                .map(|s| &s["state"]);
            if let Some(state) = state {
                if state.get("running").is_some() {
                    break;
                }
                if state.get("terminated").is_some() {
                    bail!("디버그 컨테이너가 종료되었습니다 · memory 화면을 다시 열어주세요")
                }
                if let Some(waiting) = state.get("waiting") {
                    let reason = waiting["reason"].as_str().unwrap_or("대기 중");
                    if [
                        "ImagePullBackOff",
                        "ErrImagePull",
                        "CreateContainerConfigError",
                        "CreateContainerError",
                    ]
                    .contains(&reason)
                    {
                        bail!("{reason}: {}", waiting["message"].as_str().unwrap_or(""))
                    }
                }
            }
            if wait.elapsed() > Duration::from_secs(20) {
                bail!("디버그 이미지 준비 대기 중 · 다음 갱신에서 같은 컨테이너 재확인")
            }
            if r.cancel.load(Ordering::SeqCst) {
                bail!("취소됨")
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let sampled = native::millis();
        let script = script(pid, start, deep);
        let out = r.output(
            "kubectl",
            &strings(&[
                "--context",
                t.ctx,
                "--request-timeout=45s",
                "-n",
                t.ns,
                "exec",
                t.pod,
                "-c",
                &session.name,
                "--",
                "sh",
                "-c",
                &script,
            ]),
            None,
            &[],
            Duration::from_secs(50),
        )?;
        if !out.success {
            bail!("{} {}", clean(&out.error), clean(&out.text))
        }
        if !out.text.contains("PENGUIN_NATIVE_END") {
            bail!("진단 출력이 불완전합니다")
        }
        let mut snapshot = native::parse(
            section(&out.text, "NMT"),
            section(&out.text, "MAPPINGS"),
            sampled,
        );
        snapshot.pid = pid.try_into()?;
        snapshot.process_start_ticks = start;
        snapshot.debug_container = session.name.clone();
        if session
            .baseline
            .as_ref()
            .is_none_or(|b| b.process_start_ticks != start)
        {
            session.baseline = Some(snapshot.clone());
        }
        // A failed first read must not prevent a later successful baseline.
        if let Some(b) = &mut session.baseline {
            if b.nmt_status != "ok" && snapshot.nmt_status == "ok" {
                b.nmt = snapshot.nmt.clone();
                b.nmt_status = "ok".into();
                b.nmt_baseline_at_ms = Some(sampled);
            }
            if b.smaps_status != "ok" && snapshot.smaps_status == "ok" {
                b.metrics = snapshot.metrics.clone();
                b.smaps_status = "ok".into();
                b.mapping_baseline_at_ms = Some(sampled);
            }
            native::compare(&mut snapshot, b);
        }
        if deep {
            let parsed = diagnostic::parse(&out.text, true);
            d.deep = parsed.deep;
            d.deep_at = parsed.deep_at;
        }
        d.native = Some(snapshot);
        Ok(())
    }
}
pub struct Target<'a> {
    pub ctx: &'a str,
    pub ns: &'a str,
    pub pod: &'a str,
    pub container: &'a str,
    pub id: &'a str,
    pub version: Option<&'a str>,
}
fn image(template: &str, version: Option<&str>) -> Result<String> {
    if !template.contains("{major}") {
        return Ok(template.into());
    }
    let version =
        version.context("JVM 버전 미수집 · --debug-image로 호환 JDK 이미지를 지정하세요")?;
    let major = version.split('.').next().unwrap_or("");
    if major.parse::<u32>().ok().is_none_or(|m| m < 17) {
        bail!("자동 JDK 선택은 Java 17 이상 지원 · --debug-image를 지정하세요")
    }
    // Match the observed Zulu 25.0.1+8 app rather than a changing JDK update.
    let tag = if version.starts_with("25.0.1") {
        "25.0.1-25.30".to_string()
    } else {
        format!("{major}-latest")
    };
    Ok(template
        .replace("{major}-latest", &tag)
        .replace("{major}", major))
}
fn get_pod(r: &Runner, ctx: &str, ns: &str, pod: &str) -> Result<Value> {
    let out = r.output(
        "kubectl",
        &strings(&[
            "--context",
            ctx,
            "--request-timeout=10s",
            "-n",
            ns,
            "get",
            "pod",
            pod,
            "-o",
            "json",
        ]),
        None,
        &[],
        Duration::from_secs(15),
    )?;
    if !out.success {
        bail!("{}", clean(&out.error))
    }
    Ok(serde_json::from_str(&out.text)?)
}
fn validate(pod: &Value, t: &Target<'_>) -> Result<()> {
    if pod["metadata"].get("deletionTimestamp").is_some() {
        bail!("대상 Pod 종료 중")
    }
    let current = pod["status"]["containerStatuses"]
        .as_array()
        .and_then(|ss| ss.iter().find(|s| s["name"].as_str() == Some(t.container)));
    if current.and_then(|s| s["containerID"].as_str()) != Some(t.id)
        || current.is_none_or(|s| s["state"].get("running").is_none())
    {
        bail!("대상 컨테이너가 재시작 또는 교체되었습니다")
    }
    Ok(())
}
fn section<'a>(s: &'a str, key: &str) -> &'a str {
    s.split_once(&format!("---{key}---"))
        .map(|(_, s)| s.split("\n---").next().unwrap_or(""))
        .unwrap_or("")
}
fn failure_kind(error: &str) -> &'static str {
    if error.contains("ImagePull") || error.contains("image pull") {
        "image_pull_failed"
    } else if error.contains("Forbidden") || error.contains("forbidden") {
        "forbidden"
    } else if error.contains("교체") || error.contains("재시작") || error.contains("TARGET_CHANGED")
    {
        "target_changed"
    } else if error.contains("Java PID") {
        "target_identity_unavailable"
    } else if error.contains("대기 중") {
        "debug_pending"
    } else if policy_denied(error) {
        "policy_denied"
    } else {
        "debug_failed"
    }
}
fn stop(s: &Session) {
    let r = Runner::new(Arc::new(AtomicBool::new(false)));
    // Never signal PID 1: the shared process namespace's PID 1 is the APP.
    let _ = r.output(
        "kubectl",
        &strings(&[
            "--context",
            &s.ctx,
            "--request-timeout=2s",
            "-n",
            &s.ns,
            "exec",
            &s.pod,
            "-c",
            &s.name,
            "--",
            "sh",
            "-c",
            "touch /tmp/penguin-memory-debug/stop",
        ]),
        None,
        &[],
        Duration::from_secs(3),
    );
}
impl Drop for Collector {
    fn drop(&mut self) {
        self.clear();
    }
}

fn script(pid: u64, start: u64, deep: bool) -> String {
    let mut s = format!(
        r#"set -f
pid={pid}
expected={start}
renew_lease() {{
 lease=/tmp/penguin-memory-debug/lease
 date +%s > "$lease.$$" && mv -f "$lease.$$" "$lease"
}}
check_target() {{
 IFS= read -r comm < "/proc/$pid/comm" || return 1
 [ "$comm" = java ] || return 1
 IFS= read -r statline < "/proc/$pid/stat" || return 1
 rest=${{statline##*) }}; set -- $rest; shift 19
 [ "$1" = "$expected" ]
}}
check_target || {{ printf '%s\n' TARGET_CHANGED; exit 4; }}
renew_lease || exit 1
printf '%s\n' '---NMT---'
if command -v jcmd >/dev/null 2>&1; then
 nmt=$(timeout 15 jcmd "$pid" VM.native_memory detail scale=KB 2>&1)
 case "$nmt" in *'Detail tracking is not enabled'*) nmt=$(timeout 15 jcmd "$pid" VM.native_memory summary scale=KB 2>&1);; esac
 printf '%s\n' "$nmt"
else printf '%s\n' JCMD_MISSING; fi
printf '%s\n' '---MAPPINGS---'
if [ -r "/proc/$pid/smaps" ]; then
 while IFS= read -r line; do
  case "$line" in [0-9a-f]*-[0-9a-f]*' '*|Rss:*|Pss:*|Anonymous:*|Private_Dirty:*|Swap:*) printf '%s\n' "$line";; esac
 done < "/proc/$pid/smaps"
else printf '%s\n' SMAPS_UNAVAILABLE; fi
printf '%s\n' PENGUIN_SMAPS_END
"#
    );
    if deep {
        s.push_str(
            r#"printf '%s\n' '---FLAGS---'
timeout 15 jcmd "$pid" VM.flags -all 2>&1 || true
printf '%s\n' '---THREADS---'
timeout 15 jcmd "$pid" Thread.print 2>&1 || true
"#,
        )
    }
    s.push_str("check_target || { printf '%s\\n' TARGET_CHANGED; exit 4; }\nrenew_lease || exit 1\nprintf '%s\\n' '---END---' PENGUIN_NATIVE_END\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keepalive_tolerates_an_interrupted_lease_write() {
        use std::{fs, process::Command, thread};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_str().unwrap();
        let source = KEEPALIVE
            .replace("/tmp/penguin-memory-debug", path)
            .replace("sleep 2", "sleep 0.01");
        let mut child = Command::new("sh").args(["-c", &source]).spawn().unwrap();
        let result = (|| {
            let lease = root.path().join("lease");
            let deadline = Instant::now() + Duration::from_secs(3);
            while fs::read_to_string(&lease)
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                assert!(Instant::now() < deadline, "keepalive did not initialize");
                thread::sleep(Duration::from_millis(5));
            }
            // Force the old truncate/read race instead of relying on its timing.
            fs::write(&lease, "").unwrap();
            thread::sleep(Duration::from_millis(100));
            let alive = child.try_wait().unwrap().is_none();
            fs::write(root.path().join("stop"), "").unwrap();
            alive
        })();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            result,
            "an empty lease must not terminate an active diagnostic session"
        );
    }
    #[test]
    fn debug_target_identity_and_image_are_explicit() {
        assert_eq!(
            image("nexus.example/azul:{major}-latest", Some("25.0.1+8")).unwrap(),
            "nexus.example/azul:25.0.1-25.30"
        );
        assert!(image("jdk:{major}", None).is_err());
        let t = Target {
            ctx: "ctx",
            ns: "ns",
            pod: "pod",
            container: "web",
            id: "cid",
            version: None,
        };
        let p = json!({"status":{"containerStatuses":[{"name":"web","containerID":"cid","state":{"running":{}}}]}});
        assert!(validate(&p, &t).is_ok());
        let mut p = p;
        p["status"]["containerStatuses"][0]["containerID"] = json!("new");
        assert!(validate(&p, &t).is_err());
        assert!(!KEEPALIVE.contains("kill"));
        assert!(KEEPALIVE.contains("300"));
        assert!(script(1, 123, false).contains("check_target"));
        assert!(!script(1, 123, false).contains("Thread.print"));
    }
}
