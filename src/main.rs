//! `jj-fossil`: a build of the jj CLI with a Fossil commit backend and a
//! `fossil` subcommand.

use jj_cli::cli_util::CliRunner;
use jj_lib::backend::Backend;
use jj_lib::repo::StoreFactories;

use jj_fossil::backend::FossilBackend;
use jj_fossil::cli::dispatch_fossil;
use jj_fossil::cli::FossilCommand;

fn main() -> std::process::ExitCode {
    let mut store_factories = StoreFactories::empty();
    store_factories.add_backend(
        FossilBackend::name(),
        Box::new(|_settings, store_path| {
            Ok(Box::new(FossilBackend::load(store_path)) as Box<dyn Backend>)
        }),
    );

    CliRunner::init()
        .version(env!("CARGO_PKG_VERSION"))
        .add_store_factories(store_factories)
        .add_subcommand::<FossilCommand, _>(dispatch_fossil)
        .run()
        .into()
}
