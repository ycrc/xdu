use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::Parser;

use xdu::cli::{ReportKind, XduReportArgs};
use xdu::diff::discover_index_root;
use xdu::layout::{Manifest, readable_partitions};
use xdu::report::{Scope, age_usage, cold_directories, extension_usage, open_files, owner_usage};
use xdu::summary::{SUMMARY_FILE, glob_literal, summary_source};
use xdu::{
    IndexLocator, QueryFilters, open_index_marked, parquet_source, resolve_group, resolve_user,
};

fn main() -> Result<()> {
    let args = XduReportArgs::parse();
    let common = &args.common;
    let Some(ref index_arg) = common.index else {
        anyhow::bail!("an index is required: pass -i/--index DIR or set XDU_INDEX");
    };

    // The marker gates first, then the note on partitions this user cannot read: a report
    // over a mirrored index covers what its reader may see, and says what it left out.
    let (index, conn, claims_summaries) = open_index_marked(index_arg)?;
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
        ReportKind::Cold {
            days,
            max_depth,
            min_share,
        } => {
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
                min_share,
                max_depth,
                common.top,
            )?
        }
        ReportKind::Open => {
            // Directory modes live only in the summaries, and only a local index's summaries
            // are listed per readable partition, the scope every other local report has.
            let IndexLocator::Local(ref path) = index else {
                anyhow::bail!("xdu-report open takes a local index");
            };
            let unavailable = || {
                anyhow::anyhow!(
                    "xdu-report open needs directory summaries that record directory modes; \
                     {} has none it can use. Re-index it with this version of xdu (a full \
                     run, not --partition).",
                    path.display()
                )
            };
            if !claims_summaries {
                return Err(unavailable());
            }
            let root = match Manifest::load(path)? {
                Some(m) => m.root,
                None => return Err(unavailable()),
            };
            let partitions = readable_partitions(path, common.partition.as_deref())?.partitions;
            if partitions.is_empty() {
                anyhow::bail!(
                    "{} holds no partition {}",
                    path.display(),
                    common.partition.as_deref().unwrap_or("at all")
                );
            }
            // A path no pattern names exactly is not cured by re-indexing, so it is named.
            if let Some(summary) = partitions
                .iter()
                .map(|key| path.join(key).join(SUMMARY_FILE))
                .find(|p| p.to_str().and_then(glob_literal).is_none())
            {
                anyhow::bail!(
                    "xdu-report open cannot read {}: DuckDB cannot name a path that is not \
                     UTF-8 or holds \\ beside * ? or [; rename or link the index or the \
                     directory",
                    summary.display()
                );
            }
            let dirs = summary_source(path, &partitions, &root).ok_or_else(unavailable)?;
            // A summary written before directory modes were recorded has no such column.
            if !dirs.every_summary_has(&conn, "dir_mode")? {
                return Err(unavailable());
            }
            open_files(
                &conn,
                &scope,
                &dirs.from,
                &dirs.params,
                &dirs.root,
                common.top,
            )?
        }
    };
    io::stdout()
        .lock()
        .write_all(table.render(common.format).as_bytes())?;
    Ok(())
}
