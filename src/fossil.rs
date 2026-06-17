//! A thin wrapper around the `fossil` binary.
//!
//! There is no Rust library for Fossil, so the backend interacts with the
//! underlying repository by shelling out to the `fossil` executable. This is
//! analogous to how jj's Git backend talks to a Git repository, except that
//! Fossil is driven through its command-line interface rather than a library.
//!
//! Jujutsu objects (commits, trees, files and symlinks) are stored as Fossil
//! "unversioned content" (`fossil uv ...`). Unversioned content is a set of
//! named blobs that live inside a real Fossil repository and are carried along
//! by Fossil's sync protocol, which makes it a natural content-addressed object
//! store for the backend.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

/// The name of the `fossil` executable. Can be overridden with `$JJ_FOSSIL`.
fn fossil_bin() -> String {
    std::env::var("JJ_FOSSIL").unwrap_or_else(|_| "fossil".to_string())
}

/// An error returned while running a `fossil` subprocess.
#[derive(Debug)]
pub enum FossilError {
    /// The `fossil` process could not be spawned.
    Spawn(io::Error),
    /// The `fossil` process exited with a non-zero status.
    Command {
        /// The arguments that were passed to `fossil`.
        args: Vec<String>,
        /// The process exit status, formatted for display.
        status: String,
        /// Captured standard error.
        stderr: String,
    },
}

impl std::fmt::Display for FossilError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FossilError::Spawn(err) => write!(f, "Failed to run the `fossil` binary: {err}"),
            FossilError::Command {
                args,
                status,
                stderr,
            } => write!(
                f,
                "`fossil {}` failed ({status}): {}",
                args.join(" "),
                stderr.trim()
            ),
        }
    }
}

impl std::error::Error for FossilError {}

/// A handle to a Fossil repository file used as the backing object store.
#[derive(Debug, Clone)]
pub struct Fossil {
    repo_file: PathBuf,
}

impl Fossil {
    /// Wraps an existing Fossil repository file.
    pub fn new(repo_file: PathBuf) -> Self {
        Fossil { repo_file }
    }

    /// Path to the backing repository file.
    pub fn repo_file(&self) -> &Path {
        &self.repo_file
    }

    /// Creates a brand new, empty Fossil repository at `repo_file`.
    pub fn create(repo_file: &Path) -> Result<Self, FossilError> {
        run_fossil(&["new", "--quiet", &repo_file.to_string_lossy()], None)?;
        Ok(Fossil::new(repo_file.to_path_buf()))
    }

    /// Runs `fossil <args>` against this repository, capturing its output.
    fn capture(&self, args: &[&str]) -> Result<Output, FossilError> {
        let mut full = Vec::with_capacity(args.len() + 2);
        full.extend_from_slice(args);
        full.push("-R");
        let repo = self.repo_file.to_string_lossy();
        full.push(&repo);
        run_fossil(&full, None)
    }

    /// Stores `data` as unversioned content under `name`, overwriting any
    /// previous content with the same name.
    pub fn uv_put(&self, name: &str, data: &[u8]) -> Result<(), FossilError> {
        use std::io::Write as _;
        // `fossil uv add` reads the content from a file on disk, so stage the
        // data in a temporary file first.
        let mut temp = tempfile::NamedTempFile::new().map_err(FossilError::Spawn)?;
        temp.write_all(data).map_err(FossilError::Spawn)?;
        temp.flush().map_err(FossilError::Spawn)?;
        let temp_path = temp.path().to_string_lossy().into_owned();
        self.capture(&["uv", "add", &temp_path, "--as", name])?;
        Ok(())
    }

    /// Reads the unversioned content stored under `name`, or `None` if there is
    /// no such object.
    pub fn uv_get(&self, name: &str) -> Result<Option<Vec<u8>>, FossilError> {
        if !self.uv_exists(name)? {
            return Ok(None);
        }
        let output = self.capture(&["uv", "cat", name])?;
        Ok(Some(output.stdout))
    }

    /// Returns whether unversioned content named `name` exists.
    pub fn uv_exists(&self, name: &str) -> Result<bool, FossilError> {
        // `uv ls --glob <name>` prints matching names, one per line. The names
        // we use contain no glob metacharacters, so an exact line match is a
        // reliable existence check.
        let output = self.capture(&["uv", "ls", "--glob", name])?;
        let listing = String::from_utf8_lossy(&output.stdout);
        Ok(listing.lines().any(|line| line.trim() == name))
    }

    /// Runs an arbitrary `fossil` command against this repository, inheriting
    /// the parent's stdio. Returns the process exit code.
    pub fn run_passthrough<I, S>(&self, args: I) -> Result<i32, FossilError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let status = Command::new(fossil_bin())
            .args(args)
            .arg("-R")
            .arg(&self.repo_file)
            .status()
            .map_err(FossilError::Spawn)?;
        Ok(status.code().unwrap_or(1))
    }
}

/// Runs `fossil <args>`, capturing stdout/stderr, optionally in `cwd`.
fn run_fossil(args: &[&str], cwd: Option<&Path>) -> Result<Output, FossilError> {
    let mut command = Command::new(fossil_bin());
    command.args(args).stdin(Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command.output().map_err(FossilError::Spawn)?;
    if !output.status.success() {
        return Err(FossilError::Command {
            args: args.iter().map(|s| s.to_string()).collect(),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output)
}

/// Runs an arbitrary `fossil` command with no specific repository, inheriting
/// the parent's stdio. Used for project-level commands like `fossil new`.
pub fn run_passthrough_global<I, S>(args: I) -> Result<i32, FossilError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let status = Command::new(fossil_bin())
        .args(args)
        .status()
        .map_err(FossilError::Spawn)?;
    Ok(status.code().unwrap_or(1))
}
