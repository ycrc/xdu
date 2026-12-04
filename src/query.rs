//! `xdu-query`: filters on every column, grouping, and aggregates, compiled to one DuckDB
//! statement over the reader's source.
//!
//! No user text reaches the SQL as written. `--select`, `--group-by`, `--having` and `--sort`
//! parse into `Expr` trees over a fixed set of columns, keys and aggregates, and the statement
//! is generated from the trees. Filter values parse to integers before they are written; an
//! extension filter is checked against the characters an extension can hold and then quoted;
//! the path pattern is quoted by `QueryFilters`, as in every reader. A raw `--where` is left
//! out on purpose: DuckDB SQL can `COPY ... TO` a file and `read_csv` any file the user can
//! read.

use std::fmt;
use std::io::{self, Write};

use anyhow::Result;
use duckdb::types::ValueRef;
use duckdb::{Connection, params_from_iter};

use crate::cli::{QueryFormat, XduQueryArgs};
use crate::layout::{partition_key_sql, top_level_key_sql};
use crate::report::{Cell, classified_extension_sql, csv_field, human, raw, raw_extension_sql};
use crate::{
    IndexLocator, ModePredicate, PARENT_DIR_REGEX, QueryFilters, group_name, parse_mode_spec,
    parse_size, resolve_group, resolve_user, sql_quote, user_name,
};

/// The eight index columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    Path,
    Size,
    Uid,
    Gid,
    Mode,
    Atime,
    Mtime,
    Ctime,
}

impl Col {
    fn parse(name: &str) -> Option<Col> {
        Some(match name {
            "path" => Col::Path,
            "size" => Col::Size,
            "uid" => Col::Uid,
            "gid" => Col::Gid,
            "mode" => Col::Mode,
            "atime" => Col::Atime,
            "mtime" => Col::Mtime,
            "ctime" => Col::Ctime,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Col::Path => "path",
            Col::Size => "size",
            Col::Uid => "uid",
            Col::Gid => "gid",
            Col::Mode => "mode",
            Col::Atime => "atime",
            Col::Mtime => "mtime",
            Col::Ctime => "ctime",
        }
    }

    fn is_time(self) -> bool {
        matches!(self, Col::Atime | Col::Mtime | Col::Ctime)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Agg {
    Count,
    Sum,
    Min,
    Max,
    Mean,
    Median,
    /// A percentile, 0 to 100.
    P(f64),
    Stddev,
    Distinct,
    Share,
}

/// One expression of the grammar: a column, a key derived per file, or an aggregate.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Col(Col),
    User,
    Group,
    Ext,
    Dir,
    DirN(usize),
    Partition,
    Top,
    Year(Col),
    Month(Col),
    Age(Col),
    AgeBuckets(Col, Vec<u64>),
    SizeClass,
    Oct,
    Agg(Agg, Option<Box<Expr>>),
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Col(c) => write!(f, "{}", c.name()),
            Expr::User => write!(f, "user"),
            Expr::Group => write!(f, "group"),
            Expr::Ext => write!(f, "ext"),
            Expr::Dir => write!(f, "dir"),
            Expr::DirN(n) => write!(f, "dir({n})"),
            Expr::Partition => write!(f, "partition"),
            Expr::Top => write!(f, "top"),
            Expr::Year(c) => write!(f, "year({})", c.name()),
            Expr::Month(c) => write!(f, "month({})", c.name()),
            Expr::Age(c) => write!(f, "age({})", c.name()),
            Expr::AgeBuckets(c, edges) => {
                write!(f, "age({}", c.name())?;
                for e in edges {
                    write!(f, ",{e}")?;
                }
                write!(f, ")")
            }
            Expr::SizeClass => write!(f, "sizeclass"),
            Expr::Oct => write!(f, "oct(mode)"),
            Expr::Agg(agg, arg) => {
                let name = match agg {
                    Agg::Count => "count",
                    Agg::Sum => "sum",
                    Agg::Min => "min",
                    Agg::Max => "max",
                    Agg::Mean => "mean",
                    Agg::Median => "median",
                    Agg::P(_) => "p",
                    Agg::Stddev => "stddev",
                    Agg::Distinct => "distinct",
                    Agg::Share => "share",
                };
                write!(f, "{name}(")?;
                if let Some(a) = arg {
                    write!(f, "{a}")?;
                }
                if let Agg::P(q) = agg {
                    write!(f, ",{q}")?;
                }
                write!(f, ")")
            }
        }
    }
}

/// How a value prints, and so which SQL type it is read as.
#[derive(Clone, Debug, PartialEq)]
enum Render {
    Text,
    Int,
    Count,
    Bytes,
    Time,
    Number,
    Share,
    User,
    Group,
    Octal,
    /// An integer index into these labels, so buckets sort in their own order.
    Labels(Vec<String>),
}

impl Render {
    /// Names and labels read left-aligned in the table format; quantities right-aligned.
    fn left(&self) -> bool {
        matches!(
            self,
            Render::Text | Render::User | Render::Group | Render::Octal | Render::Labels(_)
        )
    }
}

impl Expr {
    pub fn is_agg(&self) -> bool {
        matches!(self, Expr::Agg(..))
    }

    /// True for a per-file value an aggregate can sum, average or compare.
    fn is_numeric(&self) -> bool {
        match self {
            Expr::Col(c) => *c != Col::Path,
            Expr::Age(_) | Expr::Year(_) => true,
            _ => false,
        }
    }

    fn render(&self) -> Render {
        match self {
            Expr::Col(Col::Path) => Render::Text,
            Expr::Col(Col::Size) => Render::Bytes,
            Expr::Col(c) if c.is_time() => Render::Time,
            Expr::Col(_) => Render::Int,
            Expr::User => Render::User,
            Expr::Group => Render::Group,
            Expr::Ext | Expr::Dir | Expr::DirN(_) | Expr::Partition | Expr::Top => Render::Text,
            Expr::Month(_) => Render::Text,
            Expr::Year(_) | Expr::Age(_) => Render::Int,
            Expr::AgeBuckets(_, edges) => Render::Labels(age_labels(edges)),
            Expr::SizeClass => Render::Labels(size_class_labels()),
            Expr::Oct => Render::Octal,
            Expr::Agg(agg, arg) => {
                let inner = arg.as_deref().map(Expr::render);
                match agg {
                    Agg::Count | Agg::Distinct => Render::Count,
                    Agg::Sum => match inner {
                        Some(Render::Bytes) => Render::Bytes,
                        _ => Render::Count,
                    },
                    Agg::Min | Agg::Max => inner.unwrap_or(Render::Int),
                    Agg::Mean | Agg::Median | Agg::P(_) => match inner {
                        Some(Render::Bytes) => Render::Bytes,
                        Some(Render::Time) => Render::Time,
                        _ => Render::Number,
                    },
                    Agg::Stddev => match inner {
                        Some(Render::Bytes) => Render::Bytes,
                        _ => Render::Number,
                    },
                    Agg::Share => Render::Share,
                }
            }
        }
    }

    /// Every expression in this tree, this one first.
    fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        if let Expr::Agg(_, Some(arg)) = self {
            arg.walk(f);
        }
    }
}

/// Labels of the buckets `age(T, D1, D2, ...)` makes.
pub fn age_labels(edges: &[u64]) -> Vec<String> {
    let mut labels = vec![format!("<{}d", edges[0])];
    labels.extend(edges.windows(2).map(|w| format!("{}-{}d", w[0], w[1])));
    labels.push(format!(">={}d", edges[edges.len() - 1]));
    labels
}

/// The lower edges of `sizeclass` buckets 1 to 16: 1K, 4K, ..., 1T. Bucket 0 is under 1K.
fn size_class_edges() -> Vec<i64> {
    (0..16).map(|i| 1024_i64 << (2 * i)).collect()
}

fn short_size(bytes: i64) -> String {
    let units = ["K", "M", "G", "T"];
    let mut v = bytes / 1024;
    for u in units {
        if v < 1024 {
            return format!("{v}{u}");
        }
        v /= 1024;
    }
    format!("{v}P")
}

pub fn size_class_labels() -> Vec<String> {
    let edges = size_class_edges();
    let mut labels = vec![format!("<{}", short_size(edges[0]))];
    labels.extend(
        edges
            .windows(2)
            .map(|w| format!("{}-{}", short_size(w[0]), short_size(w[1]))),
    );
    labels.push(format!(">={}", short_size(edges[edges.len() - 1])));
    labels
}

/// Split at commas, and at whitespace when `whitespace`, outside parentheses.
fn split_top(s: &str, whitespace: bool) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err(format!("unbalanced ')' in '{s}'"));
                }
                cur.push(ch);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            c if whitespace && depth == 0 && c.is_whitespace() => {
                parts.push(std::mem::take(&mut cur))
            }
            c if c.is_whitespace() => {}
            c => cur.push(c),
        }
    }
    if depth != 0 {
        return Err(format!("unbalanced '(' in '{s}'"));
    }
    parts.push(cur);
    Ok(parts.into_iter().filter(|p| !p.is_empty()).collect())
}

/// A list of expressions, separated by commas or spaces.
pub fn parse_list(s: &str) -> Result<Vec<Expr>, String> {
    let items = split_top(s, true)?;
    if items.is_empty() {
        return Err("an empty expression list".into());
    }
    items.iter().map(|i| parse_expr(i)).collect()
}

fn time_col(arg: &str, func: &str) -> Result<Col, String> {
    match Col::parse(arg) {
        Some(c) if c.is_time() => Ok(c),
        _ => Err(format!("{func}() takes atime, mtime or ctime, not '{arg}'")),
    }
}

/// One expression, e.g. `size`, `dir(2)`, `p(size,90)`.
pub fn parse_expr(s: &str) -> Result<Expr, String> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = s.to_lowercase();
    let Some(open) = lower.find('(') else {
        if let Some(c) = Col::parse(&lower) {
            return Ok(Expr::Col(c));
        }
        return match lower.as_str() {
            "user" | "owner" => Ok(Expr::User),
            "group" => Ok(Expr::Group),
            "ext" => Ok(Expr::Ext),
            "dir" => Ok(Expr::Dir),
            "partition" => Ok(Expr::Partition),
            "top" => Ok(Expr::Top),
            "sizeclass" => Ok(Expr::SizeClass),
            "count" => Err("write count() for the number of files".into()),
            _ => Err(format!("unknown column or key '{s}'")),
        };
    };
    if lower.matches('(').count() != lower.matches(')').count() {
        return Err(format!("unbalanced parentheses in '{s}'"));
    }
    if !lower.ends_with(')') {
        return Err(format!("'{s}' has text after its closing parenthesis"));
    }
    let name = &lower[..open];
    let args = split_top(&lower[open + 1..lower.len() - 1], false)?;
    let one = |func: &str| -> Result<Expr, String> {
        if args.len() != 1 {
            return Err(format!("{func}() takes one argument"));
        }
        parse_expr(&args[0])
    };
    let agg = |agg: Agg, func: &str| -> Result<Expr, String> {
        let arg = one(func)?;
        if arg.is_agg() {
            return Err(format!("'{s}' nests one aggregate in another"));
        }
        if agg != Agg::Distinct && !arg.is_numeric() {
            return Err(format!(
                "{func}() takes a number (size, uid, gid, mode, a time, age(T) or year(T)), \
                 not '{arg}'"
            ));
        }
        Ok(Expr::Agg(agg, Some(Box::new(arg))))
    };
    match name {
        "count" => {
            if !args.is_empty() {
                return Err("count() takes no argument".into());
            }
            Ok(Expr::Agg(Agg::Count, None))
        }
        "sum" => agg(Agg::Sum, name),
        "min" => agg(Agg::Min, name),
        "max" => agg(Agg::Max, name),
        "mean" | "avg" => agg(Agg::Mean, name),
        "median" => agg(Agg::Median, name),
        "stddev" => agg(Agg::Stddev, name),
        "distinct" => agg(Agg::Distinct, name),
        "share" => agg(Agg::Share, name),
        "p" => {
            if args.len() != 2 {
                return Err("p() takes a column and a percentile, e.g. p(size,90)".into());
            }
            let q: f64 = args[1]
                .parse()
                .ok()
                .filter(|q| (0.0..=100.0).contains(q))
                .ok_or_else(|| format!("p(): '{}' is not a percentile 0-100", args[1]))?;
            let arg = parse_expr(&args[0])?;
            if !arg.is_numeric() {
                return Err(format!("p() takes a number, not '{arg}'"));
            }
            Ok(Expr::Agg(Agg::P(q), Some(Box::new(arg))))
        }
        "year" => Ok(Expr::Year(time_col(&one(name)?.to_string(), name)?)),
        "month" => Ok(Expr::Month(time_col(&one(name)?.to_string(), name)?)),
        "age" => {
            let Some(first) = args.first() else {
                return Err("age() takes a time column, e.g. age(mtime)".into());
            };
            let c = time_col(first, name)?;
            if args.len() == 1 {
                return Ok(Expr::Age(c));
            }
            let edges = args[1..]
                .iter()
                .map(|e| {
                    e.parse::<u64>()
                        .map_err(|_| format!("age(): '{e}' is not a number of days"))
                })
                .collect::<Result<Vec<u64>, String>>()?;
            if edges[0] == 0 || edges.windows(2).any(|w| w[0] >= w[1]) {
                return Err("age() bucket edges must be positive and ascending".into());
            }
            Ok(Expr::AgeBuckets(c, edges))
        }
        "dir" => {
            let n = args
                .first()
                .filter(|_| args.len() == 1)
                .and_then(|a| a.parse::<usize>().ok())
                .filter(|n| *n >= 1)
                .ok_or("dir() takes a depth of 1 or more, e.g. dir(2)")?;
            Ok(Expr::DirN(n))
        }
        "oct" => match one(name)? {
            Expr::Col(Col::Mode) => Ok(Expr::Oct),
            other => Err(format!("oct() takes mode, not '{other}'")),
        },
        _ => Err(format!("unknown function '{name}()'")),
    }
}

// ---- Filter values ----------------------------------------------------------------------

fn split_not(raw: &str) -> (bool, &str) {
    match raw.trim().strip_prefix("not:") {
        Some(rest) => (true, rest.trim()),
        None => (false, raw.trim()),
    }
}

fn wrap(negate: bool, cond: String) -> String {
    if negate {
        format!("NOT ({cond})")
    } else {
        format!("({cond})")
    }
}

/// A numeric filter on `col`: `OP:V`, `A..B`, or `V[,V...]`; `lit` turns one value into a
/// SQL number.
fn numeric_filter(
    col: &str,
    raw: &str,
    lit: &dyn Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    let (negate, body) = split_not(raw);
    if body.is_empty() {
        return Err("an empty filter".into());
    }
    let list = |values: &str, op: &str| -> Result<String, String> {
        let vals = values
            .split(',')
            .map(|v| lit(v.trim()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(if vals.len() == 1 {
            format!("{col} {} {}", if op == "IN" { "=" } else { "<>" }, vals[0])
        } else {
            format!("{col} {op} ({})", vals.join(", "))
        })
    };
    let cond = if let Some((lo, hi)) = body.split_once("..") {
        let (lo, hi) = (lo.trim(), hi.trim());
        if lo.is_empty() && hi.is_empty() {
            return Err("a range needs at least one end, e.g. 1G.. or ..4K".into());
        }
        let mut parts = Vec::new();
        if !lo.is_empty() {
            parts.push(format!("{col} >= {}", lit(lo)?));
        }
        if !hi.is_empty() {
            parts.push(format!("{col} < {}", lit(hi)?));
        }
        parts.join(" AND ")
    } else if let Some((op, v)) = body.split_once(':') {
        let sym = match op {
            "eq" => return Ok(wrap(negate, list(v, "IN")?)),
            "ne" => return Ok(wrap(negate, list(v, "NOT IN")?)),
            "gt" => ">",
            "ge" => ">=",
            "lt" => "<",
            "le" => "<=",
            _ => {
                return Err(format!(
                    "unknown operator '{op}:' (use eq, ne, gt, ge, lt or le)"
                ));
            }
        };
        format!("{col} {sym} {}", lit(v.trim())?)
    } else {
        list(body, "IN")?
    };
    Ok(wrap(negate, cond))
}

/// An age: a number with `h`, `d`, `w` or `y` (365 days), bare meaning days, in seconds.
pub fn parse_age(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&s[..i], c.to_ascii_lowercase()),
        _ => (s, 'd'),
    };
    let secs = match unit {
        'h' => 3_600.0,
        'd' => 86_400.0,
        'w' => 7.0 * 86_400.0,
        'y' => 365.0 * 86_400.0,
        _ => return Err(format!("'{s}': an age takes h, d, w or y")),
    };
    let n: f64 = num
        .parse()
        .ok()
        .filter(|n: &f64| *n >= 0.0 && n.is_finite())
        .ok_or_else(|| format!("'{s}' is not an age, e.g. 30d or 2y"))?;
    Ok((n * secs) as i64)
}

/// Days from 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM` or `YYYY-MM-DDTHH:MM:SS`, in UTC as every xdu tool prints
/// times, to epoch seconds.
pub fn parse_date(s: &str) -> Result<i64, String> {
    let bad = || format!("'{s}' is not a date, e.g. 2024-01-31 or 2024-01-31T12:00");
    let (date, time) = match s.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let dp: Vec<&str> = date.split('-').collect();
    if dp.len() != 3 || dp[0].len() != 4 {
        return Err(bad());
    }
    let num = |p: &str| p.parse::<i64>().map_err(|_| bad());
    let (y, m, d) = (num(dp[0])?, num(dp[1])?, num(dp[2])?);
    let month_days = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max_day = if m == 2 && leap {
        29
    } else {
        *month_days.get((m - 1).max(0) as usize).unwrap_or(&0)
    };
    if !(1..=12).contains(&m) || d < 1 || d > max_day {
        return Err(bad());
    }
    let mut secs = days_from_civil(y, m, d) * 86_400;
    if let Some(t) = time {
        let tp: Vec<&str> = t.split(':').collect();
        if !(2..=3).contains(&tp.len()) {
            return Err(bad());
        }
        let (h, mi) = (num(tp[0])?, num(tp[1])?);
        let sec = if tp.len() == 3 { num(tp[2])? } else { 0 };
        if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..60).contains(&sec) {
            return Err(bad());
        }
        secs += h * 3_600 + mi * 60 + sec;
    }
    Ok(secs)
}

/// A time filter on `col`: `older:AGE`, `newer:AGE`, `before:DATE`, `after:DATE`, or
/// `DATE..DATE`. `gt` and `lt` are refused: on a time they read both ways.
fn time_filter(col: &str, raw: &str, now: i64) -> Result<String, String> {
    let (negate, body) = split_not(raw);
    let word = body.split_once(':').filter(|(w, _)| {
        matches!(
            *w,
            "older" | "newer" | "before" | "after" | "eq" | "ne" | "gt" | "ge" | "lt" | "le"
        )
    });
    let cond = match word {
        Some(("older", v)) => format!("{col} < {}", now - parse_age(v)?),
        Some(("newer", v)) => format!("{col} >= {}", now - parse_age(v)?),
        Some(("before", v)) => format!("{col} < {}", parse_date(v.trim())?),
        Some(("after", v)) => format!("{col} >= {}", parse_date(v.trim())?),
        Some((op, _)) => {
            return Err(format!(
                "'{op}:' is ambiguous on a time; use older:AGE, newer:AGE, before:DATE or \
                 after:DATE"
            ));
        }
        None => match body.split_once("..") {
            Some((lo, hi)) if !(lo.trim().is_empty() && hi.trim().is_empty()) => {
                let mut parts = Vec::new();
                if !lo.trim().is_empty() {
                    parts.push(format!("{col} >= {}", parse_date(lo.trim())?));
                }
                if !hi.trim().is_empty() {
                    parts.push(format!("{col} < {}", parse_date(hi.trim())?));
                }
                parts.join(" AND ")
            }
            _ => {
                return Err(format!(
                    "'{body}': a time filter is older:AGE, newer:AGE, before:DATE, after:DATE \
                     or DATE..DATE"
                ));
            }
        },
    };
    Ok(wrap(negate, cond))
}

fn mode_filter(raw: &str) -> Result<String, String> {
    let (negate, body) = split_not(raw);
    let cond = match parse_mode_spec(body)? {
        ModePredicate::Exact(bits) => format!("mode = {bits}"),
        ModePredicate::Any(bits) => format!("(mode & {bits}) != 0"),
        ModePredicate::All(bits) => format!("(mode & {bits}) = {bits}"),
    };
    Ok(wrap(negate, cond))
}

fn ext_filter(raw: &str) -> Result<String, String> {
    let (negate, body) = split_not(raw);
    let vals = body
        .split(',')
        .map(|v| {
            let v = v.trim().trim_start_matches('.').to_lowercase();
            let ok = v == "(none)"
                || (!v.is_empty()
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)));
            if ok {
                Ok(sql_quote(&v))
            } else {
                Err(format!("'{v}' is not an extension"))
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(wrap(negate, format!("__ext IN ({})", vals.join(", "))))
}

/// Stands in for an aggregate in a `--having` condition until its SQL is known.
const HAVING_SLOT: &str = "__having_expr__";

fn number_lit(v: &str) -> Result<String, String> {
    v.parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map(|f| f.to_string())
        .ok_or_else(|| format!("'{v}' is not a number"))
}

// ---- The plan ---------------------------------------------------------------------------

/// A parsed, validated query, ready to become SQL once the source is known.
#[derive(Debug)]
pub struct Plan {
    conds: Vec<String>,
    ext_conds: Vec<String>,
    keys: Vec<Expr>,
    select: Vec<Expr>,
    /// Aggregate and its condition, with `HAVING_SLOT` for the aggregate.
    having: Vec<(Expr, String)>,
    sort: Vec<(Expr, bool)>,
    limit: Option<usize>,
    total: bool,
    approx: bool,
    now: i64,
}

impl Plan {
    /// Parse and check every query argument; nothing here reads the index.
    pub fn new(args: &XduQueryArgs, now: i64) -> Result<Plan, String> {
        let flag = |name: &str, r: Result<String, String>| r.map_err(|e| format!("--{name}: {e}"));
        let mut conds = QueryFilters::new()
            .with_path_pattern(args.pattern.clone(), args.regex)?
            .to_conditions();
        for v in &args.size {
            conds.push(flag(
                "size",
                numeric_filter("size", v, &|s| parse_size(s).map(|n| n.to_string())),
            )?);
        }
        for v in &args.uid {
            conds.push(flag(
                "uid",
                numeric_filter("uid", v, &|s| resolve_user(s).map(|n| n.to_string())),
            )?);
        }
        for v in &args.gid {
            conds.push(flag(
                "gid",
                numeric_filter("gid", v, &|s| resolve_group(s).map(|n| n.to_string())),
            )?);
        }
        for v in &args.mode {
            conds.push(flag("mode", mode_filter(v))?);
        }
        for (name, vals) in [
            ("atime", &args.atime),
            ("mtime", &args.mtime),
            ("ctime", &args.ctime),
        ] {
            for v in vals {
                conds.push(flag(name, time_filter(name, v, now))?);
            }
        }
        let ext_conds = args
            .ext
            .iter()
            .map(|v| flag("ext", ext_filter(v)))
            .collect::<Result<Vec<_>, _>>()?;

        let keys = match args.group_by {
            Some(ref g) => parse_list(g).map_err(|e| format!("--group-by: {e}"))?,
            None => Vec::new(),
        };
        if let Some(k) = keys.iter().find(|k| k.is_agg()) {
            return Err(format!("--group-by: '{k}' is an aggregate, not a key"));
        }
        let select = match args.select {
            Some(ref s) => parse_list(s).map_err(|e| format!("--select: {e}"))?,
            None if keys.is_empty() => vec![Expr::Col(Col::Path)],
            None => {
                let mut s = keys.clone();
                s.push(Expr::Agg(Agg::Count, None));
                s.push(Expr::Agg(Agg::Sum, Some(Box::new(Expr::Col(Col::Size)))));
                s
            }
        };
        let grouped = !keys.is_empty() || select.iter().any(Expr::is_agg);
        if grouped && let Some(e) = select.iter().find(|e| !e.is_agg() && !keys.contains(e)) {
            return Err(format!(
                "--select: '{e}' is neither a --group-by key nor an aggregate"
            ));
        }

        let mut having = Vec::new();
        for h in &args.having {
            if !grouped {
                return Err("--having needs --group-by or an aggregate in --select".into());
            }
            let parts = split_top(h, true).map_err(|e| format!("--having: {e}"))?;
            let [expr, filter] = parts.as_slice() else {
                return Err(format!(
                    "--having: write 'EXPR FILTER', e.g. 'sum(size) ge:1T', not '{h}'"
                ));
            };
            let e = parse_expr(expr).map_err(|e| format!("--having: {e}"))?;
            let cond = match (&e, e.render()) {
                (e2, _) if !e2.is_agg() => Err(format!(
                    "'{e2}' is not an aggregate; filter files with a filter flag instead"
                )),
                (Expr::Agg(Agg::Share, _), _) => {
                    Err("share() cannot be compared; compare sum() instead".into())
                }
                (_, Render::Bytes) => numeric_filter(HAVING_SLOT, filter, &|s| {
                    parse_size(s).map(|n| n.to_string())
                }),
                (_, Render::Time) => time_filter(HAVING_SLOT, filter, now),
                _ => numeric_filter(HAVING_SLOT, filter, &number_lit),
            }
            .map_err(|err| format!("--having: {err}"))?;
            having.push((e, cond));
        }

        let sort = match args.sort {
            Some(ref s) => split_top(s, true)
                .map_err(|e| format!("--sort: {e}"))?
                .iter()
                .map(|item| {
                    let (desc, body) = match item.strip_prefix('-') {
                        Some(rest) => (true, rest),
                        None => (false, item.strip_prefix('+').unwrap_or(item)),
                    };
                    let e = parse_expr(body).map_err(|e| format!("--sort: {e}"))?;
                    if grouped && !e.is_agg() && !keys.contains(&e) {
                        return Err(format!(
                            "--sort: '{e}' is neither a --group-by key nor an aggregate"
                        ));
                    }
                    if !grouped && e.is_agg() {
                        return Err(format!(
                            "--sort: '{e}' is an aggregate, and nothing is grouped"
                        ));
                    }
                    Ok((e, desc))
                })
                .collect::<Result<Vec<_>, String>>()?,
            None => Vec::new(),
        };
        if args.total && keys.is_empty() {
            return Err("--total needs --group-by".into());
        }
        Ok(Plan {
            conds,
            ext_conds,
            keys,
            select,
            having,
            sort,
            limit: args.limit,
            total: args.total,
            approx: args.approx,
            now,
        })
    }

    fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.keys
            .iter()
            .chain(&self.select)
            .chain(self.having.iter().map(|(e, _)| e))
            .chain(self.sort.iter().map(|(e, _)| e))
    }

    fn uses(&self, pred: impl Fn(&Expr) -> bool) -> bool {
        let mut found = false;
        for e in self.exprs() {
            e.walk(&mut |x| found |= pred(x));
        }
        found
    }

    /// True when a `dir(N)` needs the crawl root, which only a local index records.
    pub fn needs_root(&self) -> bool {
        self.uses(|e| matches!(e, Expr::DirN(_)))
    }

    /// True when the source must carry `filename`, for `partition` and `top`.
    pub fn needs_filename(&self) -> bool {
        self.uses(|e| matches!(e, Expr::Partition | Expr::Top))
    }

    fn needs_ext(&self) -> bool {
        !self.ext_conds.is_empty() || self.uses(|e| matches!(e, Expr::Ext))
    }

    fn grouped(&self) -> bool {
        !self.keys.is_empty() || self.select.iter().any(Expr::is_agg)
    }

    /// The statement and the columns it returns. `from` is `parquet_source`'s, with
    /// `filename` when `needs_filename`; `root` is the crawl root when `needs_root`.
    pub fn sql(&self, from: &str, index: &IndexLocator, root: Option<&str>) -> Statement {
        let sg = Gen {
            index,
            root_start: root.map(|r| r.chars().count() + 2),
            now: self.now,
            approx: self.approx,
        };
        let mut files = format!("SELECT * FROM {from}");
        if !self.conds.is_empty() {
            files.push_str(&format!(" WHERE {}", self.conds.join(" AND ")));
        }
        if self.needs_ext() {
            files = format!(
                "SELECT *, {class} AS __ext FROM (SELECT *, {raw} AS __e FROM (\
                 SELECT *, ltrim(regexp_extract(path, '[^/]+$'), '.') AS __name FROM ({files})))",
                class = classified_extension_sql("__e"),
                raw = raw_extension_sql("__name"),
            );
            if !self.ext_conds.is_empty() {
                files.push_str(&format!(" WHERE {}", self.ext_conds.join(" AND ")));
            }
        }
        if let Some(start) = sg.root_start {
            files = format!(
                "SELECT *, regexp_extract(substr(path, {start}), '{PARENT_DIR_REGEX}', 1) AS __rdir \
                 FROM ({files})"
            );
        }
        let columns: Vec<OutCol> = self
            .select
            .iter()
            .map(|e| OutCol {
                header: e.to_string(),
                render: e.render(),
            })
            .collect();
        if self.grouped() {
            self.grouped_sql(&sg, files, columns)
        } else {
            self.listing_sql(&sg, files, columns)
        }
    }

    fn listing_sql(&self, sg: &Gen, files: String, columns: Vec<OutCol>) -> Statement {
        let cols: Vec<String> = self.select.iter().map(|e| sg.file(e)).collect();
        let mut order: Vec<String> = self
            .sort
            .iter()
            .map(|(e, desc)| format!("{}{}", sg.file(e), if *desc { " DESC" } else { "" }))
            .collect();
        order.push("path".into());
        let limit = self
            .limit
            .map(|n| format!(" LIMIT {n}"))
            .unwrap_or_default();
        Statement {
            sql: format!(
                "SELECT {} FROM ({files}) ORDER BY {}{limit}",
                cols.join(", "),
                order.join(", ")
            ),
            key_cols: vec![false; columns.len()],
            columns,
            grouped: false,
        }
    }

    fn grouped_sql(&self, sg: &Gen, files: String, columns: Vec<OutCol>) -> Statement {
        let mut aggs: Vec<Expr> = Vec::new();
        let mut agg_slot = |e: &Expr| -> usize {
            match aggs.iter().position(|a| a == e) {
                Some(j) => j,
                None => {
                    aggs.push(e.clone());
                    aggs.len() - 1
                }
            }
        };
        let key_slot = |e: &Expr| self.keys.iter().position(|k| k == e);
        let slot_name = |e: &Expr, agg_slot: &mut dyn FnMut(&Expr) -> usize| match key_slot(e) {
            Some(i) => format!("__k{i}"),
            None => format!("__a{}", agg_slot(e)),
        };

        let out: Vec<String> = self
            .select
            .iter()
            .map(|e| match e {
                Expr::Agg(Agg::Share, _) => format!("__s{}", agg_slot(e)),
                _ => slot_name(e, &mut agg_slot),
            })
            .collect();
        let mut order: Vec<String> = self
            .sort
            .iter()
            .map(|(e, desc)| {
                format!(
                    "{}{}",
                    slot_name(e, &mut agg_slot),
                    if *desc { " DESC" } else { " ASC" }
                )
            })
            .collect();
        // Largest first means bytes: the first aggregate of sizes, else the first aggregate.
        let default = self
            .select
            .iter()
            .find(|e| e.is_agg() && e.render() == Render::Bytes)
            .or_else(|| self.select.iter().find(|e| e.is_agg()));
        if self.sort.is_empty()
            && let Some(first) = default
        {
            order.push(format!("{} DESC", slot_name(first, &mut agg_slot)));
        }
        order.extend((0..self.keys.len()).map(|i| format!("__k{i} ASC")));
        if order.is_empty() {
            order.push("__g".into());
        }

        let keyed_cols: Vec<String> = self
            .keys
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} AS __k{i}", sg.file(k)))
            .collect();
        let key_names: Vec<String> = (0..self.keys.len()).map(|i| format!("__k{i}")).collect();
        let has_share = aggs.iter().any(|a| matches!(a, Expr::Agg(Agg::Share, _)));
        let total_set = !self.keys.is_empty() && (self.total || has_share);
        let gexpr = if total_set {
            format!("GROUPING({})", key_names.join(", "))
        } else {
            "0".into()
        };
        let group_by = if self.keys.is_empty() {
            String::new()
        } else if total_set {
            format!(" GROUP BY GROUPING SETS (({}), ())", key_names.join(", "))
        } else {
            format!(" GROUP BY {}", key_names.join(", "))
        };
        let having_conds: Vec<String> = self
            .having
            .iter()
            .map(|(e, c)| c.replace(HAVING_SLOT, &sg.agg(e)))
            .collect();
        let having = if having_conds.is_empty() {
            String::new()
        } else if total_set {
            format!(" HAVING {gexpr} <> 0 OR ({})", having_conds.join(" AND "))
        } else {
            format!(" HAVING {}", having_conds.join(" AND "))
        };
        let mut grouped_cols = key_names.clone();
        grouped_cols.extend(
            aggs.iter()
                .enumerate()
                .map(|(j, a)| format!("{} AS __a{j}", sg.agg(a))),
        );
        grouped_cols.push(format!("{gexpr} AS __g"));
        let shares: Vec<String> = aggs
            .iter()
            .enumerate()
            .filter(|(_, a)| matches!(a, Expr::Agg(Agg::Share, _)))
            .map(|(j, _)| {
                let whole = if self.keys.is_empty() {
                    format!("sum(__a{j}) OVER ()")
                } else {
                    format!("max(CASE WHEN __g <> 0 THEN __a{j} END) OVER ()")
                };
                format!(", __a{j} / nullif({whole}, 0) AS __s{j}")
            })
            .collect();
        let groups = match self.limit {
            Some(n) => format!("(__g = 0 AND __rn <= {n})"),
            None => "__g = 0".into(),
        };
        let rows = if self.total {
            format!("{groups} OR __g <> 0")
        } else {
            groups
        };
        let keyed = if keyed_cols.is_empty() {
            format!("SELECT * FROM ({files})")
        } else {
            format!("SELECT *, {} FROM ({files})", keyed_cols.join(", "))
        };
        let sql = format!(
            "WITH keyed AS ({keyed}), \
             grouped AS (SELECT {} FROM keyed{group_by}{having}), \
             ranked AS (SELECT *{} , row_number() OVER (PARTITION BY __g ORDER BY {order}) \
                        AS __rn FROM grouped) \
             SELECT {}, __g FROM ranked WHERE {rows} ORDER BY __g, {order}",
            grouped_cols.join(", "),
            shares.concat(),
            out.join(", "),
            order = order.join(", "),
        );
        Statement {
            sql,
            key_cols: self.select.iter().map(|e| self.keys.contains(e)).collect(),
            columns,
            grouped: true,
        }
    }
}

/// SQL text for expressions, given what the source knows.
struct Gen<'a> {
    index: &'a IndexLocator,
    root_start: Option<usize>,
    now: i64,
    approx: bool,
}

impl Gen<'_> {
    /// A per-file expression.
    fn file(&self, e: &Expr) -> String {
        match e {
            Expr::Col(c) => c.name().into(),
            Expr::User => "uid".into(),
            Expr::Group => "gid".into(),
            Expr::Ext => "__ext".into(),
            Expr::Dir => {
                format!("coalesce(nullif(regexp_extract(path, '{PARENT_DIR_REGEX}', 1), ''), '/')")
            }
            Expr::DirN(n) => {
                debug_assert!(self.root_start.is_some());
                format!(
                    "coalesce(nullif(array_to_string(string_split(__rdir, '/')[1:{n}], '/'), ''), '.')"
                )
            }
            Expr::Partition => partition_key_sql(self.index),
            Expr::Top => top_level_key_sql(self.index),
            Expr::Year(c) => format!("year(epoch_ms({} * 1000))::BIGINT", c.name()),
            Expr::Month(c) => format!("strftime(epoch_ms({} * 1000), '%Y-%m')", c.name()),
            Expr::Age(c) => format!(
                "(greatest({} - {}, 0) // 86400)::BIGINT",
                self.now,
                c.name()
            ),
            Expr::AgeBuckets(c, edges) => {
                let mut s = String::from("CASE");
                for (i, d) in edges.iter().enumerate() {
                    s.push_str(&format!(
                        " WHEN {} - {} < {} THEN {i}",
                        self.now,
                        c.name(),
                        d * 86_400
                    ));
                }
                format!("{s} ELSE {} END", edges.len())
            }
            Expr::SizeClass => {
                let mut s = String::from("CASE");
                for (i, edge) in size_class_edges().iter().enumerate() {
                    s.push_str(&format!(" WHEN size < {edge} THEN {i}"));
                }
                format!("{s} ELSE {} END", size_class_edges().len())
            }
            Expr::Oct => "mode".into(),
            Expr::Agg(..) => self.agg(e),
        }
    }

    /// An aggregate expression.
    fn agg(&self, e: &Expr) -> String {
        let Expr::Agg(agg, arg) = e else {
            return self.file(e);
        };
        let x = arg.as_deref().map(|a| self.file(a)).unwrap_or_default();
        let whole = |inner: String| match e.render() {
            Render::Bytes | Render::Time => format!("round({inner})::BIGINT"),
            _ => format!("({inner})::DOUBLE"),
        };
        let quantile = |q: f64| {
            if self.approx {
                format!("approx_quantile({x}, {})", q / 100.0)
            } else {
                format!("quantile_cont({x}, {})", q / 100.0)
            }
        };
        match agg {
            Agg::Count => "count(*)".into(),
            Agg::Sum => format!("sum({x})::BIGINT"),
            Agg::Min => format!("min({x})::BIGINT"),
            Agg::Max => format!("max({x})::BIGINT"),
            Agg::Mean => whole(format!("avg({x})")),
            Agg::Median => whole(quantile(50.0)),
            Agg::P(q) => whole(quantile(*q)),
            Agg::Stddev => whole(format!("stddev_samp({x})")),
            Agg::Distinct => format!("count(DISTINCT {x})"),
            Agg::Share => format!("sum({x})::DOUBLE"),
        }
    }
}

/// One output column: its header, the expression as written canonically, and how it prints.
#[derive(Clone, Debug)]
pub struct OutCol {
    pub header: String,
    render: Render,
}

/// A generated statement and how to read its rows.
#[derive(Debug)]
pub struct Statement {
    pub sql: String,
    pub columns: Vec<OutCol>,
    /// Which columns are group keys, NULL on the `--total` row.
    key_cols: Vec<bool>,
    /// A grouped statement returns `__g` after the columns: nonzero on the `--total` row.
    grouped: bool,
}

fn to_i64(v: ValueRef) -> Option<i64> {
    match v {
        ValueRef::TinyInt(n) => Some(n.into()),
        ValueRef::SmallInt(n) => Some(n.into()),
        ValueRef::Int(n) => Some(n.into()),
        ValueRef::BigInt(n) => Some(n),
        ValueRef::HugeInt(n) => i64::try_from(n).ok(),
        ValueRef::UTinyInt(n) => Some(n.into()),
        ValueRef::USmallInt(n) => Some(n.into()),
        ValueRef::UInt(n) => Some(n.into()),
        ValueRef::UBigInt(n) => i64::try_from(n).ok(),
        ValueRef::Float(f) => Some(f.round() as i64),
        ValueRef::Double(f) => Some(f.round() as i64),
        _ => None,
    }
}

fn to_f64(v: ValueRef) -> Option<f64> {
    match v {
        ValueRef::Float(f) => Some(f.into()),
        ValueRef::Double(f) => Some(f),
        other => to_i64(other).map(|n| n as f64),
    }
}

fn to_cell(v: ValueRef, render: &Render) -> Cell {
    if matches!(v, ValueRef::Null) {
        return Cell::Null;
    }
    let int = |make: fn(i64) -> Cell| to_i64(v).map(make).unwrap_or(Cell::Null);
    match render {
        Render::Text => match v {
            ValueRef::Text(b) => Cell::Text(String::from_utf8_lossy(b).into_owned()),
            other => to_i64(other)
                .map(|n| Cell::Text(n.to_string()))
                .unwrap_or(Cell::Null),
        },
        Render::Int => int(Cell::Int),
        Render::Count => int(Cell::Count),
        Render::Bytes => int(Cell::Bytes),
        Render::Time => int(Cell::Time),
        Render::Number => to_f64(v).map(Cell::Number).unwrap_or(Cell::Null),
        Render::Share => to_f64(v).map(Cell::Share).unwrap_or(Cell::Null),
        Render::User => int(|n| Cell::Text(user_name(n))),
        Render::Group => int(|n| Cell::Text(group_name(n))),
        Render::Octal => int(|n| Cell::Text(format!("{n:04o}"))),
        Render::Labels(labels) => to_i64(v)
            .and_then(|i| labels.get(i as usize).cloned())
            .map(Cell::Text)
            .unwrap_or(Cell::Null),
    }
}

/// Run `stmt` and write its rows as `format`, streaming: the table format sizes its columns
/// from the first `TABLE_SAMPLE` rows, so a listing of millions of files never sits in memory.
pub fn run(
    conn: &Connection,
    stmt: &Statement,
    params: &[String],
    format: QueryFormat,
    out: &mut dyn Write,
) -> Result<u64> {
    let mut prepared = conn.prepare(&stmt.sql)?;
    let mut rows = prepared.query(params_from_iter(params))?;
    let mut writer = RowWriter::new(&stmt.columns, format, out);
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let mut cells: Vec<Cell> = stmt
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| to_cell(r.get_ref(i).unwrap_or(ValueRef::Null), &c.render))
            .collect();
        if stmt.grouped {
            let g = to_i64(r.get_ref(stmt.columns.len())?).unwrap_or(0);
            // The total row's keys are NULL; the first key column carries its name.
            if g != 0
                && let Some(i) = stmt.key_cols.iter().position(|k| *k)
            {
                cells[i] = Cell::Text("(total)".into());
            }
        }
        writer.row(cells)?;
        n += 1;
    }
    writer.finish()?;
    Ok(n)
}

const TABLE_SAMPLE: usize = 1000;

struct RowWriter<'a> {
    headers: Vec<String>,
    left: Vec<bool>,
    format: QueryFormat,
    out: &'a mut dyn Write,
    pending: Vec<Vec<Cell>>,
    widths: Option<Vec<usize>>,
    rows: u64,
}

fn tsv_field(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

impl<'a> RowWriter<'a> {
    fn new(columns: &[OutCol], format: QueryFormat, out: &'a mut dyn Write) -> Self {
        RowWriter {
            headers: columns.iter().map(|c| c.header.clone()).collect(),
            left: columns.iter().map(|c| c.render.left()).collect(),
            format,
            out,
            pending: Vec::new(),
            widths: None,
            rows: 0,
        }
    }

    fn row(&mut self, cells: Vec<Cell>) -> io::Result<()> {
        match self.format {
            QueryFormat::Table => {
                if self.widths.is_some() {
                    self.table_line(&cells.iter().map(human).collect::<Vec<_>>())
                } else {
                    self.pending.push(cells);
                    if self.pending.len() >= TABLE_SAMPLE {
                        self.flush_table()?;
                    }
                    Ok(())
                }
            }
            QueryFormat::Csv | QueryFormat::Tsv => {
                if self.rows == 0 {
                    self.header_line()?;
                }
                self.rows += 1;
                let fields: Vec<String> = cells
                    .iter()
                    .map(|c| match self.format {
                        QueryFormat::Csv => csv_field(&raw(c)),
                        _ => tsv_field(&raw(c)),
                    })
                    .collect();
                let sep = if self.format == QueryFormat::Csv {
                    ","
                } else {
                    "\t"
                };
                writeln!(self.out, "{}", fields.join(sep))
            }
            QueryFormat::Json => {
                // Written by hand so the keys keep the column order; a serde_json map sorts them.
                let mut fields = Vec::with_capacity(cells.len());
                for (h, c) in self.headers.iter().zip(&cells) {
                    let v = match c {
                        Cell::Text(s) => serde_json::json!(s),
                        Cell::Count(n)
                        | Cell::Bytes(n)
                        | Cell::Date(n)
                        | Cell::Time(n)
                        | Cell::Int(n) => serde_json::json!(n),
                        Cell::Share(f) | Cell::Number(f) => serde_json::json!(f),
                        Cell::Null => serde_json::Value::Null,
                    };
                    fields.push(format!("{}:{v}", serde_json::Value::from(h.as_str())));
                }
                let lead = if self.rows == 0 { "[\n" } else { ",\n" };
                self.rows += 1;
                write!(self.out, "{lead}{{{}}}", fields.join(","))
            }
        }
    }

    fn header_line(&mut self) -> io::Result<()> {
        let sep = if self.format == QueryFormat::Csv {
            ","
        } else {
            "\t"
        };
        let fields: Vec<String> = self
            .headers
            .iter()
            .map(|h| match self.format {
                QueryFormat::Csv => csv_field(h),
                _ => tsv_field(h),
            })
            .collect();
        writeln!(self.out, "{}", fields.join(sep))
    }

    fn flush_table(&mut self) -> io::Result<()> {
        let text: Vec<Vec<String>> = self
            .pending
            .drain(..)
            .map(|r| r.iter().map(human).collect())
            .collect();
        let widths = (0..self.headers.len())
            .map(|i| {
                text.iter()
                    .map(|r| r[i].chars().count())
                    .chain([self.headers[i].chars().count()])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        self.widths = Some(widths);
        let headers = self.headers.clone();
        self.table_line(&headers)?;
        for r in &text {
            self.table_line(r)?;
        }
        Ok(())
    }

    fn table_line(&mut self, cells: &[String]) -> io::Result<()> {
        let widths = self.widths.as_ref().expect("widths are set before a line");
        let mut line = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            let pad = widths[i].saturating_sub(c.chars().count());
            if self.left[i] {
                line.push_str(c);
                line.push_str(&" ".repeat(pad));
            } else {
                line.push_str(&" ".repeat(pad));
                line.push_str(c);
            }
        }
        writeln!(self.out, "{}", line.trim_end())
    }

    fn finish(mut self) -> io::Result<()> {
        match self.format {
            QueryFormat::Table if self.widths.is_none() => self.flush_table()?,
            QueryFormat::Csv | QueryFormat::Tsv if self.rows == 0 => self.header_line()?,
            QueryFormat::Json => {
                if self.rows == 0 {
                    writeln!(self.out, "[]")?;
                } else {
                    writeln!(self.out, "\n]")?;
                }
            }
            _ => {}
        }
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_expressions_round_trip_to_canonical_text() {
        for (input, want) in [
            ("size", "size"),
            ("SUM( size )", "sum(size)"),
            ("avg(size)", "mean(size)"),
            ("p(size, 90)", "p(size,90)"),
            ("age(mtime,30, 90)", "age(mtime,30,90)"),
            ("dir(2)", "dir(2)"),
            ("count()", "count()"),
            ("distinct(user)", "distinct(user)"),
            ("oct(mode)", "oct(mode)"),
            ("mean(age(atime))", "mean(age(atime))"),
        ] {
            assert_eq!(parse_expr(input).unwrap().to_string(), want, "{input}");
        }
    }

    #[test]
    fn test_parse_refusals_name_the_problem() {
        for (input, needle) in [
            ("count", "count()"),
            ("sum(path)", "takes a number"),
            ("sum(count())", "nests"),
            ("p(size,101)", "percentile"),
            ("year(size)", "atime, mtime or ctime"),
            ("dir(0)", "depth"),
            ("oct(size)", "takes mode"),
            ("age(mtime,90,30)", "ascending"),
            ("frob(size)", "unknown function"),
            ("sizes", "unknown column"),
            ("sum(size", "unbalanced"),
        ] {
            let err = parse_expr(input).unwrap_err();
            assert!(err.contains(needle), "{input}: {err}");
        }
    }

    #[test]
    fn test_lists_split_on_commas_and_spaces_outside_parentheses() {
        let got: Vec<String> = parse_list("uid sum(size), p(size,50)")
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(got, vec!["uid", "sum(size)", "p(size,50)"]);
    }

    fn size_lit(s: &str) -> Result<String, String> {
        parse_size(s).map(|n| n.to_string())
    }

    #[test]
    fn test_numeric_filter_forms() {
        let f = |raw| numeric_filter("size", raw, &size_lit).unwrap();
        assert_eq!(f("gt:10g"), "(size > 10737418240)");
        assert_eq!(f("le:1K"), "(size <= 1024)");
        assert_eq!(f("1G..2G"), "(size >= 1073741824 AND size < 2147483648)");
        assert_eq!(f("..4K"), "(size < 4096)");
        assert_eq!(f("0"), "(size = 0)");
        assert_eq!(f("0,1"), "(size IN (0, 1))");
        assert_eq!(f("ne:0,1"), "(size NOT IN (0, 1))");
        assert_eq!(f("not:gt:1M"), "NOT (size > 1048576)");
        assert!(numeric_filter("size", "zz:1", &size_lit).is_err());
        assert!(numeric_filter("size", "..", &size_lit).is_err());
        assert!(numeric_filter("size", "gt:lots", &size_lit).is_err());
    }

    #[test]
    fn test_time_filter_forms() {
        let now = 1_000_000_000;
        let f = |raw| time_filter("mtime", raw, now).unwrap();
        assert_eq!(f("older:1d"), "(mtime < 999913600)");
        assert_eq!(f("newer:2"), "(mtime >= 999827200)");
        assert_eq!(f("before:1970-01-02"), "(mtime < 86400)");
        assert_eq!(f("after:2001-09-09T01:46:40"), "(mtime >= 1000000000)");
        assert_eq!(
            f("1970-01-01..1970-01-03"),
            "(mtime >= 0 AND mtime < 172800)"
        );
        assert_eq!(f("not:older:1y"), "NOT (mtime < 968464000)");
        let err = time_filter("mtime", "gt:30d", now).unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(time_filter("mtime", "30d", now).is_err());
    }

    #[test]
    fn test_dates_and_ages() {
        assert_eq!(parse_date("2024-02-29"), Ok(1_709_164_800));
        assert!(parse_date("2023-02-29").is_err());
        assert!(parse_date("2024-13-01").is_err());
        assert!(parse_date("24-01-01").is_err());
        assert_eq!(parse_age("2y"), Ok(2 * 365 * 86_400));
        assert_eq!(parse_age("1.5h"), Ok(5_400));
        assert_eq!(parse_age("3W"), Ok(21 * 86_400));
        assert!(parse_age("-1d").is_err());
        assert!(parse_age("5m").is_err());
    }

    #[test]
    fn test_mode_and_ext_filters() {
        assert_eq!(mode_filter("644").unwrap(), "(mode = 420)");
        assert_eq!(mode_filter("not:/002").unwrap(), "NOT ((mode & 2) != 0)");
        assert_eq!(
            ext_filter("fastq.gz,.BAM").unwrap(),
            "(__ext IN ('fastq.gz', 'bam'))"
        );
        assert!(ext_filter("x'y").is_err());
    }

    #[test]
    fn test_labels() {
        assert_eq!(age_labels(&[30, 90]), vec!["<30d", "30-90d", ">=90d"]);
        let s = size_class_labels();
        assert_eq!(s.len(), 17);
        assert_eq!(s[0], "<1K");
        assert_eq!(s[1], "1K-4K");
        assert_eq!(s[5], "256K-1M");
        assert_eq!(s[6], "1M-4M");
        assert_eq!(s[16], ">=1T");
    }
}
