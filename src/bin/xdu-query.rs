use std::io::{self, BufWriter, ErrorKind};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::Parser;

use xdu::cli::XduQueryArgs;
use xdu::diff::discover_index_root;
use xdu::layout::{Manifest, readable_partitions};
use xdu::query::{Plan, run};
use xdu::{IndexLocator, open_index, parquet_source};

fn main() -> ExitCode {
    let args = XduQueryArgs::parse();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Every argument is parsed and checked before the index is opened, so a typo costs no
    // scan; a usage error exits 2, as clap's own do.
    let plan = match Plan::new(&args, now) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("xdu-query: {e}");
            return ExitCode::from(2);
        }
    };
    match query(&args, &plan) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // A reader that closed the pipe (`| head`) has what it wanted.
            if e.downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == ErrorKind::BrokenPipe)
            {
                return ExitCode::SUCCESS;
            }
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn query(args: &XduQueryArgs, plan: &Plan) -> Result<()> {
    let Some(ref index_arg) = args.index else {
        anyhow::bail!("an index is required: pass -i/--index DIR or set XDU_INDEX");
    };
    let (index, conn) = open_index(index_arg)?;
    if let IndexLocator::Local(ref path) = index {
        xdu::note_unreadable(path, args.partition.as_deref())?;
    }

    // dir(N) counts components below the crawl root, which only a local index records (its
    // manifest), or yields from its paths.
    let root = if plan.needs_root() {
        let IndexLocator::Local(ref path) = index else {
            anyhow::bail!("dir(N) takes a local index");
        };
        Some(match Manifest::load(path)? {
            Some(m) => m.root,
            None => {
                let partitions = readable_partitions(path, None)?.partitions;
                discover_index_root(&conn, path, &partitions)?
            }
        })
    } else {
        None
    };

    let (from, params) = parquet_source(&index, args.partition.as_deref(), plan.needs_filename());
    let stmt = plan.sql(&from, &index, root.as_deref());
    if std::env::var_os("XDU_QUERY_SHOW_SQL").is_some() {
        eprintln!("{}", stmt.sql);
    }
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    run(&conn, &stmt, &params, args.format, &mut out)?;
    Ok(())
}
