//! `xdu-report`'s summaries: usage by extension, by owner, by age bucket, and the highest
//! directories whose every file is older than a cutoff.
//!
//! Each is one statement over the reader's source (`parquet_source`, so an S3 index keeps its
//! glob bound) and the `QueryFilters` conditions, which hold no user text but the pattern,
//! quoted as every reader quotes it. A report is a `Table` of typed cells, printed as aligned
//! text, CSV or JSON by the same code, so the three formats cannot disagree about a row.

use anyhow::Result;
use duckdb::{Connection, params_from_iter};

use crate::cli::{OwnerBy, ReportFormat, TimeField};
use crate::{PARENT_DIR_REGEX, format_bytes, format_epoch, group_name, sql_quote, user_name};

/// One cell of a report: what it holds decides how each format prints it.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text(String),
    Count(i64),
    Bytes(i64),
    /// A fraction of the total, 0.0 to 1.0.
    Share(f64),
    /// Epoch seconds, printed as a UTC date.
    Date(i64),
    /// Epoch seconds, printed as a UTC date and time.
    Time(i64),
    /// An integer printed as it is: an id, a year, a number of days.
    Int(i64),
    /// A measurement that need not be whole: a mean, a deviation.
    Number(f64),
    /// No value: an aggregate over no rows.
    Null,
}

/// A finished report: a title for the table format, column names, and rows of cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub title: String,
    pub columns: Vec<&'static str>,
    pub rows: Vec<Vec<Cell>>,
    /// A last line for the table format only (totals, caveats).
    pub footer: Option<String>,
}

impl Table {
    pub fn render(&self, format: ReportFormat) -> String {
        match format {
            ReportFormat::Table => self.render_table(),
            ReportFormat::Csv => self.render_csv(),
            ReportFormat::Json => self.render_json(),
        }
    }

    fn render_table(&self) -> String {
        let text: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| r.iter().map(human).collect())
            .collect();
        let widths: Vec<usize> = (0..self.columns.len())
            .map(|i| {
                text.iter()
                    .map(|r| r[i].chars().count())
                    .chain([self.columns[i].len()])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        // The first column is a name and reads left-aligned; every other is a quantity.
        let line = |cells: Vec<&str>| {
            let mut out = String::new();
            for (i, c) in cells.iter().enumerate() {
                let pad = widths[i] - c.chars().count();
                if i == 0 {
                    out.push_str(c);
                    out.push_str(&" ".repeat(pad));
                } else {
                    out.push_str("  ");
                    out.push_str(&" ".repeat(pad));
                    out.push_str(c);
                }
            }
            out.trim_end().to_string()
        };
        let mut out = format!("{}\n", self.title);
        out.push_str(&line(self.columns.clone()));
        out.push('\n');
        for r in &text {
            out.push_str(&line(r.iter().map(String::as_str).collect()));
            out.push('\n');
        }
        if let Some(ref f) = self.footer {
            out.push_str(f);
            out.push('\n');
        }
        out
    }

    fn render_csv(&self) -> String {
        let mut out = self.columns.join(",");
        out.push('\n');
        for r in &self.rows {
            let cells: Vec<String> = r.iter().map(|c| csv_field(&raw(c))).collect();
            out.push_str(&cells.join(","));
            out.push('\n');
        }
        out
    }

    fn render_json(&self) -> String {
        let rows: Vec<serde_json::Value> = self
            .rows
            .iter()
            .map(|r| {
                let mut obj = serde_json::Map::new();
                for (name, cell) in self.columns.iter().zip(r) {
                    let v = match cell {
                        Cell::Text(s) => serde_json::json!(s),
                        Cell::Count(n)
                        | Cell::Bytes(n)
                        | Cell::Date(n)
                        | Cell::Time(n)
                        | Cell::Int(n) => serde_json::json!(n),
                        Cell::Share(f) | Cell::Number(f) => serde_json::json!(f),
                        Cell::Null => serde_json::Value::Null,
                    };
                    obj.insert(name.to_string(), v);
                }
                serde_json::Value::Object(obj)
            })
            .collect();
        format!("{}\n", serde_json::Value::Array(rows))
    }
}

/// A cell as the table format prints it.
pub fn human(c: &Cell) -> String {
    match c {
        Cell::Text(s) => s.clone(),
        Cell::Count(n) => group_thousands(*n),
        Cell::Bytes(n) => format_bytes((*n).max(0) as u64),
        Cell::Share(f) => format!("{:.1}%", f * 100.0),
        Cell::Date(t) => format_epoch(*t).chars().take(10).collect(),
        Cell::Time(t) => format_epoch(*t),
        Cell::Int(n) => n.to_string(),
        Cell::Number(f) => format!("{f:.2}"),
        Cell::Null => "-".into(),
    }
}

/// A cell as CSV and TSV print it: bytes, epoch seconds and fractions, unformatted.
pub fn raw(c: &Cell) -> String {
    match c {
        Cell::Text(s) => s.clone(),
        Cell::Count(n) | Cell::Bytes(n) | Cell::Date(n) | Cell::Time(n) | Cell::Int(n) => {
            n.to_string()
        }
        Cell::Share(f) => format!("{f:.6}"),
        Cell::Number(f) => f.to_string(),
        Cell::Null => String::new(),
    }
}

/// A CSV field, quoted only when it holds a comma, a quote or a line break.
pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn group_thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// What every report reads: the `FROM` source with its bound values, and the filter
/// conditions, already joined with `AND` (empty for none).
pub struct Scope<'a> {
    pub from: &'a str,
    pub params: &'a [String],
    pub filter: &'a str,
}

impl Scope<'_> {
    fn where_clause(&self) -> String {
        if self.filter.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", self.filter)
        }
    }
}

/// The files and bytes the scope selects, the denominator of every share.
pub fn totals(conn: &Connection, scope: &Scope) -> Result<(i64, i64)> {
    let sql = format!(
        "SELECT count(*), COALESCE(sum(size), 0)::BIGINT FROM {} {}",
        scope.from,
        scope.where_clause()
    );
    Ok(conn.query_row(&sql, params_from_iter(scope.params), |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?)
}

/// Compression suffixes kept with the extension before them, so `reads.fastq.gz` counts as
/// `fastq.gz`: on sequencing data a lone `gz` row would hide what the bytes are.
pub const COMPRESSION_SUFFIXES: &[&str] = &["gz", "bgz", "bz2", "xz", "zst", "lz4", "z"];

/// SQL giving the lowercased candidate extension of the file name in column `name`: a short
/// alphanumeric part kept with a compression suffix after it, else whatever follows the last
/// dot. The name is expected with its leading dots stripped, so `.bashrc` has none.
pub fn raw_extension_sql(name: &str) -> String {
    let comp = COMPRESSION_SUFFIXES.join("|");
    format!(
        "lower(coalesce(\
         nullif(regexp_extract({name}, '\\.([A-Za-z0-9]{{1,12}}\\.(?:{comp}))$', 1, 'i'), ''), \
         nullif(regexp_extract({name}, '\\.([^.]+)$', 1), '')))"
    )
}

/// SQL turning the candidate extension in column `e` into the reported one, or `(none)` when
/// it does not look like an extension: empty, longer than 12 characters, holding anything but
/// letters, digits, `_`, `+` and `-`, or 8 or more hex digits. The last is a hash
/// (`run.0b7ece7c`) rather than a type, and would otherwise list each such file as an
/// extension of its own.
pub fn classified_extension_sql(e: &str) -> String {
    format!(
        "CASE WHEN {e} IS NULL \
              OR NOT regexp_matches({e}, '^[a-z0-9_+-]{{1,12}}(\\.[a-z0-9]{{1,4}})?$') \
              OR regexp_matches({e}, '^[0-9a-f]{{8,}}$') \
         THEN '(none)' ELSE {e} END"
    )
}

fn limit(top: usize) -> String {
    if top == 0 {
        String::new()
    } else {
        format!("LIMIT {top}")
    }
}

fn share(part: i64, total: i64) -> Cell {
    Cell::Share(if total > 0 {
        part as f64 / total as f64
    } else {
        0.0
    })
}

/// Usage by file extension: files, bytes, share of the scope's bytes and mean size, largest
/// first.
pub fn extension_usage(conn: &Connection, scope: &Scope, top: usize) -> Result<Table> {
    let (_, total) = totals(conn, scope)?;
    let sql = format!(
        "SELECT ext, count(*), sum(size)::BIGINT, avg(size)::BIGINT FROM ( \
            SELECT {class} AS ext, size FROM ( \
                SELECT {raw} AS e, size FROM ( \
                    SELECT ltrim(regexp_extract(path, '[^/]+$'), '.') AS name, size \
                    FROM {from} {filter}))) \
         GROUP BY ext ORDER BY 3 DESC, 1 {lim}",
        class = classified_extension_sql("e"),
        raw = raw_extension_sql("name"),
        from = scope.from,
        filter = scope.where_clause(),
        lim = limit(top),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(scope.params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Table {
        title: "Usage by extension".into(),
        columns: vec!["extension", "files", "bytes", "share", "mean"],
        rows: rows
            .into_iter()
            .map(|(e, n, b, m)| {
                vec![
                    Cell::Text(e),
                    Cell::Count(n),
                    Cell::Bytes(b),
                    share(b, total),
                    Cell::Bytes(m),
                ]
            })
            .collect(),
        footer: None,
    })
}

/// Usage per user, group or user and group pair, largest first, with the newest `time` of
/// each. Ids the user database cannot name print as numbers: often an account that has gone.
pub fn owner_usage(
    conn: &Connection,
    scope: &Scope,
    by: OwnerBy,
    time: TimeField,
    top: usize,
) -> Result<Table> {
    let (_, total) = totals(conn, scope)?;
    let (keys, columns): (&str, Vec<&'static str>) = match by {
        OwnerBy::User => ("uid, -1", vec!["user"]),
        OwnerBy::Group => ("-1, gid", vec!["group"]),
        OwnerBy::UserGroup => ("uid, gid", vec!["user", "group"]),
    };
    let sql = format!(
        "SELECT {keys}, count(*), sum(size)::BIGINT, max({t}) FROM {from} {filter} \
         GROUP BY ALL ORDER BY 4 DESC, 1, 2 {lim}",
        t = time.column(),
        from = scope.from,
        filter = scope.where_clause(),
        lim = limit(top),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(scope.params), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let newest = match time {
        TimeField::Atime => "newest atime",
        TimeField::Mtime => "newest mtime",
        TimeField::Ctime => "newest ctime",
    };
    let mut cols = columns.clone();
    cols.extend(["files", "bytes", "share", newest]);
    let title = match by {
        OwnerBy::User => "Usage per user",
        OwnerBy::Group => "Usage per group",
        OwnerBy::UserGroup => "Usage per user and group",
    };
    Ok(Table {
        title: title.into(),
        columns: cols,
        rows: rows
            .into_iter()
            .map(|(uid, gid, n, b, t)| {
                let mut row = Vec::new();
                if by != OwnerBy::Group {
                    row.push(Cell::Text(user_name(uid)));
                }
                if by != OwnerBy::User {
                    row.push(Cell::Text(group_name(gid)));
                }
                row.extend([
                    Cell::Count(n),
                    Cell::Bytes(b),
                    share(b, total),
                    Cell::Date(t),
                ]);
                row
            })
            .collect(),
        footer: None,
    })
}

/// The label of each bucket `edges` makes: `< 30d`, `30-90d`, …, `>= 1095d`.
pub fn bucket_labels(edges: &[u64]) -> Vec<String> {
    let mut labels = vec![format!("< {}d", edges[0])];
    labels.extend(edges.windows(2).map(|w| format!("{}-{}d", w[0], w[1])));
    labels.push(format!(">= {}d", edges[edges.len() - 1]));
    labels
}

/// Usage per age bucket of `time`, measured from `now` (epoch seconds): every bucket, empty
/// ones included, with a cumulative share from the newest. A time after `now` counts as age 0.
pub fn age_usage(
    conn: &Connection,
    scope: &Scope,
    time: TimeField,
    edges: &[u64],
    now: i64,
) -> Result<Table> {
    let (_, total) = totals(conn, scope)?;
    let mut case = String::from("CASE");
    for (i, e) in edges.iter().enumerate() {
        case.push_str(&format!(" WHEN age < {} THEN {i}", e * 86_400));
    }
    case.push_str(&format!(" ELSE {} END", edges.len()));
    let sql = format!(
        "SELECT {case} AS bucket, count(*), sum(size)::BIGINT FROM ( \
            SELECT {now} - {t} AS age, size FROM {from} {filter}) \
         GROUP BY bucket ORDER BY bucket",
        t = time.column(),
        from = scope.from,
        filter = scope.where_clause(),
    );
    let mut counts = vec![(0i64, 0i64); edges.len() + 1];
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(scope.params))?;
    while let Some(r) = rows.next()? {
        let bucket: i64 = r.get(0)?;
        counts[bucket as usize] = (r.get(1)?, r.get(2)?);
    }
    let mut cumulative = 0;
    let header = match time {
        TimeField::Atime => "atime age",
        TimeField::Mtime => "mtime age",
        TimeField::Ctime => "ctime age",
    };
    Ok(Table {
        title: format!("Usage per {} age", time.column()),
        columns: vec![header, "files", "bytes", "share", "cumulative"],
        rows: bucket_labels(edges)
            .into_iter()
            .zip(counts)
            .map(|(label, (n, b))| {
                cumulative += b;
                vec![
                    Cell::Text(label),
                    Cell::Count(n),
                    Cell::Bytes(b),
                    share(b, total),
                    share(cumulative, total),
                ]
            })
            .collect(),
        footer: None,
    })
}

/// The highest directories, down to `max_depth` below the crawl `root`, whose every file has
/// `time` before `cutoff` (epoch seconds), or with `min_share` at least that fraction of their
/// bytes in such files, largest first, each with the user owning most of its bytes, that user's
/// share, and the group of those files.
///
/// Files fold into their own directory first, keyed by owner, so the rollup to ancestors runs
/// over directories rather than files: tens of millions of rows on a billion-file index. A
/// directory is listed when it is cold and no directory above it is, so a cold subtree appears
/// once, at its top. Every file before the cutoff is a property each child inherits from its
/// parent, but a byte share is not: a directory can fall short between a cold parent and a cold
/// child, and testing only the parent would list both and count the child's bytes twice. The
/// index holds files only: a directory with no files below it has no time and is never listed,
/// and without `min_share` one recent file keeps every directory above it from being cold.
#[allow(clippy::too_many_arguments)]
pub fn cold_directories(
    conn: &Connection,
    scope: &Scope,
    root: &str,
    time: TimeField,
    cutoff: i64,
    min_share: Option<f64>,
    max_depth: usize,
    top: usize,
) -> Result<Table> {
    let max_depth = max_depth.max(1);
    // A share is a parsed f64, so its text carries no SQL. A directory of empty files has no
    // share and is never cold by one.
    let cold = match min_share {
        None => format!("newest < {cutoff}"),
        Some(f) => format!("bytes > 0 AND cold >= {f:?} * bytes"),
    };
    // `path` is `<root>/<rel>`; the root is quoted, and only its length reaches the text
    // unquoted.
    let sql = format!(
        "WITH files AS ( \
            SELECT regexp_extract(substr(path, {start}), '{PARENT_DIR_REGEX}', 1) AS dir, \
                   {t} AS t, size, uid, gid \
            FROM {from} WHERE starts_with(path, {root_slash}) {and_filter}), \
         dirs AS ( \
            SELECT string_split(dir, '/') AS parts, uid, gid, max(t) AS newest, \
                   sum(size) AS bytes, \
                   coalesce(sum(size) FILTER (WHERE t < {cutoff}), 0) AS cold, \
                   count(*) AS files \
            FROM files WHERE dir <> '' GROUP BY dir, uid, gid), \
         anc AS ( \
            SELECT array_to_string(parts[1:k], '/') AS d, k AS depth, uid, gid, newest, \
                   bytes, cold, files \
            FROM (SELECT *, unnest(range(1, least(len(parts), {max_depth}) + 1)) AS k \
                  FROM dirs)), \
         owners AS ( \
            SELECT d, depth, uid, gid, max(newest) AS newest, sum(bytes) AS bytes, \
                   sum(cold) AS cold, sum(files) AS files \
            FROM anc GROUP BY d, depth, uid, gid), \
         agg AS ( \
            SELECT d, depth, max(newest) AS newest, sum(bytes)::BIGINT AS bytes, \
                   sum(cold)::BIGINT AS cold, sum(files)::BIGINT AS files, \
                   arg_max({{'uid': uid, 'gid': gid, 'bytes': bytes}}, bytes) AS top \
            FROM owners GROUP BY d, depth), \
         colds AS (SELECT * FROM agg WHERE {cold}), \
         covered AS ( \
            SELECT DISTINCT c.d FROM ( \
                SELECT d, array_to_string(string_split(d, '/')[1:k], '/') AS above \
                FROM (SELECT d, unnest(range(1, depth)) AS k FROM colds)) c \
            JOIN colds a ON a.d = c.above) \
         SELECT a.d, a.files, a.bytes, a.cold, a.newest, a.top.uid, a.top.gid, \
                a.top.bytes::BIGINT \
         FROM colds a ANTI JOIN covered USING (d) \
         ORDER BY a.bytes DESC, a.d {lim}",
        start = root.chars().count() + 2,
        t = time.column(),
        from = scope.from,
        root_slash = sql_quote(&format!("{root}/")),
        and_filter = if scope.filter.is_empty() {
            String::new()
        } else {
            format!("AND {}", scope.filter)
        },
        lim = limit(top),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(scope.params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let listed: i64 = rows.iter().map(|r| r.2).sum();
    let newest = match time {
        TimeField::Atime => "newest atime",
        TimeField::Mtime => "newest mtime",
        TimeField::Ctime => "newest ctime",
    };
    let n = rows.len();
    let date = format_epoch(cutoff).chars().take(10).collect::<String>();
    let mut columns = vec!["directory", "files", "bytes"];
    if min_share.is_some() {
        columns.push("cold share");
    }
    columns.extend([newest, "top owner", "owner share", "group"]);
    Ok(Table {
        title: match min_share {
            None => format!(
                "Highest directories whose every file has {} before {date} (depth <= {max_depth})",
                time.column()
            ),
            Some(f) => format!(
                "Highest directories with at least {f} of their bytes in files with {} before \
                 {date} (depth <= {max_depth})",
                time.column()
            ),
        },
        columns,
        rows: rows
            .into_iter()
            .map(|(d, n, b, c, t, uid, gid, ub)| {
                let mut row = vec![Cell::Text(d), Cell::Count(n), Cell::Bytes(b)];
                if min_share.is_some() {
                    row.push(share(c, b));
                }
                row.extend([
                    Cell::Date(t),
                    Cell::Text(user_name(uid)),
                    share(ub, b),
                    Cell::Text(group_name(gid)),
                ]);
                row
            })
            .collect(),
        footer: Some(format!(
            "{} in the {n} director{} listed",
            format_bytes(listed.max(0) as u64),
            if n == 1 { "y" } else { "ies" }
        )),
    })
}

/// SQL for the directory holding `path`: everything before its last `/`, and `/` for an entry
/// directly below the filesystem root.
fn parent_sql(path: &str) -> String {
    format!("coalesce(nullif(regexp_extract({path}, '{PARENT_DIR_REGEX}', 1), ''), '/')")
}

/// Files any user can read, per top-level directory, largest first: the file grants others
/// read (`o+r`), and every directory from the crawl `root` down to the file's own grants
/// others search (`o+x`), which is what reaching a file by path takes.
///
/// Directory modes come from the summaries (`dirs_from`, bound by `dirs_params`), whose rows
/// cover every directory holding a file and each ancestor up to the root. A directory whose
/// mode was not recorded counts as closed, so the answer never overstates what is open. The
/// walk from the root follows only open directories, so a closed lab directory prunes its
/// whole subtree before any file is read. Directories above the crawl root are not checked,
/// and ACLs are not consulted: the answer is what the permission bits alone grant.
#[allow(clippy::too_many_arguments)]
pub fn open_files(
    conn: &Connection,
    scope: &Scope,
    dirs_from: &str,
    dirs_params: &[String],
    root: &str,
    top: usize,
) -> Result<Table> {
    let start = if root == "/" {
        2
    } else {
        root.chars().count() + 2
    };
    // Bound in text order: the root, the summaries, the root again, then the file source.
    let sql = format!(
        "WITH RECURSIVE d AS ( \
            SELECT path, max(dir_mode) AS mode, \
                   CASE WHEN path = ? THEN NULL ELSE {dir_parent} END AS parent \
            FROM {dirs_from} GROUP BY path), \
         reach(path) AS ( \
            SELECT path FROM d WHERE path = ? AND mode >= 0 AND (mode & 1) <> 0 \
            UNION ALL \
            SELECT d.path FROM d JOIN reach r ON d.parent = r.path \
            WHERE d.mode >= 0 AND (d.mode & 1) <> 0), \
         f AS ( \
            SELECT substr(path, {start}) AS rel, size, \
                   (mode & 4) <> 0 AND {file_parent} IN (SELECT path FROM reach) AS open \
            FROM {from} {filter}) \
         SELECT CASE WHEN position('/' IN rel) = 0 THEN '.' ELSE split_part(rel, '/', 1) END \
                    AS top, \
                count(*) FILTER (WHERE open), \
                coalesce(sum(size) FILTER (WHERE open), 0)::BIGINT, \
                count(*), coalesce(sum(size), 0)::BIGINT \
         FROM f GROUP BY top",
        dir_parent = parent_sql("path"),
        file_parent = parent_sql("path"),
        from = scope.from,
        filter = scope.where_clause(),
    );
    let mut params: Vec<String> = vec![root.to_string()];
    params.extend(dirs_params.iter().cloned());
    params.push(root.to_string());
    params.extend(scope.params.iter().cloned());
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt
        .query_map(params_from_iter(&params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let (open_files, open_bytes, all_files, all_bytes) = rows
        .iter()
        .fold((0i64, 0i64, 0i64, 0i64), |(a, b, c, d), r| {
            (a + r.1, b + r.2, c + r.3, d + r.4)
        });
    rows.retain(|r| r.1 > 0);
    rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    if top > 0 {
        rows.truncate(top);
    }
    Ok(Table {
        title: "Files any user can read: o+r on the file, o+x on every directory down to it".into(),
        columns: vec![
            "directory",
            "files",
            "bytes",
            "share of files",
            "share of bytes",
        ],
        rows: rows
            .into_iter()
            .map(|(d, n, b, all_n, all_b)| {
                vec![
                    Cell::Text(d),
                    Cell::Count(n),
                    Cell::Bytes(b),
                    share(n, all_n),
                    share(b, all_b),
                ]
            })
            .collect(),
        footer: Some(format!(
            "{} of {} files ({:.1}%), {} of {}, readable by any user below {root}",
            group_thousands(open_files),
            group_thousands(all_files),
            if all_files > 0 {
                100.0 * open_files as f64 / all_files as f64
            } else {
                0.0
            },
            format_bytes(open_bytes.max(0) as u64),
            format_bytes(all_bytes.max(0) as u64),
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bucket_labels() {
        assert_eq!(bucket_labels(&[30]), vec!["< 30d", ">= 30d"]);
        assert_eq!(
            bucket_labels(&[30, 90, 365]),
            vec!["< 30d", "30-90d", "90-365d", ">= 365d"]
        );
    }

    #[test]
    fn test_counts_group_thousands() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_000), "1,000");
        assert_eq!(group_thousands(3_665_149), "3,665,149");
        assert_eq!(group_thousands(-12_345), "-12,345");
    }

    #[test]
    fn test_csv_quotes_only_what_needs_it() {
        assert_eq!(csv_field("fastq.gz"), "fastq.gz");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"x\""), "\"say \"\"x\"\"\"");
    }

    #[test]
    fn test_one_table_three_formats() {
        let t = Table {
            title: "T".into(),
            columns: vec!["name", "files", "bytes", "share", "when"],
            rows: vec![
                vec![
                    Cell::Text("a,b".into()),
                    Cell::Count(1234),
                    Cell::Bytes(2048),
                    Cell::Share(0.5),
                    Cell::Date(0),
                ],
                vec![
                    Cell::Text("longer".into()),
                    Cell::Count(1),
                    Cell::Bytes(1),
                    Cell::Share(1.0),
                    Cell::Date(86_400),
                ],
            ],
            footer: Some("done".into()),
        };
        assert_eq!(
            t.render(ReportFormat::Table),
            "T\n\
             name    files     bytes   share        when\n\
             a,b     1,234  2.00 KiB   50.0%  1970-01-01\n\
             longer      1       1 B  100.0%  1970-01-02\n\
             done\n"
        );
        assert_eq!(
            t.render(ReportFormat::Csv),
            "name,files,bytes,share,when\n\"a,b\",1234,2048,0.500000,0\nlonger,1,1,1.000000,86400\n"
        );
        let v: serde_json::Value = serde_json::from_str(&t.render(ReportFormat::Json)).unwrap();
        assert_eq!(v[1]["when"], 86_400);
        assert_eq!(v[0]["share"], 0.5);
    }
}
