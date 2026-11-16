pub(crate) mod data;
mod diagnostic;
mod view;

use anyhow::Result;
use clap::Args;
use std::sync::{atomic::AtomicBool, Arc};

#[derive(Args)]
pub struct MemoryArgs {
    /// 앱 선택 후 종료할 때까지 시계열 dump 기록
    #[arg(long)]
    pub dump: bool,
}

pub fn run(args: MemoryArgs, cancel: Arc<AtomicBool>) -> Result<()> {
    crate::dump::prepare(args.dump)?;
    view::run(cancel, args.dump)
}
