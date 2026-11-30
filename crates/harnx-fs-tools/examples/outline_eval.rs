//! Reproducible local retrieval measurements, without an LLM/provider request.
//! cargo run -p harnx-fs-tools --example outline_eval -- [--max-depth N] PATH SELECT [PATH SELECT ...]
use anyhow::{bail, Context, Result};
#[path = "outline_eval/measurement.rs"]
mod measurement;

fn main() -> Result<()> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    let max_depth = if args.first().is_some_and(|s| s == "--max-depth") {
        let depth = args
            .get(1)
            .context("--max-depth needs a positive integer")?
            .parse::<usize>()?;
        args.drain(..2);
        Some(depth)
    } else {
        None
    };
    if args.is_empty() || !args.len().is_multiple_of(2) {
        bail!("usage: outline_eval [--max-depth N] PATH SELECT [PATH SELECT ...]");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for pair in args.as_chunks::<2>().0 {
            measurement::measure(&pair[0], &pair[1], max_depth).await?;
        }
        Ok(())
    })
}
