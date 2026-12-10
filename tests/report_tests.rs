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
fn test_cold_min_share_counts_a_directory_by_its_cold_bytes() {
    let (_tmp, index) = indexed();
    let rows = |share: &str| -> Vec<(String, String, String)> {
        let (out, _) = report(&index, &["cold", "365", "--min-share", share, "-f", "csv"]);
        csv_rows(&out)
            .into_iter()
            .map(|r| (r[0].clone(), r[2].clone(), r[3].clone()))
            .collect()
    };
    let row = |d: &str, b: &str, s: &str| (d.to_string(), b.to_string(), s.to_string());
    // bob holds 4100 old bytes beside a 10-byte new file: 0.9976 cold, so at 0.99 it is
    // listed whole and bob/old below it is not. alice is 2500 of 3580 bytes, 0.698.
    assert_eq!(
        rows("0.99"),
        vec![
            row("bob", "4110", "0.997567"),
            row("carol", "300", "1.000000")
        ]
    );
    assert_eq!(
        rows("0.6"),
        vec![
            row("bob", "4110", "0.997567"),
            row("alice", "3580", "0.698324"),
            row("carol", "300", "1.000000"),
        ]
    );
    // Above bob's share, bob falls short and its cold child is listed in its place.
    assert_eq!(
        rows("0.999"),
        vec![
            row("bob/old", "4100", "1.000000"),
            row("carol", "300", "1.000000")
        ]
    );

    for bad in ["0", "1.5", "x"] {
        let (_, err, ok) = run_with_stdin(
            "xdu-report",
            &[
                "cold",
                "365",
                "--min-share",
                bad,
                "-i",
                index.to_str().unwrap(),
            ],
            None,
        );
        assert!(!ok, "--min-share {bad} was accepted");
        assert!(err.contains("not a fraction"), "{err}");
    }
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

/// A tree whose directory and file modes decide, file by file, whether any user can read it.
/// Returns the source root; `f0`, `open/f1` and `open/sub/f2` are the readable ones.
fn mode_tree(tmp: &Path) -> PathBuf {
    let root = tmp.join("source");
    // (path, size, mode); directories end in '/'.
    let entries: &[(&str, usize, u32)] = &[
        ("open/", 0, 0o755),
        ("open/sub/", 0, 0o711),
        ("open/hidden/", 0, 0o700),
        ("open/empty/", 0, 0o700),
        ("closed/", 0, 0o750),
        ("f0", 1, 0o644),
        ("open/f1", 2, 0o644),
        ("open/sub/f2", 4, 0o644),
        ("open/sub/f3", 8, 0o600),
        ("open/hidden/f5", 16, 0o644),
        ("closed/f4", 32, 0o644),
    ];
    fs::create_dir_all(&root).unwrap();
    for (path, size, _) in entries {
        let p = root.join(path);
        if path.ends_with('/') {
            fs::create_dir_all(&p).unwrap();
        } else {
            create_test_file(&p, *size).unwrap();
        }
    }
    for (path, _, mode) in entries.iter().rev() {
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(*mode)).unwrap();
    }
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    root
}

#[test]
fn test_open_counts_only_files_every_user_can_reach() {
    let tmp = TempDir::new().unwrap();
    let root = mode_tree(tmp.path());
    for split in [None, Some("2")] {
        let index = tmp
            .path()
            .join(format!("index-{}", split.unwrap_or("flat")));
        let mut args = vec![
            root.to_str().unwrap(),
            "-o",
            index.to_str().unwrap(),
            "--apparent-size",
        ];
        if let Some(depth) = split {
            args.extend(["--split-depth", depth]);
        }
        let (_, err, ok) = common::run_xdu(&args);
        assert!(ok, "xdu failed: {err}");

        let (out, _) = report(&index, &["open", "-n", "0", "-f", "csv"]);
        assert_eq!(
            csv_rows(&out),
            vec![
                // open/f1 and open/sub/f2 of open's 2+4+8+16 bytes; f0 of the loose 1.
                vec!["open", "2", "6", "0.500000", "0.200000"],
                vec![".", "1", "1", "1.000000", "1.000000"],
            ],
            "split {split:?}"
        );
        let (table, _) = report(&index, &["open"]);
        assert!(
            table.contains("3 of 6 files (50.0%)"),
            "split {split:?}: {table}"
        );
        // -u narrows the files and keeps every directory above them.
        let (out, _) = report(&index, &["open", "-u", "open", "-f", "csv"]);
        assert_eq!(
            csv_rows(&out),
            vec![vec!["open", "2", "6", "0.500000", "0.200000"]]
        );
    }
    // Opening a directory to search opens what it holds that grants read.
    fs::set_permissions(root.join("closed"), fs::Permissions::from_mode(0o751)).unwrap();
    let index = tmp.path().join("index-reopened");
    build_index(&root, &index);
    let (out, _) = report(&index, &["open", "-f", "csv"]);
    assert!(
        csv_rows(&out).contains(&vec![
            "closed".to_string(),
            "1".into(),
            "32".into(),
            "1.000000".into(),
            "1.000000".into()
        ]),
        "{out}"
    );
}

#[test]
fn test_open_refuses_an_index_without_directory_modes() {
    let tmp = TempDir::new().unwrap();
    let root = mode_tree(tmp.path());
    let index = tmp.path().join("index");
    build_index(&root, &index);
    // A marker that does not claim summaries leaves nothing to read modes from.
    let marker = index.join(".xdu-complete");
    let body = fs::read_to_string(&marker).unwrap();
    let stripped: String = body
        .lines()
        .filter(|l| !l.starts_with("dir_summary=") && !l.starts_with("summary_root="))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(&marker, stripped).unwrap();
    let all = ["open", "-i", index.to_str().unwrap()];
    let (out, err, ok) = run_with_stdin("xdu-report", &all, None);
    assert!(!ok, "open over an index without summaries succeeded: {out}");
    assert!(err.contains("directory modes"), "{err}");
}

#[test]
fn test_open_names_a_partition_that_does_not_exist() {
    let tmp = TempDir::new().unwrap();
    let root = mode_tree(tmp.path());
    let index = tmp.path().join("index");
    build_index(&root, &index);
    let all = ["open", "-u", "nosuch", "-i", index.to_str().unwrap()];
    let (out, err, ok) = run_with_stdin("xdu-report", &all, None);
    assert!(!ok, "open over a missing partition succeeded: {out}");
    assert!(
        err.contains("no partition nosuch") && !err.contains("Re-index"),
        "{err}"
    );
}

/// A tree whose names hold a newline or a glob metacharacter, each top-level directory open
/// and holding one readable file, plus one readable file under a closed directory whose name
/// holds a newline. `unnamable` adds a partition holding both `[` and a backslash. Returns the
/// root and the number of files any user can read.
fn awkward_tree(tmp: &Path, unnamable: bool) -> (PathBuf, usize) {
    let root = tmp.join("awkward");
    let mut open = vec![
        "a/x\ny/f", "b[old]/f", "c{1,2}/f", "q?x/f", "st*r/f", "bs\\x/f",
    ];
    if unnamable {
        open.push("b[s\\x/f");
    }
    let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    for path in open.iter().chain(&["a/shut\nme/g"]) {
        let file = root.join(path);
        create_test_file(&file, 1).unwrap();
        mode(&file, 0o644);
        for dir in file
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(&root))
        {
            mode(dir, 0o755);
        }
    }
    mode(&root.join("a/shut\nme"), 0o700);
    (root, open.len())
}

#[test]
fn test_open_reads_names_holding_newlines_and_glob_characters() {
    let tmp = TempDir::new().unwrap();
    for unnamable in [false, true] {
        let case = tmp.path().join(format!("case-{unnamable}"));
        let (root, open) = awkward_tree(&case, unnamable);
        let index = case.join("index");
        build_index(&root, &index);
        let all = ["open", "-i", index.to_str().unwrap()];
        let (out, err, ok) = run_with_stdin("xdu-report", &all, None);
        if unnamable {
            // Re-indexing cannot name it either, so the refusal names the path instead.
            assert!(!ok, "open over an unnamable summary path succeeded: {out}");
            assert!(
                err.contains("cannot read") && !err.contains("Re-index"),
                "{err}"
            );
        } else {
            assert!(ok, "open failed: {err}");
            assert!(
                out.contains(&format!("{open} of {} files", open + 1)),
                "{out}"
            );
        }
    }
}

#[test]
fn test_open_refuses_summaries_mixed_with_older_ones_in_any_order() {
    let tmp = TempDir::new().unwrap();
    let root = mode_tree(tmp.path());
    // `closed` is bound before `open`; an older summary in either place must be found.
    for older in ["closed", "open"] {
        let index = tmp.path().join(format!("index-{older}"));
        build_index(&root, &index);
        let summary = index.join(older).join(".xdu-dirs");
        let rewritten = index.join(older).join("rewritten");
        let conn = xdu::engine::open_connection().unwrap();
        conn.execute_batch(&format!(
            "COPY (SELECT * EXCLUDE (dir_mode) FROM read_parquet('{}')) TO '{}' (FORMAT parquet)",
            summary.display(),
            rewritten.display()
        ))
        .unwrap();
        fs::rename(&rewritten, &summary).unwrap();
        let all = ["open", "-i", index.to_str().unwrap()];
        let (out, err, ok) = run_with_stdin("xdu-report", &all, None);
        assert!(!ok, "open over mixed summaries succeeded: {out}");
        assert!(
            err.contains("directory modes") && !err.contains("schema mismatch"),
            "older {older}: {err}"
        );
    }
}
