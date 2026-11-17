pub(crate) mod data;
mod debug;
mod diagnostic;
pub(crate) mod native;
mod view;

use anyhow::Result;
use clap::Args;
use std::sync::{atomic::AtomicBool, Arc};

#[derive(Args)]
pub struct MemoryArgs {
    /// 앱 선택 후 종료할 때까지 시계열 dump 기록
    #[arg(long)]
    pub dump: bool,
    /// 임시 JDK 이미지. {major}는 대상 JVM의 major 버전으로 치환
    #[arg(
        long,
        default_value = "repo-secure.kakaocorp.com/docker-proxy-group/azul/zulu-openjdk:{major}-latest"
    )]
    pub debug_image: String,
    /// 앱 컨테이너의 기존 exec 진단만 사용하고 임시 컨테이너는 생성하지 않음
    #[arg(long)]
    pub no_debug_container: bool,
}

pub fn run(args: MemoryArgs, cancel: Arc<AtomicBool>) -> Result<()> {
    crate::dump::prepare(args.dump)?;
    view::run(cancel, args)
}
