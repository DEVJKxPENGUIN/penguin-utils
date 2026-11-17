use super::data::Diagnostics;
use crate::command::{clean, strings, Runner};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

// Fixed, read-only script. No workload names, env values, or user input is interpolated.
// Find the Java PID instead of assuming PID 1 (which can be tini or a shell).
const LIGHT: &str = r#"
pid=""
for f in /proc/[0-9]*/comm; do
  IFS= read -r comm < "$f" 2>/dev/null || continue
  if [ "$comm" = java ]; then
    p=${f#/proc/}; p=${p%/comm}
    if [ -n "$pid" ]; then printf '%s\n' 'MULTIPLE_JVMS'; exit 2; fi
    pid=$p
  fi
done
if [ -z "$pid" ]; then pid=1; fi
printf 'PID %s\n' "$pid"
uid=""; gid=""
while IFS= read -r line; do
  case "$line" in Uid:*) set -- $line; uid=$3;; Gid:*) set -- $line; gid=$3;; esac
done < "/proc/$pid/status"
IFS= read -r statline < "/proc/$pid/stat"
rest=${statline##*) }; set -f; set -- $rest
if [ "$#" -ge 20 ] && [ -n "$uid" ] && [ -n "$gid" ]; then
  shift 19
  printf 'IDENTITY %s %s %s %s\n' "$pid" "$uid" "$gid" "$1"
fi
printf '%s\n' '---STATUS---'
cat "/proc/$pid/status" 2>/dev/null || printf '%s\n' 'STATUS_UNAVAILABLE'
printf '%s\n' '---SMAPS---'
cat "/proc/$pid/smaps_rollup" 2>/dev/null || printf '%s\n' 'SMAPS_UNAVAILABLE'
printf '%s\n' '---CGROUP---'
cat "/proc/$pid/cgroup" 2>/dev/null
printf '%s\n' '---MEMORY---'
cg2=""; cg1=""
while IFS=: read -r hierarchy controllers path; do
  if [ "$hierarchy" = 0 ] && [ -z "$controllers" ]; then cg2="/sys/fs/cgroup$path"; fi
  case ",$controllers," in *,memory,*) cg1="/sys/fs/cgroup/memory$path" ;; esac
done < "/proc/$pid/cgroup"
if [ -n "$cg2" ] && [ -r "$cg2/memory.current" ]; then
  for f in memory.current memory.max memory.events memory.stat; do
    printf '%s\n' "$f"; cat "$cg2/$f" 2>/dev/null
  done
elif [ -n "$cg1" ] && [ -r "$cg1/memory.stat" ]; then
  for f in memory.usage_in_bytes memory.limit_in_bytes memory.failcnt memory.stat; do
    printf '%s\n' "$f"; cat "$cg1/$f" 2>/dev/null
  done
else
  printf '%s\n' 'CGROUP_NOT_NAMESPACED_OR_UNAVAILABLE'
fi
"#;

const DEEP: &str = r#"
if [ "$pid" = 1 ]; then
  IFS= read -r comm < /proc/1/comm 2>/dev/null
  if [ "$comm" != java ]; then printf '%s\n' '---NO_JAVA---'; exit 0; fi
fi
if ! command -v jcmd >/dev/null 2>&1; then printf '%s\n' '---NO_JCMD---'; exit 0; fi
printf '%s\n' '---FLAGS---'
jcmd "$pid" VM.flags -all 2>&1 || true
printf '%s\n' '---NMT---'
jcmd "$pid" VM.native_memory summary scale=KB 2>&1 || true
printf '%s\n' '---THREADS---'
jcmd "$pid" Thread.print 2>&1 || true
"#;

pub fn collect(
    r: &Runner,
    ctx: &str,
    ns: &str,
    pod: &str,
    container: &str,
    deep: bool,
) -> Diagnostics {
    match execute(r, ctx, ns, pod, container, deep) {
        Ok(d) => d,
        Err(e) => Diagnostics {
            error: Some(format!("exec: {e:#}")),
            ..Diagnostics::default()
        },
    }
}

fn execute(
    r: &Runner,
    ctx: &str,
    ns: &str,
    pod: &str,
    container: &str,
    deep: bool,
) -> Result<Diagnostics> {
    let script = if deep {
        format!("{LIGHT}\n{DEEP}")
    } else {
        LIGHT.to_string()
    };
    let args = strings(&[
        "--context",
        ctx,
        "--request-timeout=12s",
        "-n",
        ns,
        "exec",
        pod,
        "-c",
        container,
        "--",
        "sh",
        "-c",
        &script,
    ]);
    // Use kubectl's configured transport unchanged, including all managed proxy settings.
    let out = r.output(
        "kubectl",
        &args,
        None,
        &[],
        Duration::from_secs(if deep { 35 } else { 15 }),
    )?;
    if !out.success {
        anyhow::bail!("{}", clean(&format!("{} {}", out.error, out.text)));
    }
    Ok(parse(&out.text, deep))
}

fn section<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("---{name}---");
    source
        .split_once(&marker)
        .map(|(_, s)| s.split("---").next().unwrap_or("").trim())
        .unwrap_or("")
}

pub fn parse(source: &str, deep: bool) -> Diagnostics {
    let mut light = vec![];
    if let Some(line) = source.lines().find(|l| l.starts_with("PID ")) {
        light.push(line.to_string());
    }
    if let Some(line) = source.lines().find(|l| l.starts_with("IDENTITY ")) {
        light.push(line.to_string());
    }
    for name in ["STATUS", "SMAPS"] {
        for line in section(source, name).lines() {
            if line.ends_with("_UNAVAILABLE") {
                light.push(format!("{name}: 조회 불가 (파일 미지원 또는 권한 부족)"));
                continue;
            }
            let key = line.split(':').next().unwrap_or("");
            if [
                "Name",
                "VmRSS",
                "RssAnon",
                "RssFile",
                "RssShmem",
                "VmSwap",
                "Threads",
                "Rss",
                "Pss",
                "Pss_Anon",
                "Pss_File",
                "Private_Clean",
                "Private_Dirty",
                "Anonymous",
                "AnonHugePages",
                "Swap",
            ]
            .contains(&key)
            {
                light.push(format!("{name}: {}", clean(line)));
            }
        }
    }
    for line in section(source, "MEMORY").lines() {
        let key = line.split_whitespace().next().unwrap_or("");
        if line.chars().next().is_some_and(|c| c.is_ascii_digit())
            || [
                "memory.current",
                "memory.max",
                "memory.events",
                "memory.usage_in_bytes",
                "memory.limit_in_bytes",
                "memory.failcnt",
                "anon",
                "file",
                "kernel",
                "kernel_stack",
                "pagetables",
                "sock",
                "shmem",
                "file_mapped",
                "file_dirty",
                "file_writeback",
                "inactive_anon",
                "active_anon",
                "inactive_file",
                "active_file",
                "slab_reclaimable",
                "slab_unreclaimable",
                "rss",
                "cache",
                "total_rss",
                "total_cache",
                "total_inactive_file",
                "total_active_file",
                "low",
                "high",
                "max",
                "oom",
                "oom_kill",
                "CGROUP_NOT_NAMESPACED_OR_UNAVAILABLE",
            ]
            .contains(&key)
        {
            light.push(clean(line));
        }
    }
    let mut details = vec![];
    if deep {
        if source.contains("---NO_JAVA---") {
            details.push("Java 프로세스 없음 · /proc 진단만 표시".into());
        } else if source.contains("---NO_JCMD---") {
            details.push("jcmd 미설치 · /proc 진단만 표시".into());
        } else {
            details.push("실행 중 JVM flags (선별)".into());
            let flags = effective_flags(section(source, "FLAGS"));
            if flags.is_empty() {
                details.push("JVM flags 조회 불가".into());
            } else {
                details.extend(flags);
            }
            details.push("NMT · JVM 내부 추적값 (reserved/committed ≠ RSS)".into());
            let nmt = section(source, "NMT");
            if nmt.is_empty() {
                details.push("NMT 응답 없음".into());
            } else {
                details.extend(
                    nmt.lines()
                        .filter(|l| !l.trim().is_empty())
                        .take(100)
                        .map(clean),
                );
            }
            let threads = section(source, "THREADS");
            let counts = thread_groups(threads);
            details.push("스레드 이름별 개수 (숫자를 #으로 묶음)".into());
            if counts.is_empty() {
                details.push(format!(
                    "스레드 목록 조회 불가: {}",
                    clean(threads).chars().take(250).collect::<String>()
                ));
            } else {
                details.extend(
                    counts
                        .into_iter()
                        .take(35)
                        .map(|(name, n)| format!("{n:>4}  {name}")),
                );
            }
        }
    }
    Diagnostics {
        lightweight: light.join("\n"),
        light_at: Some(SystemTime::now()),
        deep: details,
        deep_at: deep.then(SystemTime::now),
        error: None,
        native: None,
    }
}

fn effective_flags(source: &str) -> Vec<String> {
    let keys = [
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
        "NativeMemoryTracking",
    ];
    let mut flags = vec![];
    for line in source.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() >= 4 && keys.contains(&fields[1]) && matches!(fields[2], "=" | ":=") {
            flags.push(format!("{} = {}", fields[1], fields[3]));
        } else {
            for field in fields {
                if field
                    .strip_prefix("-XX:")
                    .and_then(|f| f.split_once('='))
                    .is_some_and(|(key, _)| keys.contains(&key))
                {
                    flags.push(clean(field));
                }
            }
        }
    }
    flags
}

fn thread_groups(source: &str) -> Vec<(String, usize)> {
    let mut groups = BTreeMap::<String, usize>::new();
    for line in source.lines().filter(|l| l.starts_with('"')) {
        if let Some(name) = line[1..].split('"').next() {
            let mut last_digit = false;
            let name: String = name
                .chars()
                .filter_map(|c| {
                    if c.is_ascii_digit() {
                        if last_digit {
                            None
                        } else {
                            last_digit = true;
                            Some('#')
                        }
                    } else {
                        last_digit = false;
                        Some(c)
                    }
                })
                .collect();
            *groups.entry(name).or_default() += 1;
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thread_names_group_numbers_without_retaining_stacks() {
        let groups = thread_groups("\"http-nio-8080-exec-1\" #1 daemon\n\tat com.example.Secret\n\"http-nio-8080-exec-22\" #2 daemon\n\"GC Thread#0\" os_prio=0");
        assert_eq!(groups[0], ("http-nio-#-exec-#".into(), 2));
        assert_eq!(groups.len(), 2);
    }
    #[test]
    fn missing_jcmd_and_unavailable_nmt_are_explicit() {
        let d=parse("PID 8\n---STATUS---\nVmRSS: 1234 kB\nThreads: 23\n---SMAPS---\nPss: 500 kB\n---MEMORY---\nanon 1024\n---NO_JCMD---",true);
        assert!(d.lightweight.contains("VmRSS: 1234"));
        assert!(d.deep[0].contains("jcmd 미설치"));
        let d=parse("---FLAGS---\n-XX:MaxHeapSize=1073741824\n---NMT---\nNative memory tracking is not enabled\n---THREADS---\n",true);
        assert!(d.deep.iter().any(|s| s.contains("not enabled")));
    }

    #[test]
    fn reads_default_effective_flags_and_ignores_unrelated_values() {
        let flags=effective_flags("size_t ThreadStackSize = 1024 {pd product} {default}\nuint ConcGCThreads = 12 {product} {ergonomic}\nccstr Unrelated = secret\n-XX:MaxHeapSize=1073741824");
        assert_eq!(
            flags,
            vec![
                "ThreadStackSize = 1024",
                "ConcGCThreads = 12",
                "-XX:MaxHeapSize=1073741824"
            ]
        );
    }
}
