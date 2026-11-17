//! Structured NMT and per-mapping RSS, collected without installing tools in the app.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub sampled_at_ms: u64,
    pub finished_at_ms: u64,
    pub baseline_at_ms: Option<u64>,
    pub nmt_baseline_at_ms: Option<u64>,
    pub mapping_baseline_at_ms: Option<u64>,
    pub debug_container: String,
    pub pid: u32,
    pub process_start_ticks: u64,
    pub nmt_status: String,
    pub smaps_status: String,
    pub attribution_status: String,
    pub metrics: BTreeMap<String, f64>,
    pub nmt: BTreeMap<String, Allocation>,
    pub mappings: Vec<Mapping>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Allocation {
    pub reserved_bytes: u64,
    pub committed_bytes: u64,
    pub reserved_delta_bytes: Option<i64>,
    pub committed_delta_bytes: Option<i64>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Mapping {
    // Keep addresses as hex text, never floating point (which loses precision).
    pub start: String,
    pub end: String,
    pub permissions: String,
    pub kind: String,
    pub name: String,
    pub nmt_category: Option<String>,
    pub size_bytes: u64,
    pub rss_bytes: u64,
    pub pss_bytes: u64,
    pub anonymous_bytes: u64,
    pub private_dirty_bytes: u64,
    pub swap_bytes: u64,
}
#[derive(Clone, Debug)]
struct Region {
    start: u64,
    end: u64,
    category: String,
}

pub const COLUMNS: &[&str] = &[
    "mapping_count",
    "mapping_rss_bytes",
    "mapping_pss_bytes",
    "mapping_anonymous_bytes",
    "mapping_private_dirty_bytes",
    "mapping_swap_bytes",
    "mapping_anon_rss_bytes",
    "mapping_file_rss_bytes",
    "mapping_native_heap_rss_bytes",
    "mapping_stack_rss_bytes",
    "mapping_special_rss_bytes",
    "mapping_nmt_java_heap_rss_bytes",
    "mapping_nmt_thread_stack_rss_bytes",
    "mapping_nmt_other_rss_bytes",
    "mapping_nmt_unattributed_rss_bytes",
    "mapping_rss_delta_bytes",
    "mapping_anonymous_delta_bytes",
    "mapping_file_rss_delta_bytes",
    "mapping_native_heap_rss_delta_bytes",
    "mapping_stack_rss_delta_bytes",
];

pub fn millis() -> u64 {
    crate::dump::model::millis(std::time::SystemTime::now())
}
fn hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
}
fn range(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.trim().trim_matches(['[', ']']).split_once('-')?;
    let (a, b) = (hex(a)?, hex(b)?);
    (a < b).then_some((a, b))
}
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase())
        } else if !out.ends_with('_') {
            out.push('_')
        }
    }
    out.trim_matches('_').into()
}
fn kb(s: &str) -> Option<u64> {
    s.trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}
fn nmt(source: &str) -> BTreeMap<String, Allocation> {
    let mut out = BTreeMap::new();
    for line in source.lines() {
        let category = if line.starts_with("Total:") {
            "total".into()
        } else if line.trim_start().starts_with('-') {
            slug(
                line.trim()
                    .trim_start_matches('-')
                    .split('(')
                    .next()
                    .unwrap_or(""),
            )
        } else {
            continue;
        };
        let Some((_, r)) = line.split_once("reserved=") else {
            continue;
        };
        let Some((_, c)) = line.split_once("committed=") else {
            continue;
        };
        if let (Some(reserved_bytes), Some(committed_bytes)) = (kb(r), kb(c)) {
            out.insert(
                category,
                Allocation {
                    reserved_bytes,
                    committed_bytes,
                    ..Allocation::default()
                },
            );
        }
    }
    out
}
fn regions(source: &str) -> Vec<Region> {
    let mut out = vec![];
    let Some((_, map)) = source.split_once("Virtual memory map:") else {
        return out;
    };
    for line in map.lines() {
        let line = line.trim();
        if !line.starts_with("[0x") || !line.contains("reserved") {
            continue;
        }
        let Some((address, rest)) = line.split_once(']') else {
            continue;
        };
        let Some((start, end)) = range(address) else {
            continue;
        };
        let Some((_, name)) = rest.split_once(" for ") else {
            continue;
        };
        let category = name
            .split(" from")
            .next()
            .unwrap_or(name)
            .trim()
            .to_string();
        if !category.is_empty() {
            out.push(Region {
                start,
                end,
                category,
            })
        }
    }
    out
}

pub fn parse(nmt_source: &str, smaps: &str, sampled_at_ms: u64) -> Snapshot {
    let allocations = nmt(nmt_source);
    let regions = regions(nmt_source);
    let mut snapshot = Snapshot {
        sampled_at_ms,
        finished_at_ms: millis(),
        nmt_status: if allocations.contains_key("total") {
            "ok"
        } else if nmt_source.contains("tracking is not enabled") {
            "disabled"
        } else if nmt_source.contains("JCMD_MISSING") {
            "client_missing"
        } else {
            "attach_failed"
        }
        .into(),
        smaps_status: "unavailable".into(),
        attribution_status: if regions.is_empty() {
            "nmt_detail_unavailable"
        } else {
            "nmt_detail_ranges"
        }
        .into(),
        nmt: allocations,
        ..Snapshot::default()
    };
    // A missing terminator means truncation or an interrupted remote read. Never
    // publish partial totals as if they covered the whole process.
    if !smaps.contains("PENGUIN_SMAPS_END") {
        snapshot.smaps_status = "incomplete".into();
        return snapshot;
    }
    if smaps.contains("SMAPS_UNAVAILABLE") {
        return snapshot;
    }
    let mut current: Option<Mapping> = None;
    let mut have_rss = false;
    let mut valid = true;
    let finish = |current: &mut Option<Mapping>,
                  have_rss: bool,
                  valid: &mut bool,
                  out: &mut Vec<Mapping>| {
        if let Some(mapping) = current.take() {
            if have_rss {
                out.push(mapping)
            } else {
                *valid = false
            }
        }
    };
    for line in smaps.lines() {
        let f: Vec<_> = line.split_whitespace().collect();
        if f.len() >= 5 {
            if let Some((start, end)) = range(f[0]) {
                finish(&mut current, have_rss, &mut valid, &mut snapshot.mappings);
                have_rss = false;
                let name = f.get(5..).unwrap_or(&[]).join(" ");
                let kind = if name.is_empty() || name.starts_with("[anon:") {
                    "anon"
                } else if name == "[heap]" {
                    "native_heap"
                } else if name.starts_with("[stack") {
                    "stack"
                } else if name.starts_with('[') {
                    "special"
                } else {
                    "file"
                };
                // Paths can contain application-specific data. Preserve only a
                // basename; unnamed/custom named anonymous mappings stay unnamed.
                let display = match kind {
                    "anon" => String::new(),
                    "file" => name
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(160)
                        .collect(),
                    _ => name.chars().take(80).collect(),
                };
                let matching: Vec<_> = regions
                    .iter()
                    .filter(|r| r.start <= start && end <= r.end)
                    .collect();
                let overlapping = regions
                    .iter()
                    .any(|r| r.start < end && start < r.end && !(r.start <= start && end <= r.end));
                let category = if matching.len() == 1 && !overlapping {
                    Some(matching[0].category.clone())
                } else {
                    None
                };
                current = Some(Mapping {
                    start: format!("{start:x}"),
                    end: format!("{end:x}"),
                    permissions: f[1].into(),
                    kind: kind.into(),
                    name: display,
                    nmt_category: category,
                    size_bytes: end - start,
                    ..Mapping::default()
                });
                continue;
            }
        }
        if let Some(mapping) = &mut current {
            if f.len() != 3 || f[2] != "kB" {
                continue;
            }
            let Some(value) = f[1].parse::<u64>().ok().and_then(|v| v.checked_mul(1024)) else {
                valid = false;
                continue;
            };
            match f[0] {
                "Rss:" => {
                    mapping.rss_bytes = value;
                    have_rss = true
                }
                "Pss:" => mapping.pss_bytes = value,
                "Anonymous:" => mapping.anonymous_bytes = value,
                "Private_Dirty:" => mapping.private_dirty_bytes = value,
                "Swap:" => mapping.swap_bytes = value,
                _ => {}
            }
        }
    }
    finish(&mut current, have_rss, &mut valid, &mut snapshot.mappings);
    if !valid || snapshot.mappings.is_empty() {
        snapshot.mappings.clear();
        snapshot.smaps_status = "incomplete".into();
        return snapshot;
    }
    snapshot.smaps_status = "ok".into();
    for name in &COLUMNS[..15] {
        snapshot.metrics.insert((*name).into(), 0.0);
    }
    for m in &snapshot.mappings {
        let mut add = |k: &str, v: u64| {
            *snapshot.metrics.entry(k.into()).or_default() += v as f64;
        };
        add("mapping_count", 1);
        add("mapping_rss_bytes", m.rss_bytes);
        add("mapping_pss_bytes", m.pss_bytes);
        add("mapping_anonymous_bytes", m.anonymous_bytes);
        add("mapping_private_dirty_bytes", m.private_dirty_bytes);
        add("mapping_swap_bytes", m.swap_bytes);
        add(&format!("mapping_{}_rss_bytes", m.kind), m.rss_bytes);
        // Only attribute RSS to an NMT category when a complete VMA lies inside
        // an unambiguous reserved range. Never prorate overlapping mappings.
        if !regions.is_empty() {
            add(
                match m.nmt_category.as_deref() {
                    Some("Java Heap") => "mapping_nmt_java_heap_rss_bytes",
                    Some("Thread Stack") => "mapping_nmt_thread_stack_rss_bytes",
                    Some(_) => "mapping_nmt_other_rss_bytes",
                    None => "mapping_nmt_unattributed_rss_bytes",
                },
                m.rss_bytes,
            );
        }
    }
    if regions.is_empty() {
        for k in &COLUMNS[11..15] {
            snapshot.metrics.remove(*k);
        }
    }
    snapshot
}

pub fn compare(current: &mut Snapshot, baseline: &Snapshot) {
    if current.pid != baseline.pid || current.process_start_ticks != baseline.process_start_ticks {
        return;
    }
    current.nmt_baseline_at_ms = (baseline.nmt_status == "ok").then_some(
        baseline
            .nmt_baseline_at_ms
            .unwrap_or(baseline.sampled_at_ms),
    );
    current.mapping_baseline_at_ms = (baseline.smaps_status == "ok").then_some(
        baseline
            .mapping_baseline_at_ms
            .unwrap_or(baseline.sampled_at_ms),
    );
    current.baseline_at_ms = if current.nmt_baseline_at_ms == current.mapping_baseline_at_ms {
        current.nmt_baseline_at_ms
    } else {
        None
    };
    if current.nmt_status == "ok" && baseline.nmt_status == "ok" {
        for (name, value) in &mut current.nmt {
            if let Some(old) = baseline.nmt.get(name) {
                value.reserved_delta_bytes =
                    Some(value.reserved_bytes as i64 - old.reserved_bytes as i64);
                value.committed_delta_bytes =
                    Some(value.committed_bytes as i64 - old.committed_bytes as i64);
            }
        }
    }
    for (source, dest) in [
        ("mapping_rss_bytes", "mapping_rss_delta_bytes"),
        ("mapping_anonymous_bytes", "mapping_anonymous_delta_bytes"),
        ("mapping_file_rss_bytes", "mapping_file_rss_delta_bytes"),
        (
            "mapping_native_heap_rss_bytes",
            "mapping_native_heap_rss_delta_bytes",
        ),
        ("mapping_stack_rss_bytes", "mapping_stack_rss_delta_bytes"),
    ] {
        if let (Some(a), Some(b)) = (current.metrics.get(source), baseline.metrics.get(source)) {
            current.metrics.insert(dest.into(), a - b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SMAPS:&str="1000-3000 rw-p 00000000 00:00 0\nRss: 4 kB\nPss: 4 kB\nAnonymous: 4 kB\nPrivate_Dirty: 4 kB\n4000-6000 rw-p 00000000 00:00 0 [heap]\nRss: 8 kB\nPss: 8 kB\nAnonymous: 8 kB\n7000-9000 r-xp 00000000 00:01 4 /secret/path/libfoo.so\nRss: 4 kB\nPss: 2 kB\nAnonymous: 0 kB\nPENGUIN_SMAPS_END";
    #[test]
    fn mapping_units_nmt_attribution_and_baseline_are_independent() {
        let n="Total: reserved=128KB, committed=64KB\n- Thread (reserved=32KB, committed=16KB)\nVirtual memory map:\n[0x1000 - 0x3000] reserved 8KB for Java Heap from\n[0x4000 - 0x6000] reserved 8KB for Thread Stack from";
        let mut s = parse(n, SMAPS, 100);
        s.pid = 1;
        s.process_start_ticks = 123;
        assert_eq!(s.metrics["mapping_rss_bytes"], 16384.0);
        assert_eq!(s.metrics["mapping_anonymous_bytes"], 12288.0);
        assert_eq!(s.metrics["mapping_nmt_java_heap_rss_bytes"], 4096.0);
        assert_eq!(s.metrics["mapping_nmt_thread_stack_rss_bytes"], 8192.0);
        assert_eq!(s.metrics["mapping_nmt_unattributed_rss_bytes"], 4096.0);
        assert_eq!(s.mappings[2].name, "libfoo.so");
        let mut next = s.clone();
        next.sampled_at_ms = 200;
        next.metrics.insert("mapping_rss_bytes".into(), 20480.0);
        next.nmt.get_mut("thread").unwrap().committed_bytes += 1024;
        compare(&mut next, &s);
        assert_eq!(next.metrics["mapping_rss_delta_bytes"], 4096.0);
        assert_eq!(next.nmt["thread"].committed_delta_bytes, Some(1024));
        let mut restarted = s.clone();
        restarted.process_start_ticks = 124;
        compare(&mut restarted, &s);
        assert!(restarted.baseline_at_ms.is_none());
    }
    #[test]
    fn missing_or_partial_smaps_never_becomes_zero() {
        for text in [
            "",
            "SMAPS_UNAVAILABLE\nPENGUIN_SMAPS_END",
            "1000-2000 rw-p 0 00:00 0\nPENGUIN_SMAPS_END",
        ] {
            let s = parse("Native memory tracking is not enabled", text, 1);
            assert_ne!(s.smaps_status, "ok");
            assert!(s.metrics.is_empty());
            assert_eq!(s.nmt_status, "disabled");
        }
        let s = parse("JCMD_MISSING", SMAPS, 1);
        assert_eq!(s.smaps_status, "ok");
        assert_eq!(s.nmt_status, "client_missing");
        assert!(!s.metrics.contains_key("mapping_nmt_java_heap_rss_bytes"));
    }
    #[test]
    fn overlapping_nmt_ranges_are_not_proportionally_attributed() {
        let s = parse(
            "Virtual memory map:\n[0x1000 - 0x2000] reserved 4KB for Java Heap from",
            SMAPS,
            1,
        );
        assert!(s.mappings[0].nmt_category.is_none());
        assert_eq!(s.metrics["mapping_nmt_unattributed_rss_bytes"], 16384.0);
    }
}
