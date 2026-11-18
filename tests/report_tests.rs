//! `xdu-report` driven as a binary over a small tree whose sizes, extensions and mtimes are
//! set by hand, so every row of every report has a known answer.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use common::{build_index, create_test_file, run_with_stdin, set_mtime_days_ago};

/// (path, size, mtime days ago)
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
        set_mtime_days_ago(&p, *days).unwrap();
    }
    let index = tmp.path().join("index");
    build_index(&source, &index);
    (tmp, index)
}

fn report(index: &Path, args: &[&str]) -> (String, String) {
    let mut all: Vec<&str> = args.to_vec();
    all.extend(["-i", index.to_str().unwrap()]);
    let (out, err, ok) = run_with_stdin("xdu-report", &all, None);
    assert!(ok, "xdu-report {args:?} failed: {err}");
    (out, err)
}

/// The CSV rows of a report as (first column, the rest), header dropped.
fn csv_rows(out: &str) -> Vec<Vec<String>> {
    out.lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

#[test]
fn test_ext_groups_compound_and_hash_suffixes() {
    let (_tmp, index) = indexed();
    let (out, _) = report(&index, &["ext", "-f", "csv"]);
    let rows = csv_rows(&out);
    let got: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|r| (r[0].as_str(), r[1].as_str(), r[2].as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("tar.gz", "1", "4000"),
            ("fastq", "1", "2000"),
            ("fastq.gz", "1", "1000"),
            // run.0b7ece7c is a hash, .bashrc a dotfile, README has no dot.
            ("(none)", "3", "580"),
            ("bam", "1", "300"),
            ("txt", "3", "115"),
        ]
    );
    assert!(
        out.starts_with("extension,files,bytes,share,mean\n"),
        "{out}"
    );
}

#[test]
fn test_filters_and_partition_narrow_every_report() {
    let (_tmp, index) = indexed();
    let (out, _) = report(&index, &["ext", "-f", "csv", "--min-size", "1000"]);
    let exts: Vec<String> = csv_rows(&out).into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(exts, vec!["tar.gz", "fastq", "fastq.gz"]);

    let (out, _) = report(&index, &["ext", "-u", "bob", "-f", "csv"]);
    let rows = csv_rows(&out);
    assert_eq!(rows.len(), 2, "{out}");
    assert_eq!((rows[1][0].as_str(), rows[1][2].as_str()), ("txt", "110"));
    // A share is of the scope's bytes, not the index's.
    assert_eq!(rows[0][3], format!("{:.6}", 4000.0 / 4110.0));

    let (out, _) = report(&index, &["ext", "-n", "2", "-f", "csv"]);
    assert_eq!(csv_rows(&out).len(), 2);
}

#[test]
fn test_owner_reports_users_groups_and_pairs() {
    let (_tmp, index) = indexed();
    let me = xdu::user_name(unsafe { libc::geteuid() } as i64);
    let group = xdu::group_name(unsafe { libc::getegid() } as i64);

    let (out, _) = report(&index, &["owner", "-f", "csv"]);
    assert_eq!(
        out.lines().next(),
        Some("user,files,bytes,share,newest mtime")
    );
    let rows = csv_rows(&out);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&rows[0][0], &rows[0][1], &rows[0][2]),
        (&me, &"10".into(), &"7995".into())
    );

    let (out, _) = report(&index, &["owner", "--by", "user,group", "-f", "csv"]);
    assert_eq!(
        out.lines().next(),
        Some("user,group,files,bytes,share,newest mtime")
    );
    assert_eq!(csv_rows(&out)[0][..2], [me.clone(), group.clone()]);

    let (out, _) = report(&index, &["owner", "--by", "group"]);
    assert!(out.starts_with("Usage per group\n"), "{out}");
    assert!(out.contains(&group), "{out}");
}

#[test]
fn test_age_lists_every_bucket_with_a_cumulative_share() {
    let (_tmp, index) = indexed();
    let (out, _) = report(&index, &["age", "-f", "csv"]);
    let got: Vec<(String, String, String)> = csv_rows(&out)
        .into_iter()
        .map(|r| (r[0].clone(), r[1].clone(), r[2].clone()))
        .collect();
    let want = [
        ("< 30d", "5", "1095"),
        ("30-90d", "0", "0"),
        ("90-180d", "0", "0"),
        ("180-365d", "0", "0"),
        ("365-730d", "2", "2500"),
        ("730-1095d", "3", "4400"),
        (">= 1095d", "0", "0"),
    ];
    assert_eq!(
        got,
        want.iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect::<Vec<_>>()
    );
    assert!(out.lines().last().unwrap().ends_with(",1.000000"), "{out}");

    let (out, _) = report(&index, &["age", "--buckets", "100,500", "-f", "csv"]);
    let labels: Vec<String> = csv_rows(&out).into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(labels, vec!["< 100d", "100-500d", ">= 500d"]);

    let (_, err, ok) = run_with_stdin(
        "xdu-report",
        &["age", "--buckets", "90,30", "-i", index.to_str().unwrap()],
        None,
    );
    assert!(!ok);
    assert!(err.contains("strictly ascending"), "{err}");
}

#[test]
fn test_cold_lists_each_cold_subtree_once_at_its_top() {
    let (_tmp, index) = indexed();
    let (out, _) = report(&index, &["cold", "365", "-f", "csv"]);
    let rows = csv_rows(&out);
    let got: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|r| (r[0].as_str(), r[1].as_str(), r[2].as_str()))
        .collect();
    // bob/old is cold below a warm bob, so it is listed and bob/old/deep is not; carol is
    // cold at the top; alice holds a 10-day-old file; the loose file has no directory.
    assert_eq!(got, vec![("bob/old", "2", "4100"), ("carol", "1", "300")]);
    let me = xdu::user_name(unsafe { libc::geteuid() } as i64);
    assert_eq!(rows[0][4], me);
    assert_eq!(rows[0][5], "1.000000");

    let (out, _) = report(&index, &["cold", "850", "-f", "csv"]);
    let dirs: Vec<String> = csv_rows(&out).into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(dirs, vec!["carol", "bob/old/deep"]);

    // Depth 1 sees bob only as a whole, which a 5-day-old file keeps warm.
    let (out, _) = report(&index, &["cold", "365", "--max-depth", "1", "-f", "csv"]);
    let dirs: Vec<String> = csv_rows(&out).into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(dirs, vec!["carol"]);

    let (out, _) = report(&index, &["cold", "365"]);
    assert!(
        out.contains("4.30 KiB in the 2 directories listed"),
        "{out}"
    );
}

#[test]
fn test_json_output_carries_raw_values() {
    let (_tmp, index) = indexed();
    let (out, _) = report(&index, &["ext", "-n", "1", "-f", "json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v[0]["extension"], "tar.gz");
    assert_eq!(v[0]["bytes"], 4000);
    assert_eq!(v[0]["files"], 1);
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
        "xdu-report",
        &["ext", "-f", "csv", "-i", index.to_str().unwrap()],
        None,
    );
    fs::set_permissions(&bob, fs::Permissions::from_mode(0o755)).unwrap();
    let (out, err, ok) = result;
    assert!(ok, "{err}");
    assert!(err.contains("not readable by you"), "{err}");
    assert!(!out.contains("tar.gz"), "bob's files are left out: {out}");
}

#[test]
fn test_an_index_is_required() {
    let (_, err, ok) = run_with_stdin("xdu-report", &["ext"], None);
    assert!(!ok);
    assert!(err.contains("an index is required"), "{err}");
}
