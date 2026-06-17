//! Round-trip tests for the Fossil backend.
//!
//! These are skipped automatically if the `fossil` binary is not on `$PATH`.

use std::process::Command;

use futures::AsyncReadExt as _;
use futures::io::Cursor;
use pollster::FutureExt as _;

use jj_lib::backend::Backend;
use jj_lib::backend::ChangeId;
use jj_lib::backend::Commit;
use jj_lib::backend::MillisSinceEpoch;
use jj_lib::backend::Signature;
use jj_lib::backend::Timestamp;
use jj_lib::backend::Tree;
use jj_lib::merge::Merge;
use jj_lib::repo_path::RepoPath;

use jj_fossil::backend::FossilBackend;

fn fossil_available() -> bool {
    Command::new("fossil")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn signature() -> Signature {
    Signature {
        name: "Tester".to_string(),
        email: "tester@example.com".to_string(),
        timestamp: Timestamp {
            timestamp: MillisSinceEpoch(0),
            tz_offset: 0,
        },
    }
}

#[test]
fn file_symlink_tree_commit_roundtrip() {
    if !fossil_available() {
        eprintln!("skipping: `fossil` binary not found");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let backend = FossilBackend::init(temp.path()).unwrap();

    // File round-trip.
    let path = RepoPath::from_internal_string("a.txt").unwrap();
    let mut contents = Cursor::new(b"hello fossil".to_vec());
    let file_id = backend.write_file(path, &mut contents).block_on().unwrap();
    let mut reader = backend.read_file(path, &file_id).block_on().unwrap();
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).block_on().unwrap();
    assert_eq!(buf, b"hello fossil");

    // Symlink round-trip.
    let sym_id = backend.write_symlink(path, "target/path").block_on().unwrap();
    let target = backend.read_symlink(path, &sym_id).block_on().unwrap();
    assert_eq!(target, "target/path");

    // Empty tree should match the well-known id and read back.
    let empty_tree_id = backend
        .write_tree(RepoPath::root(), &Tree::default())
        .block_on()
        .unwrap();
    assert_eq!(&empty_tree_id, backend.empty_tree_id());
    let read_tree = backend
        .read_tree(RepoPath::root(), &empty_tree_id)
        .block_on()
        .unwrap();
    assert_eq!(read_tree, Tree::default());

    // Commit round-trip (parented on the root commit).
    let commit = Commit {
        parents: vec![backend.root_commit_id().clone()],
        predecessors: vec![],
        root_tree: Merge::resolved(empty_tree_id),
        conflict_labels: Merge::resolved(String::new()),
        change_id: ChangeId::from_hex("abcd1234abcd1234abcd1234abcd1234"),
        description: "a commit".to_string(),
        author: signature(),
        committer: signature(),
        secure_sig: None,
    };
    let (commit_id, written) = backend.write_commit(commit.clone(), None).block_on().unwrap();
    assert_eq!(written, commit);
    let read = backend.read_commit(&commit_id).block_on().unwrap();
    assert_eq!(read, commit);

    // A fresh load of the same store should see the objects.
    let reloaded = FossilBackend::load(temp.path());
    let read = reloaded.read_commit(&commit_id).block_on().unwrap();
    assert_eq!(read, commit);
}

#[test]
fn missing_object_is_not_found() {
    use jj_lib::backend::BackendError;
    use jj_lib::backend::CommitId;

    if !fossil_available() {
        eprintln!("skipping: `fossil` binary not found");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let backend = FossilBackend::init(temp.path()).unwrap();
    let bogus = CommitId::from_bytes(&[7; 64]);
    let err = backend.read_commit(&bogus).block_on().unwrap_err();
    assert!(matches!(err, BackendError::ObjectNotFound { .. }));
}
