mod actions;
mod command;
mod deploy;
mod dump;
mod git;
mod health;
mod kube;
mod memory;
mod ui;

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{
    io::IsTerminal,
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
    /// feature/*를 배포 브랜치에 머지하고 빌드·배포를 추적합니다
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

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Environment {
    Sandbox,
    Beta,
}
impl Environment {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Beta => "beta",
        }
    }
    pub fn branch(self) -> String {
        format!("branch_{}", self.name())
    }
    pub fn contexts(self) -> Vec<String> {
        ["hn", "gs"]
            .iter()
            .map(|site| format!("billing-{}-{site}-context", self.name()))
            .collect()
    }
}

#[derive(Args, Clone)]
pub struct DeployArgs {
    #[arg(value_enum)]
    pub environment: Environment,
    /// Git remote 이름
    #[arg(long, default_value = "origin")]
    pub remote: String,
    /// 감시할 workflow 파일 이름 (미지정 시 환경의 docker-image workflow)
    #[arg(long)]
    pub workflow: Option<String>,
    /// Kubernetes context. 여러 번 지정 가능 (기본: 환경별 HN·GS 모두)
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
}

#[derive(Args)]
struct DoctorArgs {
    #[arg(value_enum)]
    environment: Environment,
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
    if let Commands::K8s { command } = cli.command {
        return match command {
            K8sCommands::Memory(args) => memory::run(args, cancel),
            K8sCommands::Health(args) => health::run(args, cancel),
        };
    }
    let (tx, rx) = mpsc::channel();
    let (args, demo) = match cli.command {
        Commands::K8s { .. } | Commands::Dump(_) => unreachable!(),
        Commands::Deploy(args) => (args, false),
        Commands::Doctor(args) => (
            DeployArgs {
                environment: args.environment,
                remote: args.remote,
                workflow: None,
                context: vec![],
                app: vec![],
                argo_namespace: "argocd".into(),
                timeout: 1800,
                poll_interval: 5,
                plain: false,
                dry_run: true,
            },
            false,
        ),
        Commands::Demo => (
            DeployArgs {
                environment: Environment::Sandbox,
                remote: "origin".into(),
                workflow: None,
                context: vec![],
                app: vec![],
                argo_namespace: "argocd".into(),
                timeout: 1800,
                poll_interval: 5,
                plain: false,
                dry_run: false,
            },
            true,
        ),
    };
    let plain = args.plain || !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal();
    let worker_cancel = cancel.clone();
    let worker = std::thread::spawn(move || {
        let result = if demo {
            deploy::demo(&tx, &worker_cancel)
        } else {
            deploy::run(args, &tx, worker_cancel)
        };
        let message = match &result {
            Ok(()) => "완료".to_string(),
            Err(e) => format!("{e:#}"),
        };
        let _ = tx.send(ui::Event::Finished(result.is_ok(), message));
        result.is_ok()
    });
    let display = ui::run(rx, cancel.clone(), plain);
    if display.is_err() {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let success = worker
        .join()
        .map_err(|_| anyhow::anyhow!("작업 스레드가 종료되었습니다"))?;
    display?;
    if !success {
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
