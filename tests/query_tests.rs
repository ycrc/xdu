//! `xdu-query` driven as a binary over a small tree whose sizes, extensions, modes and mtimes
//! are set by hand, so every row of every query has a known answer.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use common::{build_index, create_test_file, run_with_stdin, set_mtime_days_ago};

/// (path, size, mtime days ago). Sizes total 7995 bytes over 10 files.
const TREE: &[(&str, usize, u64)] = &[
    ("alice/a.fastq.gz", 1000, 10),
    ("alice/b.fastq", 2000, 400),
    ("alice/run.0b7ece7c", 500, 400),
    ("alice/.bashrc", 50, 10),
    ("alice/README", 30, 10),
    ("bob/old/x.tar.gz", 4000, 800),
    ("bob/old/deep/y.txt", 100, 900),
    ("bob/new/z.txt", 10, 5),
    ("carol/c.BAM", 300, 1000),
    ("loose.txt", 5, 1),
];

fn indexed() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("source");
    for (path, size, days) in TREE {
        let p = source.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        create_test_file(&p, *size).unwrap();
        let mode = if *path == "alice/README" {
            0o600
        } else {
            0o644
        };
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        set_mtime_days_ago(&p, *days).unwrap();
    }
    let index = tmp.path().join("index");
    build_index(&source, &index);
    (tmp, index)
}

fn query(index: &Path, args: &[&str]) -> String {
    let mut all: Vec<&str> = args.to_vec();
    all.extend(["-i", index.to_str().unwrap()]);
    let (out, err, ok) = run_with_stdin("xdu-query", &all, None);
    assert!(ok, "xdu-query {args:?} failed: {err}");
    out
}

/// The CSV rows of a query, header dropped.
fn rows(out: &str) -> Vec<Vec<String>> {
    out.lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

/// The first CSV column, header dropped.
fn first(out: &str) -> Vec<String> {
    rows(out).into_iter().map(|r| r[0].clone()).collect()
}

fn me() -> String {
    // SAFETY: geteuid cannot fail.
    xdu::user_name(unsafe { libc::geteuid() } as i64)
}

#[test]
fn test_the_motivating_example() {
    let (_tmp, index) = indexed();
    // SAFETY: getegid cannot fail.
    let gid = unsafe { libc::getegid() }.to_string();
    let out = query(
        &index,
        &[
            "--gid",
            &gid,
            "--size",
            "gt:500",
            "-g",
            "uid",
            "-s",
            "uid,sum(size)",
            "-f",
            "csv",
        ],
    );
    let uid = unsafe { libc::geteuid() }.to_string();
    assert_eq!(out, format!("uid,sum(size)\n{uid},7000\n"));
}

#[test]
fn test_listing_filters_ranges_lists_and_negation() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &["--size", "1000..4000", "-s", "path,size", "-f", "csv"],
    );
    let got: Vec<(String, String)> = rows(&out)
        .into_iter()
        .map(|r| (r[0].rsplit('/').next().unwrap().to_string(), r[1].clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("a.fastq.gz".to_string(), "1000".to_string()),
            ("b.fastq".to_string(), "2000".to_string())
        ]
    );

    // Two filters on one column AND; listing sorts by path.
    let out = query(&index, &["--size", "ne:0", "--size", "lt:50", "-f", "csv"]);
    let names: Vec<String> = first(&out)
        .iter()
        .map(|p| p.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(names, vec!["README", "z.txt", "loose.txt"]);

    let out = query(
        &index,
        &["--size", "30,50,300", "-s", "count()", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["3"]);
    let out = query(
        &index,
        &["--size", "not:30,50,300", "-s", "count()", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["7"]);
}

#[test]
fn test_groups_aggregates_having_sort_and_limit() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &[
            "-g",
            "ext",
            "-s",
            "ext,count(),sum(size),max(size)",
            "-f",
            "csv",
        ],
    );
    assert!(
        out.starts_with("ext,count(),sum(size),max(size)\n"),
        "{out}"
    );
    let got: Vec<(String, String, String)> = rows(&out)
        .into_iter()
        .map(|r| (r[0].clone(), r[1].clone(), r[2].clone()))
        .collect();
    let want = [
        ("tar.gz", "1", "4000"),
        ("fastq", "1", "2000"),
        ("fastq.gz", "1", "1000"),
        ("(none)", "3", "580"),
        ("bam", "1", "300"),
        ("txt", "3", "115"),
    ];
    assert_eq!(
        got,
        want.iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect::<Vec<_>>()
    );

    let out = query(
        &index,
        &["-g", "ext", "--having", "count() ge:2", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["(none)", "txt"]);
    let out = query(
        &index,
        &["-g", "ext", "--having", "sum(size) gt:1K", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["tar.gz", "fastq"]);

    let out = query(
        &index,
        &["-g", "ext", "--sort", "ext", "-l", "2", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["(none)", "bam"]);
    let out = query(
        &index,
        &["-g", "ext", "--sort", "-ext", "-l", "2", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["txt", "tar.gz"]);
}

#[test]
fn test_time_filters_use_words_not_comparisons() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &[
            "--mtime",
            "older:1y",
            "-s",
            "count(),sum(size)",
            "-f",
            "csv",
        ],
    );
    assert_eq!(rows(&out), vec![vec!["5", "6900"]]);
    let out = query(
        &index,
        &[
            "--mtime",
            "newer:30d",
            "-s",
            "count(),sum(size)",
            "-f",
            "csv",
        ],
    );
    assert_eq!(rows(&out), vec![vec!["5", "1095"]]);
    let out = query(
        &index,
        &[
            "--mtime",
            "older:1y",
            "--mtime",
            "newer:850",
            "-s",
            "count()",
            "-f",
            "csv",
        ],
    );
    assert_eq!(first(&out), vec!["3"]);

    let (_, err, ok) = run_with_stdin(
        "xdu-query",
        &["--mtime", "gt:30d", "-i", index.to_str().unwrap()],
        None,
    );
    assert!(!ok);
    assert!(err.contains("ambiguous"), "{err}");
}

#[test]
fn test_partitions_shares_and_a_total_row() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &[
            "-g",
            "partition",
            "-s",
            "partition,sum(size),share(size)",
            "--total",
            "-f",
            "csv",
        ],
    );
    assert_eq!(
        out,
        format!(
            "partition,sum(size),share(size)\n\
             bob,4110,{:.6}\nalice,3580,{:.6}\ncarol,300,{:.6}\n__root__,5,{:.6}\n\
             (total),7995,1.000000\n",
            4110.0 / 7995.0,
            3580.0 / 7995.0,
            300.0 / 7995.0,
            5.0 / 7995.0
        )
    );
    // The limit cuts groups, never the total, which still covers every file.
    let out = query(
        &index,
        &["-g", "partition", "-l", "1", "--total", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["bob", "(total)"]);
    assert_eq!(rows(&out)[1][2], "7995");
}

#[test]
fn test_directory_keys_count_from_the_crawl_root() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &[
            "-g",
            "dir(2)",
            "-s",
            "dir(2),sum(size)",
            "--sort",
            "dir(2)",
            "-f",
            "csv",
        ],
    );
    let got: Vec<(String, String)> = rows(&out)
        .into_iter()
        .map(|r| (r[0].clone(), r[1].clone()))
        .collect();
    let want = [
        (".", "5"),
        ("alice", "3580"),
        ("bob/new", "10"),
        ("bob/old", "4100"),
        ("carol", "300"),
    ];
    assert_eq!(
        got,
        want.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_quantiles_means_and_buckets() {
    let (_tmp, index) = indexed();
    let out = query(
        &index,
        &[
            "-s",
            "median(size),p(size,90),mean(size),count()",
            "-f",
            "json",
        ],
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v[0]["median(size)"], 200);
    assert_eq!(v[0]["p(size,90)"], 2200);
    assert_eq!(v[0]["mean(size)"], 800);
    assert_eq!(v[0]["count()"], 10);
    assert!(
        out.contains(r#"{"median(size)":200,"p(size,90)":2200,"mean(size)":800,"count()":10}"#),
        "keys keep the column order: {out}"
    );

    let out = query(
        &index,
        &[
            "-g",
            "age(mtime,30,365)",
            "--sort",
            "age(mtime,30,365)",
            "-f",
            "csv",
        ],
    );
    assert_eq!(
        rows(&out),
        vec![vec!["<30d", "5", "1095"], vec![">=365d", "5", "6900"]]
    );

    let out = query(
        &index,
        &[
            "-g",
            "sizeclass",
            "--sort",
            "sizeclass",
            "-s",
            "sizeclass,count()",
            "-f",
            "csv",
        ],
    );
    assert_eq!(rows(&out), vec![vec!["<1K", "8"], vec!["1K-4K", "2"]]);
}

#[test]
fn test_mode_owner_and_extension_filters() {
    let (_tmp, index) = indexed();
    let out = query(&index, &["--mode", "600", "-f", "csv"]);
    assert_eq!(first(&out).len(), 1);
    assert!(first(&out)[0].ends_with("/alice/README"), "{out}");
    let out = query(&index, &["--mode", "not:600", "-s", "count()", "-f", "csv"]);
    assert_eq!(first(&out), vec!["9"]);
    let out = query(
        &index,
        &["-g", "oct(mode)", "-s", "oct(mode),count()", "-f", "csv"],
    );
    assert_eq!(rows(&out), vec![vec!["0644", "9"], vec!["0600", "1"]]);

    let me = me();
    let out = query(&index, &["--owner", &me, "-s", "count()", "-f", "csv"]);
    assert_eq!(first(&out), vec!["10"]);
    // No row matches: count is 0 and the sum has no value.
    let out = query(
        &index,
        &[
            "--uid",
            &format!("not:{me}"),
            "-s",
            "count(),sum(size)",
            "-f",
            "csv",
        ],
    );
    assert_eq!(out, "count(),sum(size)\n0,\n");

    let out = query(
        &index,
        &[
            "--ext",
            "fastq.gz,fastq",
            "-s",
            "count(),sum(size)",
            "-f",
            "csv",
        ],
    );
    assert_eq!(rows(&out), vec![vec!["2", "3000"]]);
    let out = query(
        &index,
        &["--ext", "not:(none)", "-s", "count()", "-f", "csv"],
    );
    assert_eq!(first(&out), vec!["7"]);
}

#[test]
fn test_usage_errors_exit_2_before_the_index_is_read() {
    for (args, needle) in [
        (
            vec!["-s", "path,count()"],
            "neither a --group-by key nor an aggregate",
        ),
        (vec!["--total"], "--total needs --group-by"),
        (vec!["--having", "count() gt:1"], "--having needs"),
        (
            vec!["-g", "user", "--having", "sum(size)"],
            "write 'EXPR FILTER'",
        ),
        (vec!["--size", "gt:lots"], "--size"),
        (vec!["-g", "sum(size)"], "is an aggregate, not a key"),
        (vec!["-g", "user", "--sort", "size"], "--sort"),
    ] {
        // No index at all: a usage error must not need one.
        let (_, err, ok) = run_with_stdin("xdu-query", &args, None);
        assert!(!ok, "{args:?} should fail");
        assert!(err.contains(needle), "{args:?}: {err}");
    }
}

#[test]
fn test_table_format_labels_the_total_and_aligns_names_left() {
    let (_tmp, index) = indexed();
    let out = query(&index, &["-g", "ext", "--total", "-l", "1"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "ext      count()  sum(size)");
    assert_eq!(lines[1], "tar.gz         1   3.91 KiB");
    assert_eq!(lines[2], "(total)       10   7.81 KiB");
}

#[test]
fn test_a_partition_the_reader_cannot_open_is_left_out_and_noted() {
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_tmp, index) = indexed();
    let bob = index.join("bob");
    fs::set_permissions(&bob, fs::Permissions::from_mode(0o000)).unwrap();
    let result = run_with_stdin(
        "xdu-query",
        &["-s", "count()", "-f", "csv", "-i", index.to_str().unwrap()],
        None,
    );
    fs::set_permissions(&bob, fs::Permissions::from_mode(0o755)).unwrap();
    let (out, err, ok) = result;
    assert!(ok, "{err}");
    assert!(err.contains("not readable by you"), "{err}");
    assert_eq!(first(&out), vec!["7"]);
}
