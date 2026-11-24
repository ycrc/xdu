use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::Parser;

use xdu::cli::{InspectFormat, XduInspectArgs};
use xdu::diff::root_from_paths;
use xdu::inspect::{
    Inspection, MarkerFields, RootSource, Status, by_partition, chunks, local_chunks, scan,
};
use xdu::layout::{Manifest, readable_partitions};
use xdu::{IndexLocator, MarkerRead, engine, read_completion_marker, read_completion_marker_s3};

/// 0 for an index the readers accept, 1 for one they refuse or warn is incomplete, 2 when it
/// cannot be inspected at all. clap's usage errors are 2 as well.
fn main() -> ExitCode {
    let args = XduInspectArgs::parse();
    match inspect(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn inspect(args: &XduInspectArgs) -> Result<bool> {
    let Some(ref raw) = args.index else {
        anyhow::bail!("an index is required: pass -i/--index DIR or set XDU_INDEX");
    };

    // No marker gate: the readers refuse an unversioned index and warn on one without a
    // marker, and those are the indexes this tool exists to describe.
    let (index, conn, marker, manifest, manifest_error, unreadable, all) =
        match IndexLocator::parse(raw.as_os_str())? {
            IndexLocator::S3(locator) => {
                let settings = xdu::s3::S3Settings::resolve(&xdu::s3::ProcessEnv)?;
                let conn = engine::open_s3_connection(&settings)?;
                let marker = read_completion_marker_s3(&conn, &locator)?;
                let index = IndexLocator::S3(locator);
                let found = chunks(&conn, &index)?;
                // An S3 index is always flat and carries no manifest.
                (index, conn, marker, None, None, Vec::new(), found)
            }
            IndexLocator::Local(_) => {
                let path = raw.canonicalize().map_err(|e| {
                    anyhow::anyhow!("Index directory not found: {}: {e}", raw.display())
                })?;
                if !path.is_dir() {
                    anyhow::bail!("{} is not a directory", path.display());
                }
                let marker = read_completion_marker(&path);
                let (manifest, manifest_error) = match Manifest::load(&path) {
                    Ok(m) => (m, None),
                    Err(e) => (None, Some(format!("{e:#}"))),
                };
                let readable = readable_partitions(&path, None)?;
                let found = local_chunks(&path, &readable.partitions)?;
                let conn = engine::open_connection()?;
                (
                    IndexLocator::Local(path),
                    conn,
                    marker,
                    manifest,
                    manifest_error,
                    readable.unreadable,
                    found,
                )
            }
        };

    let partitions = by_partition(&all);
    let mut root = manifest
        .as_ref()
        .map(|m| (m.root.clone(), RootSource::Manifest));
    let scan = if args.scan && !all.is_empty() {
        let s = scan(&conn, &index, root.is_none())?;
        if let Some((ref lo, ref hi)) = s.paths {
            let keys: Vec<String> = partitions.iter().map(|p| p.name.clone()).collect();
            root = Some((root_from_paths(lo, hi, &keys), RootSource::Paths));
        }
        Some(s)
    } else {
        None
    };

    let inspection = Inspection {
        index: match index {
            IndexLocator::Local(ref p) => p.display().to_string(),
            IndexLocator::S3(ref l) => l.to_string(),
        },
        status: Status::of(&marker),
        marker: match marker {
            MarkerRead::Body(ref body) => Some(MarkerFields::parse(body)),
            _ => None,
        },
        manifest,
        manifest_error,
        root,
        chunks: all.len() as i64,
        partitions,
        unreadable,
        scan,
        now: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    };
    let text = match args.format {
        InspectFormat::Table => inspection.render_text(args.partitions),
        InspectFormat::Json => inspection.render_json(args.partitions),
    };
    let mut out = io::stdout().lock();
    if let Err(e) = out.write_all(text.as_bytes()).and_then(|_| out.flush())
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e.into());
    }
    Ok(inspection.status.usable())
}
