mod actions;
mod command;
mod config;
mod deploy;
mod dump;
mod git;
mod health;
mod kube;
mod memory;
mod ui;

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand};
use std::{
    io::IsTerminal,
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc, Arc},
    time::Duration,
};

#[derive(Parser)]
#[command(
    name = "penguin",
    version,
    about = "개발 유틸리티 · Git → Actions → Argo CD"
)]
struct Cli {
    /// Penguin JSON 설정 파일 (기본: ~/.penguin/settings.json)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 시계열 dump 목록·CSV export·저장소 설정
    Dump(dump::DumpArgs),
    /// Kubernetes 조회 도구
    K8s {
        #[command(subcommand)]
        command: K8sCommands,
    },
    /// 배포 브랜치에 머지·푸시하거나 기존 배포를 추적합니다
    Deploy(DeployArgs),
    /// 원격 변경 없이 인증·workflow·클러스터 매핑을 검사합니다
    Doctor(DoctorArgs),
    /// 실제 Git·네트워크 작업 없이 애니메이션 화면을 미리 봅니다
    Demo,
}

#[derive(Subcommand)]
enum K8sCommands {
    /// 클러스터 → Prometheus → namespace → 앱 메모리 분석 TUI
    Memory(memory::MemoryArgs),
    /// 클러스터 전체 앱 메모리·노드 CPU/메모리 건강성 점검
    Health(health::HealthArgs),
}

#[derive(Args, Clone)]
pub struct DeployArgs {
    #[arg(value_name = "PHASE")]
    pub phase: String,
    /// Git remote 이름
    #[arg(long, default_value = "origin")]
    pub remote: String,
    /// 감시할 workflow 파일 이름 (기본: 설정의 workflow 규칙)
    #[arg(long)]
    pub workflow: Option<String>,
    /// Kubernetes context. 여러 번 지정 가능 (기본: phase 설정)
    #[arg(long)]
    pub context: Vec<String>,
    /// 감시할 앱 이름. 여러 번 지정 가능 (기본: 프로젝트의 모든 workload 앱)
    #[arg(long)]
    pub app: Vec<String>,
    #[arg(long, default_value = "argocd")]
    pub argo_namespace: String,
    /// 빌드 및 배포 각각의 제한 시간(초)
    #[arg(long, default_value_t = 1800, value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: u64,
    /// API 조회 주기(초). 화면 애니메이션 주기와 독립적입니다
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    pub poll_interval: u64,
    /// 전체 화면 대신 일반 텍스트 출력
    #[arg(long)]
    pub plain: bool,
    /// 머지·push 없이 원격 정보와 배포 대상을 점검
    #[arg(long)]
    pub dry_run: bool,
    /// 이미 push한 커밋의 Actions와 Argo CD 상태 조회
    #[arg(long, conflicts_with = "dry_run")]
    pub watch: bool,
    /// 감시할 전체 소스 커밋 SHA
    #[arg(long, requires = "watch", value_parser = git::parse_sha)]
    pub sha: Option<String>,
    /// 감시할 소스 브랜치
    #[arg(long, requires = "watch")]
    pub branch: Option<String>,
    /// rollout에서 확인할 이미지 프로젝트 이름
    #[arg(long, requires = "watch")]
    pub image_project: Option<String>,
}

#[derive(Args)]
struct DoctorArgs {
    #[arg(value_name = "PHASE")]
    phase: String,
    #[arg(long, default_value = "origin")]
    remote: String,
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("__git-credential") {
        if let Err(e) = git::credential() {
            eprintln!("credential: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = run() {
        eprintln!("\npenguin: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = cancel.clone();
    ctrlc::set_handler(move || signal.store(true, std::sync::atomic::Ordering::SeqCst))?;
    if let Commands::Dump(args) = cli.command {
        return dump::run(args, cancel);
    }
    let settings = if matches!(cli.command, Commands::Demo) {
        config::Settings::default()
    } else {
        config::Settings::load(cli.config.as_deref())?
    };
    if let Commands::K8s { command } = cli.command {
        let labels = settings.prometheus.cluster_labels();
        return match command {
            K8sCommands::Memory(args) => memory::run(args, settings.jvm_debug, labels, cancel),
            K8sCommands::Health(args) => health::run(args, labels, cancel),
        };
    }
    let (tx, rx) = mpsc::channel();
    let args = match cli.command {
        Commands::K8s { .. } | Commands::Dump(_) => unreachable!(),
        Commands::Deploy(args) => Some(args),
        Commands::Doctor(args) => Some(DeployArgs {
            phase: args.phase,
            remote: args.remote,
            workflow: None,
            context: vec![],
            app: vec![],
            argo_namespace: "argocd".into(),
            timeout: 1800,
            poll_interval: 5,
            plain: false,
            dry_run: true,
            watch: false,
            sha: None,
            branch: None,
            image_project: None,
        }),
        Commands::Demo => None,
    };
    let plain = args.as_ref().is_some_and(|args| args.plain)
        || !std::io::stdout().is_terminal()
        || !std::io::stdin().is_terminal();
    let watch = args.as_ref().is_some_and(|args| args.watch);
    let worker_cancel = cancel.clone();
    let worker = std::thread::spawn(move || {
        let result = match args {
            Some(args) => deploy::run(args, settings, &tx, worker_cancel),
            None => deploy::demo(&tx, &worker_cancel),
        };
        let message = match &result {
            Ok(()) => "완료".to_string(),
            Err(e) => format!("{e:#}"),
        };
        let _ = tx.send(ui::Event::Finished(result.is_ok(), message));
        result.is_ok()
    });
    let display = ui::run(rx, cancel.clone(), plain, watch);
    if display.is_err() {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let success = worker
        .join()
        .map_err(|_| anyhow::anyhow!("작업 스레드가 종료되었습니다"))?;
    display?;
    if !success {
        if watch {
            bail!("배포 조회가 완료되지 않았습니다. 위 오류를 확인하세요.");
        }
        bail!("작업이 완료되지 않았습니다. 위 오류와 push 단계를 확인하세요.");
    }
    Ok(())
}

pub fn pause(cancel: &AtomicBool, duration: Duration) -> Result<()> {
    let start = std::time::Instant::now();
    while start.elapsed() < duration {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            bail!("취소됨 · 이미 push된 변경은 유지됩니다");
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Ok(())
}
