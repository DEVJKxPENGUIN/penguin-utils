mod data;
mod view;

use anyhow::{bail, Result};
use clap::Args;
use std::sync::{atomic::AtomicBool, Arc};

#[derive(Args, Clone)]
pub struct HealthArgs {
    #[arg(skip)]
    pub cluster_labels: Vec<String>,
    /// 클러스터 선택 후 종료할 때까지 시계열 dump 기록
    #[arg(long)]
    pub dump: bool,
    /// 앱 메모리 working set / limit 경고 비율 (%)
    #[arg(long, default_value_t = 80.0)]
    pub app_memory_warning: f64,
    /// 앱 메모리 working set / limit 위험 비율 (%)
    #[arg(long, default_value_t = 90.0)]
    pub app_memory_critical: f64,
    /// 노드 실제 CPU 사용 / capacity 경고 비율 (%)
    #[arg(long, default_value_t = 80.0)]
    pub node_cpu_warning: f64,
    /// 노드 실제 CPU 사용 / capacity 위험 비율 (%)
    #[arg(long, default_value_t = 90.0)]
    pub node_cpu_critical: f64,
    /// 노드 실제 메모리 사용 / allocatable 경고 비율 (%)
    #[arg(long, default_value_t = 80.0)]
    pub node_memory_warning: f64,
    /// 노드 실제 메모리 사용 / allocatable 위험 비율 (%)
    #[arg(long, default_value_t = 90.0)]
    pub node_memory_critical: f64,
}

impl HealthArgs {
    pub fn validate(&self) -> Result<()> {
        for (name, warning, critical) in [
            (
                "app-memory",
                self.app_memory_warning,
                self.app_memory_critical,
            ),
            ("node-cpu", self.node_cpu_warning, self.node_cpu_critical),
            (
                "node-memory",
                self.node_memory_warning,
                self.node_memory_critical,
            ),
        ] {
            if !warning.is_finite()
                || !critical.is_finite()
                || warning <= 0.0
                || warning >= critical
                || critical > 100.0
            {
                bail!("{name}: 0 < warning < critical <= 100인 유한한 백분율을 지정하세요");
            }
        }
        Ok(())
    }
}

pub fn run(
    mut args: HealthArgs,
    cluster_labels: Vec<String>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    args.cluster_labels = cluster_labels;
    args.validate()?;
    crate::dump::prepare(args.dump)?;
    view::run(args, cancel)
}
