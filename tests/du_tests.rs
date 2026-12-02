//! `xdu-du` over an index built from a snapshot: every stored path lies under the snapshot, so
//! a live path the user knows must be read as its copy there, and a path under neither must
//! say so rather than print a bare 0.

mod common;

use std::fs;

use tempfile::TempDir;

use common::{build_index, run_with_stdin};

#[test]
fn test_live_path_reads_its_snapshot_copy() {
    let tree = TempDir::new().unwrap();
    let snap = tree.path().join(".snapshots/@GMT-1");
    fs::create_dir_all(snap.join("lab/alice")).unwrap();
    fs::create_dir_all(snap.join("lab/bob")).unwrap();
    fs::write(snap.join("lab/alice/a.dat"), vec![b'a'; 100]).unwrap();
    fs::write(snap.join("lab/bob/b.dat"), vec![b'b'; 20]).unwrap();
    let index = TempDir::new().unwrap();
    build_index(&snap, index.path());
    let i = index.path().to_str().unwrap();

    let live = tree.path().join("lab/alice");
    let live = live.to_str().unwrap();
    let stored = snap.join("lab/alice");
    let stored = stored.to_str().unwrap();

    let (out, err, ok) = run_with_stdin("xdu-du", &["-i", i, live], None);
    assert!(ok, "{err}");
    assert_eq!(out, format!("100\t{live}\n"), "{err}");
    assert!(
        err.contains(&format!("{live} is read as {stored}")),
        "{err}"
    );

    // The stored path is read as given, with no note.
    let (out, err, ok) = run_with_stdin("xdu-du", &["-i", i, stored], None);
    assert!(ok, "{err}");
    assert_eq!(out, format!("100\t{stored}\n"));
    assert!(!err.contains("note:"), "{err}");

    // The live parent of the snapshot directory is the whole index.
    let top = tree.path().to_str().unwrap();
    let (out, _, ok) = run_with_stdin("xdu-du", &["-i", i, top], None);
    assert!(ok);
    assert_eq!(out, format!("120\t{top}\n"));

    // A path under neither root is reported, not silently summed to 0.
    let (out, err, ok) = run_with_stdin("xdu-du", &["-i", i, "/nowhere/else"], None);
    assert!(ok, "{err}");
    assert_eq!(out, "0\t/nowhere/else\n");
    assert!(
        err.contains("/nowhere/else is outside the index's root"),
        "{err}"
    );
}
