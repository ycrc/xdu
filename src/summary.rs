//! Directory summaries: one row of totals per directory of a partition, written beside its
//! chunks as `<partition>/.xdu-dirs` so an unfiltered directory total is a lookup rather than a
//! scan of every file row below it.
//!
//! A row is a partial total. Every partition writes a row for each directory holding one of its
//! files and for each ancestor up to the crawl root, so a directory that spans partitions (the
//! crawl root, `projects` above the nested `projects/big`) has one row in each, and a reader
//! sums a directory's rows with `GROUP BY path`. The same merge absorbs the second row a
//! directory gets if the walk ever returns to it after leaving it.
//!
//! The name does not end in `.parquet`, so no chunk glob (`**/*.parquet`) reads a summary as
//! a chunk; the content is Parquet, which DuckDB reads by content whatever the name.

use std::cmp::Ordering;
use std::sync::Arc;

use anyhow::{Result, bail};
use arrow::array::{Int64Builder, StringBuilder};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

/// A partition's summary, inside its partition directory.
pub const SUMMARY_FILE: &str = ".xdu-dirs";

/// The name a local summary is written under before the rename that publishes it.
pub const SUMMARY_PARTIAL: &str = ".xdu-dirs.partial";

/// Rows per row group. DuckDB prunes a summary by row group, from each group's `path` minimum
/// and maximum, so a group is the unit a one-directory lookup reads.
pub const SUMMARY_ROW_GROUP_ROWS: usize = 32 * 1024;

/// The columns of a summary, in file order. `files` and `bytes` count the partition's files
/// at or below the directory; the times are the newest (and, for atime, also the oldest) of
/// those files; uid and gid are kept as a minimum and a maximum so rows from several
/// partitions merge to "one owner or mixed" exactly.
///
/// `dir_mode` is the directory's own permission bits (`st_mode & 0o7777`), from the crawler's
/// lstat of it, or `DIR_MODE_UNKNOWN` when no stat reached this row: a directory the walk
/// returned to after closing it, or one whose stat failed. Every row of a directory that was
/// stated carries the same value, so readers merge rows with `max(dir_mode)`.
pub fn summary_schema() -> Arc<Schema> {
    let int = |name: &str| Field::new(name, DataType::Int64, false);
    Arc::new(Schema::new(vec![
        Field::new("path", DataType::Utf8, false),
        int("depth"),
        int("files"),
        int("bytes"),
        int("newest_atime"),
        int("newest_mtime"),
        int("newest_ctime"),
        int("oldest_atime"),
        int("min_uid"),
        int("max_uid"),
        int("min_gid"),
        int("max_gid"),
        int("min_mode"),
        int("dir_mode"),
    ]))
}

/// `dir_mode` of a row no stat reached. Below every real mode, so `max` over a directory's rows
/// picks the stated one.
pub const DIR_MODE_UNKNOWN: i64 = -1;

/// The totals of one directory row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Totals {
    pub files: i64,
    pub bytes: i64,
    pub newest_atime: i64,
    pub newest_mtime: i64,
    pub newest_ctime: i64,
    pub oldest_atime: i64,
    pub min_uid: i64,
    pub max_uid: i64,
    pub min_gid: i64,
    pub max_gid: i64,
    pub min_mode: i64,
}

impl Totals {
    /// No files: every minimum at its top and every maximum at its bottom, so the first file
    /// or merge sets them.
    pub const EMPTY: Totals = Totals {
        files: 0,
        bytes: 0,
        newest_atime: i64::MIN,
        newest_mtime: i64::MIN,
        newest_ctime: i64::MIN,
        oldest_atime: i64::MAX,
        min_uid: i64::MAX,
        max_uid: i64::MIN,
        min_gid: i64::MAX,
        max_gid: i64::MIN,
        min_mode: i64::MAX,
    };

    /// Count one file, its values in chunk schema order after the path.
    #[allow(clippy::too_many_arguments)]
    pub fn add_file(
        &mut self,
        size: i64,
        uid: i64,
        gid: i64,
        mode: i64,
        atime: i64,
        mtime: i64,
        ctime: i64,
    ) {
        self.files += 1;
        self.bytes += size;
        self.newest_atime = self.newest_atime.max(atime);
        self.newest_mtime = self.newest_mtime.max(mtime);
        self.newest_ctime = self.newest_ctime.max(ctime);
        self.oldest_atime = self.oldest_atime.min(atime);
        self.min_uid = self.min_uid.min(uid);
        self.max_uid = self.max_uid.max(uid);
        self.min_gid = self.min_gid.min(gid);
        self.max_gid = self.max_gid.max(gid);
        self.min_mode = self.min_mode.min(mode);
    }

    pub fn merge(&mut self, other: &Totals) {
        self.files += other.files;
        self.bytes += other.bytes;
        self.newest_atime = self.newest_atime.max(other.newest_atime);
        self.newest_mtime = self.newest_mtime.max(other.newest_mtime);
        self.newest_ctime = self.newest_ctime.max(other.newest_ctime);
        self.oldest_atime = self.oldest_atime.min(other.oldest_atime);
        self.min_uid = self.min_uid.min(other.min_uid);
        self.max_uid = self.max_uid.max(other.max_uid);
        self.min_gid = self.min_gid.min(other.min_gid);
        self.max_gid = self.max_gid.max(other.max_gid);
        self.min_mode = self.min_mode.min(other.min_mode);
    }
}

/// The directory a stored file path lies in: everything before its last `/`, or `/` for a
/// file directly under the filesystem root. `None` for a path with no `/`.
fn parent_of(path: &str) -> Option<&str> {
    match path.rfind('/')? {
        0 => Some("/"),
        i => Some(&path[..i]),
    }
}

/// Whether `path` is the directory `dir` or lies below it, by component.
fn at_or_below(path: &str, dir: &str) -> bool {
    match path.strip_prefix(dir) {
        Some(rest) => rest.is_empty() || dir.ends_with('/') || rest.starts_with('/'),
        None => false,
    }
}

/// Sibling order: names compared as if each ended in `/`. Every row below `a` then sorts
/// between `a` and its next sibling in byte order, so a subtree is one contiguous range of
/// rows, and a `path = ?` or child-range lookup reads few row groups. (`a-b` sorts before
/// `a`, as `a-b/…` precedes `a/…` in byte order.)
fn sibling_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.iter()
        .chain(std::iter::once(&b'/'))
        .cmp(b.iter().chain(std::iter::once(&b'/')))
}

/// Builds a partition's directory totals as its files arrive.
///
/// The walk is depth first, so the directories open at any moment are one chain from the
/// crawl root down: a stack. A file whose directory leaves the current chain closes the
/// directories it left, and each closed directory's totals fold into its parent, so per-file
/// work is constant amortized and the totals are recursive when the directory closes. A file
/// that arrives after its directory closed reopens it as a second directory entry; readers
/// merge the two rows by path, so arrival order affects size, never correctness.
///
/// Every directory ever opened is kept until `finish`, which orders them for the file. They
/// are held as a name per directory in one shared buffer and the id of its parent, not as
/// full paths, since one partition can hold tens of millions of directories.
pub struct DirRollup {
    root: String,
    root_depth: i64,
    /// Every directory's name, end to end; directory `i`'s is `names[name_ends[i-1]..name_ends[i]]`.
    /// The root's name is empty; its path is `root`.
    names: Vec<u8>,
    name_ends: Vec<u64>,
    parents: Vec<u32>,
    totals: Vec<Totals>,
    /// Each directory's own mode, kept apart from `totals` because totals fold into the
    /// parent when a directory closes and a mode must not.
    modes: Vec<i64>,
    /// The open chain, root first: each directory's id and the length of its path in `cur`.
    open: Vec<(u32, usize)>,
    cur: String,
}

impl DirRollup {
    /// A rollup for the files below `root`, the crawl root as stored in the index.
    pub fn new(root: &str) -> Self {
        let root = match root.trim_end_matches('/') {
            "" => "/".to_string(),
            r => r.to_string(),
        };
        let root_depth = root.split('/').filter(|c| !c.is_empty()).count() as i64;
        DirRollup {
            root_depth,
            names: Vec::new(),
            name_ends: vec![0],
            parents: vec![u32::MAX],
            totals: vec![Totals::EMPTY],
            modes: vec![DIR_MODE_UNKNOWN],
            open: vec![(0, root.len())],
            cur: root.clone(),
            root,
        }
    }

    /// Count one file at `path`, a stored path below the crawl root.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        path: &str,
        size: i64,
        uid: i64,
        gid: i64,
        mode: i64,
        atime: i64,
        mtime: i64,
        ctime: i64,
    ) -> Result<()> {
        let Some(dir) = parent_of(path) else {
            bail!("{path} is not an absolute path");
        };
        let id = self.open_to(dir, path)?;
        self.totals[id].add_file(size, uid, gid, mode, atime, mtime, ctime);
        Ok(())
    }

    /// Record the own mode of the directory at `path`, the crawl root or a directory below it.
    ///
    /// The walk reports a directory before its contents, so the directory is opened here and
    /// its files then land in the same row. A directory that never receives a file keeps a
    /// row with no files, which `finish` drops: the summary describes directories holding
    /// files or above one, whether or not their modes were recorded.
    pub fn note_dir(&mut self, path: &str, mode: i64) -> Result<()> {
        let dir = match path.trim_end_matches('/') {
            "" => "/",
            d => d,
        };
        if !dir.starts_with('/') {
            bail!("{path} is not an absolute path");
        }
        let id = self.open_to(dir, path)?;
        self.modes[id] = mode;
        Ok(())
    }

    /// Close the open directories `dir` is not below, open the ones down to it, and return
    /// its id. `path` names the entry for errors.
    fn open_to(&mut self, dir: &str, path: &str) -> Result<usize> {
        loop {
            let len = self.open.last().expect("the root stays open").1;
            if at_or_below(dir, &self.cur[..len]) {
                break;
            }
            if self.open.len() == 1 {
                bail!("{path} is not below the crawl root {}", self.root);
            }
            self.close_top();
        }
        let len = self.open.last().expect("the root stays open").1;
        let below = dir[len..].to_string();
        for name in below.split('/').filter(|c| !c.is_empty()) {
            self.open_child(name)?;
        }
        Ok(self.open.last().expect("the root stays open").0 as usize)
    }

    fn open_child(&mut self, name: &str) -> Result<()> {
        let parent = self.open.last().expect("the root stays open").0;
        let Ok(id) = u32::try_from(self.parents.len()) else {
            bail!("more than {} directories in one partition", u32::MAX);
        };
        self.names.extend_from_slice(name.as_bytes());
        self.name_ends.push(self.names.len() as u64);
        self.parents.push(parent);
        self.totals.push(Totals::EMPTY);
        self.modes.push(DIR_MODE_UNKNOWN);
        if !self.cur.ends_with('/') {
            self.cur.push('/');
        }
        self.cur.push_str(name);
        self.open.push((id, self.cur.len()));
        Ok(())
    }

    fn close_top(&mut self) {
        let (id, _) = self.open.pop().expect("only called above the root");
        let (parent, len) = *self.open.last().expect("the root stays open");
        let closed = self.totals[id as usize];
        self.totals[parent as usize].merge(&closed);
        self.cur.truncate(len);
    }

    /// Bytes held for the directories seen so far, for measuring a crawl's cost.
    pub fn heap_bytes(&self) -> usize {
        self.names.capacity()
            + self.name_ends.capacity() * size_of::<u64>()
            + self.parents.capacity() * size_of::<u32>()
            + self.totals.capacity() * size_of::<Totals>()
            + self.modes.capacity() * size_of::<i64>()
    }

    /// Close every open directory and order the rows for the file, leaving out directories
    /// with no file at or below them. `None` when no file was added, since a partition without
    /// files has no summary.
    pub fn finish(mut self) -> Option<SummaryRows> {
        while self.open.len() > 1 {
            self.close_top();
        }
        if self.totals[0].files == 0 {
            return None;
        }
        let dirs = DirTree {
            root: self.root,
            root_depth: self.root_depth,
            names: self.names,
            name_ends: self.name_ends,
            parents: self.parents,
            totals: self.totals,
            modes: self.modes,
        };
        let mut order = dirs.preorder(sibling_cmp);
        order.retain(|&id| dirs.totals(id).files > 0);
        Some(SummaryRows { dirs, order })
    }
}

/// Every directory a rollup opened, as a tree of ids with the root at 0.
pub struct DirTree {
    root: String,
    root_depth: i64,
    names: Vec<u8>,
    name_ends: Vec<u64>,
    parents: Vec<u32>,
    totals: Vec<Totals>,
    modes: Vec<i64>,
}

impl DirTree {
    pub fn len(&self) -> usize {
        self.parents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parents.is_empty()
    }

    pub fn name(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.names[self.name_ends[i - 1] as usize..self.name_ends[i] as usize]
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        match self.parents[id as usize] {
            u32::MAX => None,
            p => Some(p),
        }
    }

    pub fn totals(&self, id: u32) -> &Totals {
        &self.totals[id as usize]
    }

    /// The directory's own mode, or `DIR_MODE_UNKNOWN`.
    pub fn dir_mode(&self, id: u32) -> i64 {
        self.modes[id as usize]
    }

    /// A directory's path as stored: the crawl root, then each name below it.
    pub fn path(&self, id: u32) -> String {
        let mut chain = Vec::new();
        let mut at = id;
        while let Some(p) = self.parent(at) {
            chain.push(at);
            at = p;
        }
        let mut path = self.root.clone();
        for &d in chain.iter().rev() {
            if !path.ends_with('/') {
                path.push('/');
            }
            // Names were stored from `&str`, so they are UTF-8.
            path.push_str(std::str::from_utf8(self.name(d)).expect("names are UTF-8"));
        }
        path
    }

    /// Components in `path(id)`.
    pub fn depth(&self, id: u32) -> i64 {
        let mut depth = self.root_depth;
        let mut at = id;
        while let Some(p) = self.parent(at) {
            depth += 1;
            at = p;
        }
        depth
    }

    /// Each directory's children, ids ascending, which is the order the walk opened them.
    pub fn children(&self) -> (Vec<usize>, Vec<u32>) {
        let mut starts = vec![0usize; self.len() + 1];
        for id in 1..self.len() {
            starts[self.parents[id] as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut fill = starts.clone();
        let mut kids = vec![0u32; self.len().saturating_sub(1)];
        for id in 1..self.len() {
            let p = self.parents[id] as usize;
            kids[fill[p]] = id as u32;
            fill[p] += 1;
        }
        (starts, kids)
    }

    /// Every id, each directory before its children, siblings in `cmp` order of their names.
    pub fn preorder(&self, cmp: fn(&[u8], &[u8]) -> Ordering) -> Vec<u32> {
        let (starts, mut kids) = self.children();
        for p in 0..self.len() {
            kids[starts[p]..starts[p + 1]].sort_by(|&a, &b| cmp(self.name(a), self.name(b)));
        }
        let mut order = Vec::with_capacity(self.len());
        let mut stack = vec![0u32];
        while let Some(id) = stack.pop() {
            order.push(id);
            let i = id as usize;
            stack.extend(kids[starts[i]..starts[i + 1]].iter().rev());
        }
        order
    }
}

/// A finished rollup: its directories and the order the file holds them in.
pub struct SummaryRows {
    pub dirs: DirTree,
    pub order: Vec<u32>,
}

impl SummaryRows {
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

/// Encode a summary as a complete Parquet file.
///
/// Statistics are kept whole: the writer's default cuts `path`'s minimum and maximum to 64
/// bytes, and with project's ~150-byte paths a `path = ?` lookup then matched 12.6 of 31 row
/// groups instead of one. Rows go to the writer one row group at a time, so only one group's
/// paths are ever materialized.
pub fn encode_summary(rows: &SummaryRows) -> Result<Vec<u8>> {
    let schema = summary_schema();
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_size(SUMMARY_ROW_GROUP_ROWS)
        .set_statistics_truncate_length(None)
        .build();
    let mut writer = ArrowWriter::try_new(Vec::new(), schema.clone(), Some(props))?;
    for group in rows.order.chunks(SUMMARY_ROW_GROUP_ROWS) {
        let n = group.len();
        let mut path = StringBuilder::with_capacity(n, n * 64);
        let mut cols: Vec<Int64Builder> = (0..13).map(|_| Int64Builder::with_capacity(n)).collect();
        for &id in group {
            let t = rows.dirs.totals(id);
            path.append_value(rows.dirs.path(id));
            let values = [
                rows.dirs.depth(id),
                t.files,
                t.bytes,
                t.newest_atime,
                t.newest_mtime,
                t.newest_ctime,
                t.oldest_atime,
                t.min_uid,
                t.max_uid,
                t.min_gid,
                t.max_gid,
                t.min_mode,
                rows.dirs.dir_mode(id),
            ];
            for (col, v) in cols.iter_mut().zip(values) {
                col.append_value(v);
            }
        }
        let mut arrays: Vec<arrow::array::ArrayRef> = vec![Arc::new(path.finish())];
        arrays.extend(
            cols.iter_mut()
                .map(|c| Arc::new(c.finish()) as arrow::array::ArrayRef),
        );
        writer.write(&RecordBatch::try_new(schema.clone(), arrays)?)?;
    }
    Ok(writer.into_inner()?)
}

/// Which rows answered a reader's statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Summary,
    Rows,
}

/// Where a reader takes summary rows from: the summaries of every partition in its scope, and
/// the crawl root their rows stop at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarySource {
    /// `read_parquet([?, …], hive_partitioning = false, filename = true)`: one bound value per
    /// summary, so no path reaches the statement as text.
    pub from: String,
    pub params: Vec<String>,
    /// The crawl root as stored, without a trailing slash except for `/` itself.
    pub root: String,
    /// Components in `root`.
    pub root_depth: i64,
    /// The `__root__` partition's summary, as the `filename` column names it.
    pub root_partition: String,
    /// The partitions the summaries belong to, as their keys.
    pub partitions: Vec<String>,
}

/// `read_parquet` over `n` bound summary paths.
fn summaries_from(n: usize) -> String {
    let placeholders = vec!["?"; n].join(", ");
    format!("read_parquet([{placeholders}], hive_partitioning = false, filename = true)")
}

impl SummarySource {
    /// SQL giving each summary row's top-level partition, as `layout::top_level_key_sql` gives a
    /// chunk row's: the first component of the summary's path below the index root.
    ///
    /// A top-level listing groups rows by this and not by their path, because `__root__` is
    /// walked to full depth when a top-level directory is not a split point, and its summary
    /// then holds rows for directories the file rows count under `__root__`. Only an offset
    /// reaches the text; `substr` counts characters, so the offset does too.
    pub fn top_level_key_sql(&self) -> String {
        let tail = format!("{}/{SUMMARY_FILE}", crate::ROOT_PARTITION)
            .chars()
            .count();
        let from = self.root_partition.chars().count() - tail + 1;
        format!("split_part(substr(filename, {from}), '/', 1)")
    }

    /// The summaries of `partition` and of the partitions nested below it, the scope
    /// `Relation::index` gives the file rows; `None` when it holds none.
    pub fn scoped(&self, partition: &str) -> Option<SummarySource> {
        let scope = crate::layout::normalize_partition_arg(partition);
        let (partitions, params): (Vec<String>, Vec<String>) = self
            .partitions
            .iter()
            .zip(&self.params)
            .filter(|(key, _)| crate::layout::key_in_subtree(key, &scope))
            .map(|(key, path)| (key.clone(), path.clone()))
            .unzip();
        if partitions.is_empty() {
            return None;
        }
        Some(SummarySource {
            from: summaries_from(params.len()),
            params,
            partitions,
            ..self.clone()
        })
    }

    /// The partition holding the files that lie directly in `dir`: the deepest one whose
    /// directory is `dir` or contains it. `None` above every partition.
    pub fn owning_partition(&self, dir: &str) -> Option<&str> {
        self.partitions
            .iter()
            .filter(|key| {
                let top = if self.root == "/" {
                    format!("/{key}")
                } else {
                    format!("{}/{key}", self.root)
                };
                at_or_below(dir, &top)
            })
            .max_by_key(|key| key.len())
            .map(String::as_str)
    }

    /// Whether every summary holds `column`, read from each file's footer. A probe of the
    /// `read_parquet` relation sees only the first file's schema, so a `--partition` run by a
    /// newer xdu over an older one's summaries passed it or failed with DuckDB's own schema
    /// error, by file order.
    pub fn every_summary_has(&self, conn: &duckdb::Connection, column: &str) -> Result<bool> {
        let sql = format!(
            "SELECT count(DISTINCT file_name) FROM parquet_schema([{}]) WHERE name = ?",
            vec!["?"; self.params.len()].join(", ")
        );
        let mut params: Vec<&str> = self.params.iter().map(String::as_str).collect();
        params.push(column);
        let n: i64 = conn.query_row(&sql, duckdb::params_from_iter(params), |r| r.get(0))?;
        Ok(n as usize == self.params.len())
    }
}

/// `path` as a `read_parquet` pattern naming only itself, or `None` when none can.
///
/// DuckDB expands a path holding `*`, `?` or `[` as a glob, and a one-character class makes each
/// literal again (`b[[]old]` names `b[old]`); `{` is not special to it. Inside a glob a `\`
/// matched nothing under any escape tried on DuckDB 1.4.4, so a path holding one beside a
/// metacharacter has no pattern. Refusing every metacharacter instead sent each reader of an
/// index with one partition named like `b[old]` back to the file rows, and `xdu-report open`
/// to an error.
pub fn glob_literal(path: &str) -> Option<String> {
    if !path.contains(['*', '?', '[']) {
        return Some(path.to_string());
    }
    if path.contains('\\') {
        return None;
    }
    Some(
        path.chars()
            .map(|c| match c {
                '*' | '?' | '[' => format!("[{c}]"),
                c => c.to_string(),
            })
            .collect(),
    )
}

/// The summaries a reader of a local index may answer from, or `None` to read the file rows.
///
/// `partitions` are the partitions the reader can open in its scope (`layout::readable_partitions`),
/// so a partition it cannot open is neither read nor named, exactly as the chunk glob skips it.
/// Every one of them must hold a summary: a partition without one would drop out of every total
/// without a word. Each path is bound as `glob_literal` gives it, and one it cannot name exactly
/// is `None` too.
pub fn summary_source(
    index: &std::path::Path,
    partitions: &[String],
    root: &str,
) -> Option<SummarySource> {
    if partitions.is_empty() {
        return None;
    }
    let mut params = Vec::with_capacity(partitions.len());
    for key in partitions {
        let path = index.join(key).join(SUMMARY_FILE);
        let literal = glob_literal(path.to_str()?)?;
        if !path.is_file() {
            return None;
        }
        params.push(literal);
    }
    let root = match root.trim_end_matches('/') {
        "" => "/".to_string(),
        r => r.to_string(),
    };
    Some(SummarySource {
        from: summaries_from(params.len()),
        params,
        root_depth: root.split('/').filter(|c| !c.is_empty()).count() as i64,
        root,
        root_partition: index
            .join(crate::ROOT_PARTITION)
            .join(SUMMARY_FILE)
            .to_string_lossy()
            .to_string(),
        partitions: partitions.to_vec(),
    })
}

/// `summary_source` for an index under an S3 prefix, scoped by `-u` when `scope` is given.
///
/// Two bound `glob(?)` listings, the chunks and the summaries, decide it: every partition
/// holding a chunk must hold a summary. An S3 index has no manifest, so the crawl root is the
/// shallowest summary row, which every summary holds. Any failure is `None`: the reader then
/// reads the file rows, as it did before summaries existed.
pub fn summary_source_s3(
    conn: &duckdb::Connection,
    index: &crate::S3Locator,
    scope: Option<&str>,
) -> Option<SummarySource> {
    let listed = |glob: String| -> Option<Vec<String>> {
        let mut stmt = conn.prepare("SELECT file FROM glob(?)").ok()?;
        let rows = stmt.query_map([glob], |r| r.get::<_, String>(0)).ok()?;
        rows.collect::<Result<Vec<_>, _>>().ok()
    };
    let base = format!("{index}/");
    let tail = match scope.map(|p| p.trim_matches('/')) {
        Some(p) if !p.is_empty() => format!("{p}/**/"),
        _ => "**/".to_string(),
    };
    let chunks = listed(crate::index_glob_s3(index, scope))?;
    let summaries: std::collections::BTreeSet<String> =
        listed(format!("{base}{tail}{SUMMARY_FILE}"))?
            .into_iter()
            .collect();
    let mut partitions: Vec<String> = chunks
        .iter()
        .filter_map(|url| {
            url.strip_prefix(&base)?
                .rsplit_once('/')
                .map(|(k, _)| k.to_string())
        })
        .collect();
    partitions.sort();
    partitions.dedup();
    if partitions.is_empty() {
        return None;
    }
    let mut params = Vec::with_capacity(partitions.len());
    for key in &partitions {
        let url = format!("{base}{key}/{SUMMARY_FILE}");
        if !summaries.contains(&url) {
            return None;
        }
        params.push(url);
    }
    let from = summaries_from(params.len());
    let root: String = conn
        .query_row(
            &format!("SELECT path FROM {from} ORDER BY depth, path LIMIT 1"),
            duckdb::params_from_iter(&params),
            |r| r.get(0),
        )
        .ok()?;
    Some(SummarySource {
        from,
        params,
        root_depth: root.split('/').filter(|c| !c.is_empty()).count() as i64,
        root,
        root_partition: format!("{base}{}/{SUMMARY_FILE}", crate::ROOT_PARTITION),
        partitions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A deterministic generator, so a failing case reproduces.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[derive(Clone)]
    struct File {
        path: String,
        v: [i64; 7],
    }

    /// Files of a random tree below `root`, in depth-first order: each directory's files, then
    /// each subdirectory in turn.
    fn random_tree(rng: &mut Lcg, root: &str, dirs: usize) -> Vec<File> {
        let names = ["a", "a-b", "b", "data", "x.y", "\u{FFFD}z", "run1", "Z"];
        let mut files = Vec::new();
        let mut budget = dirs;
        fn walk(
            rng: &mut Lcg,
            dir: &str,
            depth: usize,
            budget: &mut usize,
            names: &[&str],
            files: &mut Vec<File>,
        ) {
            for i in 0..rng.below(4) {
                let path = if dir == "/" {
                    format!("/f{i}")
                } else {
                    format!("{dir}/f{i}")
                };
                let v = [
                    rng.below(1000) as i64,
                    rng.below(3) as i64 + 1000,
                    rng.below(2) as i64 + 50,
                    [0o644, 0o600, 0o755][rng.below(3) as usize],
                    rng.below(100) as i64,
                    rng.below(100) as i64,
                    rng.below(100) as i64,
                ];
                files.push(File { path, v });
            }
            if depth == 0 {
                return;
            }
            let mut used = Vec::new();
            for _ in 0..rng.below(4) {
                if *budget == 0 {
                    return;
                }
                let name = names[rng.below(names.len() as u64) as usize];
                if used.contains(&name) {
                    continue;
                }
                used.push(name);
                *budget -= 1;
                let sub = if dir == "/" {
                    format!("/{name}")
                } else {
                    format!("{dir}/{name}")
                };
                walk(rng, &sub, depth - 1, budget, names, files);
            }
        }
        walk(rng, root, 6, &mut budget, &names, &mut files);
        files
    }

    /// Every directory's totals by brute force: each file counted in every ancestor up to the
    /// root.
    fn brute_force(root: &str, files: &[File]) -> HashMap<String, Totals> {
        let mut want: HashMap<String, Totals> = HashMap::new();
        for f in files {
            let mut dir = parent_of(&f.path).unwrap().to_string();
            loop {
                let [s, u, g, m, a, mt, c] = f.v;
                want.entry(dir.clone())
                    .or_insert(Totals::EMPTY)
                    .add_file(s, u, g, m, a, mt, c);
                if dir == root {
                    break;
                }
                dir = parent_of(&dir).unwrap().to_string();
            }
        }
        want
    }

    fn rollup(root: &str, files: &[File]) -> Option<SummaryRows> {
        let mut r = DirRollup::new(root);
        for f in files {
            let [s, u, g, m, a, mt, c] = f.v;
            r.add(&f.path, s, u, g, m, a, mt, c).unwrap();
        }
        r.finish()
    }

    /// The rows merged by path, as a reader's `GROUP BY path` merges them.
    fn merged(rows: &SummaryRows) -> HashMap<String, (i64, Totals)> {
        let mut got: HashMap<String, (i64, Totals)> = HashMap::new();
        for &id in &rows.order {
            let e = got
                .entry(rows.dirs.path(id))
                .or_insert((rows.dirs.depth(id), Totals::EMPTY));
            e.1.merge(rows.dirs.totals(id));
        }
        got
    }

    fn assert_matches(root: &str, files: &[File], rows: &SummaryRows) {
        let want = brute_force(root, files);
        let got = merged(rows);
        assert_eq!(got.len(), want.len(), "directory sets differ");
        for (path, (depth, totals)) in &got {
            assert_eq!(Some(totals), want.get(path), "{path}");
            let components = path.split('/').filter(|c| !c.is_empty()).count() as i64;
            assert_eq!(*depth, components, "{path}");
        }
    }

    #[test]
    fn dir_rollup_matches_brute_force_in_walk_order() {
        let mut rng = Lcg(7);
        for root in ["/data/proj", "/", "/x"] {
            for _ in 0..40 {
                let files = random_tree(&mut rng, root, 60);
                if files.is_empty() {
                    assert!(rollup(root, &files).is_none());
                    continue;
                }
                let rows = rollup(root, &files).unwrap();
                assert_matches(root, &files, &rows);
                // In depth-first order no directory is reopened: one row per directory.
                assert_eq!(rows.len(), brute_force(root, &files).len());
            }
        }
    }

    /// Out of order, a directory can be reopened and get several partial rows; merged by path
    /// they still equal the totals.
    #[test]
    fn dir_rollup_matches_brute_force_in_any_order() {
        let mut rng = Lcg(11);
        for _ in 0..40 {
            let mut files = random_tree(&mut rng, "/r", 60);
            for i in (1..files.len()).rev() {
                files.swap(i, rng.below(i as u64 + 1) as usize);
            }
            if let Some(rows) = rollup("/r", &files) {
                assert_matches("/r", &files, &rows);
            }
        }
    }

    /// A directory holding only subdirectories, the crawl root among them, still gets a row
    /// with everything below it.
    #[test]
    fn dir_rollup_counts_directories_without_files_of_their_own() {
        let files = vec![File {
            path: "/r/a/b/c/f".into(),
            v: [10, 1, 2, 0o644, 5, 6, 7],
        }];
        let rows = rollup("/r/", &files).unwrap();
        let got = merged(&rows);
        assert_eq!(rows.len(), 4);
        for dir in ["/r", "/r/a", "/r/a/b", "/r/a/b/c"] {
            assert_eq!(got[dir].1.files, 1, "{dir}");
            assert_eq!(got[dir].1.bytes, 10, "{dir}");
        }
        assert_eq!(got["/r"].0, 1);
    }

    #[test]
    fn dir_rollup_refuses_a_path_outside_the_root() {
        let mut r = DirRollup::new("/r");
        r.add("/r/a/f", 1, 0, 0, 0, 0, 0, 0).unwrap();
        assert!(r.add("/rx/f", 1, 0, 0, 0, 0, 0, 0).is_err());
        assert!(r.add("f", 1, 0, 0, 0, 0, 0, 0).is_err());
    }

    /// Rows come out with every subtree contiguous, in byte order of the path with `/` appended.
    #[test]
    fn dir_rollup_orders_rows_by_path_with_a_slash_appended() {
        let mut rng = Lcg(3);
        let files = random_tree(&mut rng, "/d", 200);
        let rows = rollup("/d", &files).unwrap();
        let keys: Vec<String> = rows
            .order
            .iter()
            .map(|&id| format!("{}/", rows.dirs.path(id)))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    fn read_back(bytes: Vec<u8>) -> (Vec<RecordBatch>, parquet::file::metadata::ParquetMetaData) {
        use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
        let b = ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::from(bytes)).unwrap();
        let meta = b.metadata().as_ref().clone();
        let batches = b.build().unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        (batches, meta)
    }

    #[test]
    fn summary_source_binds_every_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let index = tmp.path().join("it's");
        for p in ["a", "b/c"] {
            std::fs::create_dir_all(index.join(p)).unwrap();
            std::fs::write(index.join(p).join(SUMMARY_FILE), b"").unwrap();
        }
        let keys = vec!["a".to_string(), "b/c".to_string()];
        let src = summary_source(&index, &keys, "/data/").unwrap();
        assert_eq!(
            src.from,
            "read_parquet([?, ?], hive_partitioning = false, filename = true)"
        );
        assert!(!src.from.contains("it's"));
        assert_eq!(src.params[1], format!("{}/b/c/.xdu-dirs", index.display()));
        assert_eq!((src.root.as_str(), src.root_depth), ("/data", 1));
        assert_eq!(src.owning_partition("/data/b/c/d"), Some("b/c"));
        assert_eq!(src.owning_partition("/data/a"), Some("a"));
        assert_eq!(src.owning_partition("/data/ab"), None);
        assert_eq!(src.owning_partition("/data"), None);
        // A partition without a summary, or none at all, sends the reader to the file rows.
        std::fs::create_dir_all(index.join("d")).unwrap();
        assert!(summary_source(&index, &["a".into(), "d".into()], "/data").is_none());
        assert!(summary_source(&index, &[], "/data").is_none());
        // A path DuckDB would expand as a glob is bound escaped, and one it cannot name is not
        // used.
        let globby = tmp.path().join("i[1]");
        for key in ["a", "b\\x"] {
            std::fs::create_dir_all(globby.join(key)).unwrap();
            std::fs::write(globby.join(key).join(SUMMARY_FILE), b"").unwrap();
        }
        let src = summary_source(&globby, &["a".into()], "/data").unwrap();
        assert!(src.params[0].contains("/i[[]1]/a/"), "{}", src.params[0]);
        assert!(summary_source(&globby, &["b\\x".into()], "/data").is_none());
    }

    #[test]
    fn summary_source_scopes_and_keys_its_partitions() {
        let tmp = tempfile::TempDir::new().unwrap();
        // Multibyte characters in the index path: the key's offset counts characters.
        let index = tmp.path().join("ïndex é");
        let keys: Vec<String> = ["__root__", "p", "p/big/x", "pq"]
            .iter()
            .map(|k| k.to_string())
            .collect();
        for k in &keys {
            std::fs::create_dir_all(index.join(k)).unwrap();
            std::fs::write(index.join(k).join(SUMMARY_FILE), b"").unwrap();
        }
        let src = summary_source(&index, &keys, "/data").unwrap();
        // The top-level key, as a filename column holding each bound path gives it.
        let conn = crate::engine::open_connection().unwrap();
        let sql = format!(
            "SELECT {} FROM (SELECT ? AS filename)",
            src.top_level_key_sql()
        );
        let tops: Vec<String> = src
            .params
            .iter()
            .map(|p| conn.query_row(&sql, [p], |r| r.get(0)).unwrap())
            .collect();
        assert_eq!(tops, ["__root__", "p", "p", "pq"]);
        // A scope keeps its own partition and those nested below it, with their paths.
        let p = src.scoped("p/").unwrap();
        assert_eq!(p.partitions, ["p", "p/big/x"]);
        assert_eq!(p.params, [src.params[1].clone(), src.params[2].clone()]);
        assert_eq!(
            p.from,
            "read_parquet([?, ?], hive_partitioning = false, filename = true)"
        );
        assert_eq!(src.scoped("__root__").unwrap().partitions, ["__root__"]);
        assert!(src.scoped("q").is_none());
    }

    #[test]
    fn encode_summary_round_trips() {
        let mut rng = Lcg(5);
        let files = random_tree(&mut rng, "/d", 200);
        let rows = rollup("/d", &files).unwrap();
        let (batches, _) = read_back(encode_summary(&rows).unwrap());
        assert_eq!(batches[0].schema(), summary_schema());
        let mut got = HashMap::new();
        for b in &batches {
            let path = b
                .column(0)
                .as_any()
                .downcast_ref::<arrow::array::StringArray>()
                .unwrap();
            let int = |c: usize, i: usize| {
                b.column(c)
                    .as_any()
                    .downcast_ref::<arrow::array::Int64Array>()
                    .unwrap()
                    .value(i)
            };
            for i in 0..b.num_rows() {
                let t = Totals {
                    files: int(2, i),
                    bytes: int(3, i),
                    newest_atime: int(4, i),
                    newest_mtime: int(5, i),
                    newest_ctime: int(6, i),
                    oldest_atime: int(7, i),
                    min_uid: int(8, i),
                    max_uid: int(9, i),
                    min_gid: int(10, i),
                    max_gid: int(11, i),
                    min_mode: int(12, i),
                };
                got.insert(path.value(i).to_string(), (int(1, i), t));
            }
        }
        assert_eq!(got, merged(&rows));
    }

    #[test]
    fn glob_literal_wraps_each_metacharacter_and_refuses_a_backslash_beside_one() {
        assert_eq!(
            glob_literal("/i/a/.xdu-dirs").as_deref(),
            Some("/i/a/.xdu-dirs")
        );
        assert_eq!(glob_literal("/i/c{1,2}").as_deref(), Some("/i/c{1,2}"));
        assert_eq!(glob_literal("/i/b\\x").as_deref(), Some("/i/b\\x"));
        assert_eq!(glob_literal("/i/b[old]").as_deref(), Some("/i/b[[]old]"));
        assert_eq!(
            glob_literal("/i[5]/q?*").as_deref(),
            Some("/i[[]5]/q[?][*]")
        );
        assert_eq!(glob_literal("/i/b[\\x"), None);
    }

    /// Directory modes land on their rows; a directory holding no file is left out however it
    /// was recorded; a row no stat reached says so.
    #[test]
    fn dir_rollup_records_directory_modes() {
        let mut r = DirRollup::new("/r");
        r.note_dir("/r", 0o755).unwrap();
        r.note_dir("/r/open", 0o711).unwrap();
        r.add("/r/open/f", 1, 0, 0, 0o644, 0, 0, 0).unwrap();
        r.note_dir("/r/open/empty", 0o700).unwrap();
        r.note_dir("/r/closed", 0o2770).unwrap();
        r.note_dir("/r/closed/sub", 0o755).unwrap();
        r.add("/r/closed/sub/g", 2, 0, 0, 0o644, 0, 0, 0).unwrap();
        // Back into a directory after leaving it: a second row, its mode not restated.
        r.add("/r/open/h", 4, 0, 0, 0o644, 0, 0, 0).unwrap();
        let rows = r.finish().unwrap();

        let (batches, _) = read_back(encode_summary(&rows).unwrap());
        // (path, files, dir_mode)
        let mut got: Vec<(String, i64, i64)> = Vec::new();
        for b in &batches {
            let path = b
                .column(0)
                .as_any()
                .downcast_ref::<arrow::array::StringArray>()
                .unwrap();
            let int = |c: usize, i: usize| {
                b.column(c)
                    .as_any()
                    .downcast_ref::<arrow::array::Int64Array>()
                    .unwrap()
                    .value(i)
            };
            for i in 0..b.num_rows() {
                got.push((path.value(i).to_string(), int(2, i), int(13, i)));
            }
        }
        got.sort();
        assert_eq!(
            got,
            [
                ("/r".to_string(), 3, 0o755),
                ("/r/closed".to_string(), 1, 0o2770),
                ("/r/closed/sub".to_string(), 1, 0o755),
                ("/r/open".to_string(), 1, DIR_MODE_UNKNOWN),
                ("/r/open".to_string(), 1, 0o711),
            ]
        );
        assert!(r_outside_root_is_refused());
    }

    fn r_outside_root_is_refused() -> bool {
        let mut r = DirRollup::new("/r");
        r.note_dir("/elsewhere", 0o755).is_err() && r.note_dir("relative", 0o755).is_err()
    }

    /// Row groups are `SUMMARY_ROW_GROUP_ROWS` rows, and `path` statistics are not truncated.
    #[test]
    fn encode_summary_row_groups_and_whole_statistics() {
        let long = "d".repeat(200);
        let n = SUMMARY_ROW_GROUP_ROWS * 2 + 10;
        let mut r = DirRollup::new("/r");
        for i in 0..n {
            r.add(&format!("/r/{long}{i:08}/f"), 1, 0, 0, 0o644, 0, 0, 0)
                .unwrap();
        }
        let rows = r.finish().unwrap();
        assert_eq!(rows.len(), n + 1);
        let (_, meta) = read_back(encode_summary(&rows).unwrap());
        assert_eq!(meta.num_row_groups(), 3);
        let stats = meta.row_group(1).column(0).statistics().unwrap();
        let max = stats.max_bytes_opt().unwrap();
        assert!(max.len() > 200, "max truncated to {} bytes", max.len());
        assert!(stats.min_bytes_opt().unwrap().len() > 200);
    }
}
