//! CLI extensions: the `fossil` subcommand and its dispatch.
//!
//! These follow the precedent of jj's built-in `jj git` commands (in
//! particular `jj git init`). The subcommand is registered onto the standard
//! `jj` command set with `CliRunner::add_subcommand`.

use std::io::Write as _;

use jj_lib::backend::Backend;
use jj_lib::backend::BackendInitError;
use jj_lib::file_util;
use jj_lib::repo::BackendInitializer;
use jj_lib::signing::Signer;
use jj_lib::workspace::Workspace;

use jj_cli::cli_util::CommandHelper;
use jj_cli::command_error::CommandError;
use jj_cli::command_error::cli_error;
use jj_cli::command_error::user_error;
use jj_cli::command_error::user_error_with_message;
use jj_cli::ui::Ui;

use crate::backend::FossilBackend;
use crate::fossil;
use crate::fossil::Fossil;

const REPO_FILE_NAME: &str = "objects.fossil";

// Top-level wrapper so that `add_subcommand` registers a single `fossil`
// command with nested subcommands.
#[derive(clap::Subcommand, Clone, Debug)]
pub enum FossilCommand {
    /// Commands for the Fossil backend
    Fossil(FossilArgs),
}

#[derive(clap::Args, Clone, Debug)]
pub struct FossilArgs {
    #[command(subcommand)]
    pub command: FossilSubcommand,
}

#[derive(clap::Subcommand, Clone, Debug)]
pub enum FossilSubcommand {
    Init(FossilInitArgs),
    /// Run the underlying `fossil` binary.
    ///
    /// If invoked inside a Fossil-backed jj repo, the command is pointed at the
    /// backing repository (via `-R`). Otherwise it runs as a plain `fossil`
    /// command, which is useful to start a project, e.g.
    /// `jj fossil new myproject.fossil`.
    #[command(external_subcommand)]
    Run(Vec<String>),
}

/// Create a new jj repo backed by Fossil.
#[derive(clap::Args, Clone, Debug)]
pub struct FossilInitArgs {
    /// The destination directory where the `jj` repo will be created.
    ///
    /// If the directory does not exist, it will be created. If no directory is
    /// given, the current directory is used. A backing Fossil repository is
    /// created at `$destination/.jj/repo/store/objects.fossil`.
    #[arg(default_value = ".", value_hint = clap::ValueHint::DirPath)]
    destination: String,
}

/// Dispatch entry point registered with `CliRunner::add_subcommand`.
pub async fn dispatch_fossil(
    ui: &mut Ui,
    command: &CommandHelper,
    cmd: FossilCommand,
) -> Result<(), CommandError> {
    let FossilCommand::Fossil(args) = cmd;
    match args.command {
        FossilSubcommand::Init(init_args) => cmd_fossil_init(ui, command, &init_args).await,
        FossilSubcommand::Run(fossil_args) => cmd_fossil_run(ui, command, &fossil_args),
    }
}

async fn cmd_fossil_init(
    ui: &mut Ui,
    command: &CommandHelper,
    args: &FossilInitArgs,
) -> Result<(), CommandError> {
    if command.global_args().at_operation.is_some() {
        return Err(cli_error("--at-op is not respected"));
    }
    let cwd = command.cwd();
    let wc_path = cwd.join(&args.destination);
    let wc_path = file_util::create_or_reuse_dir(&wc_path)
        .and_then(|()| dunce::canonicalize(&wc_path))
        .map_err(|e| user_error_with_message("Failed to create workspace", e))?;

    let (settings, _config_env) = command.settings_for_new_workspace(ui, &wc_path)?;
    let signer = Signer::from_settings(&settings)
        .map_err(|e| user_error_with_message("Failed to load signer", e))?;

    let backend_initializer: &BackendInitializer = &|_settings, store_path| {
        let backend = FossilBackend::init(store_path).map_err(|e| BackendInitError(e.into()))?;
        Ok(Box::new(backend) as Box<dyn Backend>)
    };
    Workspace::init_with_backend(&settings, &wc_path, backend_initializer, signer).await?;

    let relative_wc_path = file_util::relative_path(cwd, &wc_path);
    writeln!(
        ui.status(),
        r#"Initialized Fossil-backed repo in "{}""#,
        relative_wc_path.display()
    )?;
    Ok(())
}

fn cmd_fossil_run(
    _ui: &mut Ui,
    command: &CommandHelper,
    args: &[String],
) -> Result<(), CommandError> {
    // If we're inside a jj repo whose store has a backing Fossil repository,
    // point `fossil` at it. Otherwise run `fossil` directly so that
    // project-bootstrapping commands like `fossil new` still work.
    let backing_repo = command
        .workspace_loader()
        .ok()
        .map(|loader| loader.repo_path().join("store").join(REPO_FILE_NAME))
        .filter(|path| path.exists());

    let exit_code = match backing_repo {
        Some(repo_file) => Fossil::new(repo_file).run_passthrough(args),
        None => fossil::run_passthrough_global(args),
    }
    .map_err(|e| user_error(e.to_string()))?;

    if exit_code != 0 {
        return Err(user_error(format!("fossil exited with status {exit_code}")));
    }
    Ok(())
}
