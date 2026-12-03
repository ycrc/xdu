//! `xdu-du`'s statements: totals per top-level directory or per path, from the directory
//! summaries when the index has them for every partition in scope, else from the file rows.
//!
//! Both routes print the same lines. The summary route reads one row per directory instead of
//! every file below it; the file-row statements are the ones `xdu-du` always sent, unchanged,
//! and any summary statement that fails falls back to them.

use anyhow::Result;
use duckdb::{Connection, params_from_iter};

use crate::layout::top_level_key_sql;
use crate::summary::SummarySource;
use crate::{IndexLocator, parquet_source};

pub use crate::summary::Source;

/// One output line: a size and its label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub size: i64,
    pub label: String,
    pub source: Source,
}

/// What the reader reads: the index, an optional `-u` scope, and the summaries, if it may use
/// them.
pub struct DuIndex<'a> {
    pub conn: &'a Connection,
    pub index: &'a IndexLocator,
    pub partition: Option<&'a str>,
    pub summaries: Option<&'a SummarySource>,
}

impl DuIndex<'_> {
    /// One grand total, labelled `.`.
    pub fn total(&self) -> Result<Line> {
        if let Some(s) = self.summaries
            && let Ok(size) = self.summary_total(s)
        {
            return Ok(line(size, ".", Source::Summary));
        }
        let (from, params) = parquet_source(self.index, self.partition, false);
        let sql = format!("SELECT COALESCE(SUM(size), 0)::BIGINT FROM {from}");
        let size = self
            .conn
            .query_row(&sql, params_from_iter(&params), |r| r.get(0))?;
        Ok(line(size, ".", Source::Rows))
    }

    /// Every partition's summary has a row for the crawl root holding that partition's files,
    /// so their sum is the scope's total.
    fn summary_total(&self, s: &SummarySource) -> Result<i64> {
        let sql = format!(
            "SELECT COALESCE(SUM(bytes), 0)::BIGINT FROM {} WHERE path = ?",
            s.from
        );
        let mut params = s.params.clone();
        params.push(s.root.clone());
        Ok(self
            .conn
            .query_row(&sql, params_from_iter(&params), |r| r.get(0))?)
    }

    /// One line per top-level directory, nested partitions folded in, plus `__root__` for the
    /// files lying directly in the crawl root.
    pub fn top_level(&self) -> Result<Vec<Line>> {
        if let Some(s) = self.summaries
            && let Ok(lines) = self.summary_top_level(s)
        {
            return Ok(lines);
        }
        let (from, params) = parquet_source(self.index, self.partition, true);
        let sql = format!(
            "SELECT {} AS partition, COALESCE(SUM(size), 0)::BIGINT AS total_size \
             FROM {from} \
             GROUP BY partition \
             HAVING partition IS NOT NULL AND partition != '' \
             ORDER BY partition",
            top_level_key_sql(self.index)
        );
        self.lines(&sql, &params, Source::Rows)
    }

    /// Each partition's root row, its whole total, grouped under the top-level partition it
    /// is listed under, as the file rows are. The depth is an integer, so it is written into
    /// the text.
    fn summary_top_level(&self, s: &SummarySource) -> Result<Vec<Line>> {
        let sql = format!(
            "SELECT {key} AS partition, COALESCE(SUM(bytes), 0)::BIGINT AS total_size \
             FROM {from} \
             WHERE depth = {d} \
             GROUP BY partition \
             HAVING partition IS NOT NULL AND partition != '' \
             ORDER BY partition",
            key = s.top_level_key_sql(),
            d = s.root_depth,
            from = s.from,
        );
        self.lines(&sql, &s.params, Source::Summary)
    }

    /// The total at or below each stored path, labelled with the path the user gave:
    /// `(shown, stored)` pairs. A path with no summary row, a file or a directory above the
    /// crawl root, is answered from the file rows.
    pub fn paths(&self, paths: &[(String, String)]) -> Result<Vec<Line>> {
        // The prefix is bound, never written into the text: a path may hold a quote, and
        // `LIKE` would read `%` and `_` in it as wildcards.
        let (from, source_params) = parquet_source(self.index, self.partition, false);
        let rows_sql = format!(
            "SELECT COALESCE(SUM(size), 0)::BIGINT FROM {from} \
             WHERE path = ? OR starts_with(path, ?)"
        );
        let mut out = Vec::with_capacity(paths.len());
        for (shown, stored) in paths {
            if let Some(s) = self.summaries
                && let Ok(Some(size)) = self.summary_path(s, stored)
            {
                out.push(line(size, shown, Source::Summary));
                continue;
            }
            let below = if stored == "/" {
                stored.clone()
            } else {
                format!("{stored}/")
            };
            let mut params = source_params.clone();
            params.push(stored.clone());
            params.push(below);
            let size = self
                .conn
                .query_row(&rows_sql, params_from_iter(&params), |r| r.get(0))?;
            out.push(line(size, shown, Source::Rows));
        }
        Ok(out)
    }

    /// A directory's rows, one per partition holding files below it, summed; `None` when it
    /// has none.
    fn summary_path(&self, s: &SummarySource, stored: &str) -> Result<Option<i64>> {
        let sql = format!(
            "SELECT count(*), COALESCE(SUM(bytes), 0)::BIGINT FROM {} WHERE path = ?",
            s.from
        );
        let mut params = s.params.clone();
        params.push(stored.to_string());
        let (rows, size): (i64, i64) =
            self.conn.query_row(&sql, params_from_iter(&params), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        Ok((rows > 0).then_some(size))
    }

    fn lines(&self, sql: &str, params: &[String], source: Source) -> Result<Vec<Line>> {
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt.query(params_from_iter(params))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let label: String = row.get(0)?;
            out.push(line(row.get(1)?, &label, source));
        }
        Ok(out)
    }
}

fn line(size: i64, label: &str, source: Source) -> Line {
    Line {
        size,
        label: label.to_string(),
        source,
    }
}
