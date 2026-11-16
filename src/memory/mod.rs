pub(crate) mod data;
mod diagnostic;
mod view;

use anyhow::Result;
use std::sync::{atomic::AtomicBool, Arc};

pub fn run(cancel: Arc<AtomicBool>) -> Result<()> {
    view::run(cancel)
}
