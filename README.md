# jj-fossil

A [Jujutsu](https://github.com/jj-vcs/jj) (jj) commit backend built on top of
the [Fossil](https://fossil-scm.org/) version control system, plus a `jj fossil`
subcommand for driving the underlying `fossil` binary.

This mirrors how jj supports Git: jj-lib defines a `Backend` trait for the
lowest-level object storage, and a backend implementation maps jj's
content-addressed objects (commits, trees, files, symlinks) onto another
system's storage. Here that system is Fossil.

## How it works

`jj-fossil` is the standard jj CLI (via `jj-cli`'s `CliRunner`) with two
additions wired in `src/main.rs`:

1. A `StoreFactories` entry registering the `fossil` commit backend, so jj can
   load a repo whose `.jj/repo/store/type` file contains `fossil`.
2. A `fossil` subcommand registered with `CliRunner::add_subcommand`.

### The backend (`src/backend.rs`)

`FossilBackend` implements `jj_lib::backend::Backend`. It follows jj's own
`SimpleBackend` closely:

- Objects are content-addressed with BLAKE2b (commit ids are 64 bytes, change
  ids 16 bytes, matching `SimpleBackend`).
- Commits and trees are serialized with the exact same protobuf schema jj uses
  internally (`jj_lib::protos::simple_store`), so the empty-tree id and on-disk
  encoding are identical to the simple backend.

The difference is **where** objects live. Instead of loose files, each object is
stored as Fossil [unversioned content](https://fossil-scm.org/home/doc/trunk/www/unvers.wiki)
inside a real Fossil repository at `.jj/repo/store/objects.fossil`:

| jj object | unversioned name      |
|-----------|-----------------------|
| file      | `files/<hex>`         |
| symlink   | `symlinks/<hex>`      |
| tree      | `trees/<hex>`         |
| commit    | `commits/<hex>`       |

Unversioned content is a natural fit: it is a set of named blobs that lives in a
Fossil repository and is carried by Fossil's sync protocol, so the jj object
store can be pushed/pulled with `fossil sync` like any other Fossil repo.

Reads and writes shell out to the `fossil` binary (`fossil uv cat`, `fossil uv
add --as`, `fossil uv ls`), since there is no Fossil library for Rust. This is
analogous to jj's Git backend talking to a Git repository, just over the CLI.

Copy/rename tracking is reported as `Unsupported` (same as `SimpleBackend`).

### The `fossil` subcommand (`src/cli.rs`)

- `jj fossil init [DIR]` — create a new jj repo backed by Fossil (the analogue
  of `jj git init`). It creates the backing `objects.fossil` repository.
- `jj fossil <ARGS...>` — passthrough to the `fossil` binary. Inside a
  Fossil-backed jj repo, the backing repository is passed via `-R`, so e.g.
  `jj fossil uv ls` lists the stored objects and `jj fossil sync` syncs them.
  Outside a repo it runs `fossil` directly, which is handy to start a project,
  e.g. `jj fossil new myproject.fossil`.

## Usage

```console
$ cargo build
$ ./target/debug/jj-fossil fossil init myrepo
Initialized Fossil-backed repo in "myrepo"
$ cd myrepo
$ echo hello > greeting.txt
$ jj-fossil describe -m "first commit"
$ jj-fossil log
$ jj-fossil fossil uv ls          # objects stored in Fossil
commits/...
trees/...
files/...
```

The `fossil` binary path can be overridden with the `JJ_FOSSIL` environment
variable.

## Tests

```console
$ cargo test
```

- `tests/backend_roundtrip.rs` exercises the `Backend` trait methods directly.
- `tests/fossil_workflow.rs` drives the real `jj-fossil` and `fossil` binaries
  through a whole project lifecycle — create the project, add issues (Fossil
  tickets), do some work (jj commits) — and at each step confirms that **raw
  `fossil` commands see what `jj-fossil` did**: the tickets, the file contents,
  and every jj commit id present as an unversioned object. It also adds an
  issue with raw `fossil` and confirms `jj fossil` sees it, since both share one
  repository.

Both are skipped automatically if `fossil` is not on `$PATH`.

## Limitations / future work

- Every object access spawns a `fossil` process (and locks the SQLite repo), so
  this is correct but not fast. A future version could talk to Fossil's SQLite
  database directly or batch operations.
- No copy/rename tracking.
- Objects are stored as unversioned content rather than as native Fossil
  check-ins; a richer integration could map jj commits onto Fossil check-ins.
