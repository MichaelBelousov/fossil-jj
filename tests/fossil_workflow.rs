//! End-to-end workflow test.
//!
//! Drives the real `jj-fossil` binary and the real `fossil` binary against the
//! same repository and, at each step of a project's lifecycle, confirms that
//! raw `fossil` commands observe what `jj-fossil` has done (and vice versa).
//!
//! The whole test is skipped if the `fossil` binary is not on `$PATH`.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

const BIN: &str = env!("CARGO_BIN_EXE_jj-fossil");

fn fossil_available() -> bool {
    Command::new("fossil")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Runs `jj-fossil <args>` in `cwd` with a hermetic environment, asserting it
/// succeeds. Returns stdout as a string.
fn jj(cwd: &Path, home: &Path, config: &Path, args: &[&str]) -> String {
    let output = Command::new(BIN)
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("JJ_CONFIG", config)
        .env("JJ_USER", "Workflow Tester")
        .env("JJ_EMAIL", "workflow@example.com")
        .env_remove("JJ_FOSSIL")
        .output()
        .expect("failed to spawn jj-fossil");
    assert_success(&output, &format!("jj-fossil {}", args.join(" ")));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Runs the system `fossil` binary directly (no `jj` involved), asserting it
/// succeeds. Returns raw stdout bytes.
fn fossil_raw(args: &[&str]) -> Vec<u8> {
    let output = Command::new("fossil")
        .args(args)
        .output()
        .expect("failed to spawn fossil");
    assert_success(&output, &format!("fossil {}", args.join(" ")));
    output.stdout
}

fn fossil_raw_str(args: &[&str]) -> String {
    String::from_utf8_lossy(&fossil_raw(args)).into_owned()
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "`{label}` failed ({}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Parses `fossil uv ls` output into a sorted list of object names.
fn uv_ls(store: &str) -> Vec<String> {
    fossil_raw_str(&["uv", "ls", "-R", store])
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn names_with_prefix<'a>(names: &'a [String], prefix: &str) -> Vec<&'a String> {
    names.iter().filter(|n| n.starts_with(prefix)).collect()
}

#[test]
fn whole_project_workflow_visible_to_raw_fossil() {
    if !fossil_available() {
        eprintln!("skipping: `fossil` binary not found");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    let config = root.join("config.toml");
    std::fs::write(&config, "# empty test config\n").unwrap();

    let work: PathBuf = root.join("project");
    let store_path = work.join(".jj").join("repo").join("store").join("objects.fossil");
    let store = store_path.to_str().unwrap();

    // ---------------------------------------------------------------
    // Step 1: create the project.
    // ---------------------------------------------------------------
    jj(root, &home, &config, &["fossil", "init", "project"]);
    assert!(store_path.exists(), "backing Fossil repo should exist");

    // Raw fossil recognizes it as a real Fossil repository...
    let info = fossil_raw_str(&["info", "-R", store]);
    assert!(info.contains("project-code:"), "fossil info:\n{info}");

    // ...and already sees the objects jj wrote during init (the root working
    // copy commit and the empty tree).
    let after_init = uv_ls(store);
    assert!(
        !names_with_prefix(&after_init, "commits/").is_empty(),
        "raw fossil should see commit objects after init: {after_init:?}"
    );
    assert!(
        !names_with_prefix(&after_init, "trees/").is_empty(),
        "raw fossil should see tree objects after init: {after_init:?}"
    );

    // ---------------------------------------------------------------
    // Step 2: add issues (Fossil's native ticket tracker).
    // ---------------------------------------------------------------
    // Add an issue *through jj-fossil* (passthrough to the backing repo).
    jj(
        &work,
        &home,
        &config,
        &[
            "fossil", "ticket", "add", "title", "Implement feature X", "status", "open",
            "comment", "Build the X subsystem",
        ],
    );
    // Raw fossil sees the ticket jj-fossil added.
    let tickets = fossil_raw_str(&["ticket", "show", "0", "-R", store]);
    assert!(
        tickets.contains("Implement feature X"),
        "raw fossil should see the ticket added via jj-fossil:\n{tickets}"
    );

    // Add a second issue *directly via raw fossil*.
    fossil_raw(&[
        "ticket", "add", "title", "Fix bug Y", "status", "open", "-R", store,
    ]);
    // jj-fossil's passthrough sees both issues: the data is one shared repo.
    let via_jj = jj(&work, &home, &config, &["fossil", "ticket", "show", "0"]);
    assert!(
        via_jj.contains("Implement feature X") && via_jj.contains("Fix bug Y"),
        "jj-fossil passthrough should see both issues:\n{via_jj}"
    );

    // ---------------------------------------------------------------
    // Step 3: perform some work (jj commits) and confirm raw fossil sees it.
    // ---------------------------------------------------------------
    let greeting = b"hello fossil-backed jj\n";
    std::fs::write(work.join("greeting.txt"), greeting).unwrap();
    jj(&work, &home, &config, &["describe", "-m", "Add greeting"]);

    let after_commit1 = uv_ls(store);
    assert!(
        after_commit1.len() > after_init.len(),
        "raw fossil should see more objects after committing work:\n\
         before={after_init:?}\nafter={after_commit1:?}"
    );
    // The file content jj wrote is readable by raw fossil from the store.
    let file_objs = names_with_prefix(&after_commit1, "files/");
    assert!(!file_objs.is_empty(), "expected a stored file object");
    let file_visible = file_objs
        .iter()
        .any(|name| fossil_raw(&["uv", "cat", name, "-R", store]) == greeting);
    assert!(
        file_visible,
        "raw fossil should be able to read back the file content jj-fossil stored"
    );

    // A second change.
    jj(&work, &home, &config, &["new", "-m", "second change"]);
    std::fs::write(work.join("greeting.txt"), b"hello again\n").unwrap();
    jj(&work, &home, &config, &["describe", "-m", "Update greeting"]);

    // ---------------------------------------------------------------
    // Step 4: cross-check every jj commit id is an object raw fossil can see.
    // ---------------------------------------------------------------
    let log = jj(
        &work,
        &home,
        &config,
        &["log", "-r", "all()", "--no-graph", "-T", "commit_id ++ \"\\n\""],
    );
    let final_objs = uv_ls(store);
    let mut checked = 0;
    for line in log.lines() {
        let id = line.trim();
        // Skip the virtual root commit (all zeros), which is never stored.
        if id.is_empty() || id.chars().all(|c| c == '0') {
            continue;
        }
        let expected = format!("commits/{id}");
        assert!(
            final_objs.contains(&expected),
            "commit {id} known to jj is not visible as an unversioned object in raw fossil:\n\
             {final_objs:?}"
        );
        checked += 1;
    }
    assert!(checked >= 2, "expected to cross-check at least two commits");

    // Both issues and jj objects coexist in the one Fossil repository.
    let tickets = fossil_raw_str(&["ticket", "show", "0", "-R", store]);
    assert!(tickets.contains("Implement feature X"));
    assert!(tickets.contains("Fix bug Y"));
}
