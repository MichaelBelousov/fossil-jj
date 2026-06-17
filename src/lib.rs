//! A Jujutsu (jj) commit backend on top of the Fossil version control system.
//!
//! This crate provides:
//!
//! - [`backend::FossilBackend`], an implementation of jj's
//!   [`jj_lib::backend::Backend`] trait that stores commits, trees, files and
//!   symlinks inside a Fossil repository as unversioned content.
//! - [`cli`], the `jj fossil` subcommand (including `jj fossil init` and a
//!   passthrough to the underlying `fossil` binary).
//! - [`fossil`], a thin wrapper around the `fossil` executable.
//!
//! The design mirrors jj's built-in Git backend support.

pub mod backend;
pub mod cli;
pub mod fossil;
