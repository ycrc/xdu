use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::Parser;

use xdu::cli::{ReportKind, XduReportArgs};
use xdu::diff::discover_index_root;
use xdu::layout::{Manifest, readable_partitions};
use xdu::report::{Scope, age_usage, cold_directories, extension_usage, owner_usage};
use xdu::{IndexLocator, QueryFilters, open_index, parquet_source, resolve_group, resolve_user};

fn main() -> Result<()> {
    let args = XduReportArgs::parse();
    let common = &args.common;
    let Some(ref index_arg) = common.index else {
        anyhow::bail!("an index is required: pass -i/--index DIR or set XDU_INDEX");
    };

    // The marker gates first, then the note on partitions this user cannot read: a report
    // over a mirrored index covers what its reader may see, and says what it left out.
    let (index, conn) = open_index(index_arg)?;
    if let IndexLocator::Local(ref path) = index {
        xdu::note_unreadable(path, common.partition.as_deref())?;
    }

    let owner_uid = common
        .owner
        .as_deref()
        .map(resolve_user)
        .transpose()
        .map_err(|e| anyhow::anyhow!(e))?;
    let group_gid = common
        .group
        .as_deref()
        .map(resolve_group)
        .transpose()
        .map_err(|e| anyhow::anyhow!(e))?;
    let filters = QueryFilters::new()
        .with_path_pattern(common.pattern.clone(), common.regex)
        .map_err(|e| anyhow::anyhow!(e))?
        .with_min_size(common.min_size.as_deref())
        .map_err(|e| anyhow::anyhow!(e))?
        .with_max_size(common.max_size.as_deref())
        .map_err(|e| anyhow::anyhow!(e))?
        .with_owner_uid(owner_uid)
        .with_group_gid(group_gid);
    let filter = filters.to_where_clause();
    let (from, params) = parquet_source(&index, common.partition.as_deref(), false);
    let scope = Scope {
        from: &from,
        params: &params,
        filter: &filter,
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let table = match args.report {
        ReportKind::Ext => extension_usage(&conn, &scope, common.top)?,
        ReportKind::Owner { by } => owner_usage(&conn, &scope, by, common.time, common.top)?,
        ReportKind::Age { ref buckets } => age_usage(&conn, &scope, common.time, &buckets.0, now)?,
        ReportKind::Cold { days, max_depth } => {
            // Directories are named relative to the crawl root, which only a local index
            // records (its manifest), or yields from its paths.
            let IndexLocator::Local(ref path) = index else {
                anyhow::bail!("xdu-report cold takes a local index");
            };
            let root = match Manifest::load(path)? {
                Some(m) => m.root,
                None => {
                    let partitions = readable_partitions(path, None)?.partitions;
                    discover_index_root(&conn, path, &partitions)?
                }
            };
            let cutoff = now - days as i64 * 86_400;
            cold_directories(
                &conn,
                &scope,
                &root,
                common.time,
                cutoff,
                max_depth,
                common.top,
            )?
        }
    };
    io::stdout()
        .lock()
        .write_all(table.render(common.format).as_bytes())?;
    Ok(())
}
