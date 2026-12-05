use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use clap::{Args, Subcommand};
use serde::Deserialize;

use crate::commands::deadman::Deadman;
use crate::commands::{apply, download};
use crate::report;
use crate::session::{contents_of, SessionSettings};

#[derive(Debug, Clone, Args)]
pub struct RouterFlags {
    /// Everything about one router, as the flake that built this wrote it
    #[arg(long)]
    settings: PathBuf,
    #[command(subcommand)]
    action: Option<Action>,
    /// Do not ask before applying
    #[arg(long)]
    yes: bool,
    /// Apply it to a router that is not the one the checks read, as one a
    /// deployment stopped half way through is not
    #[arg(long)]
    force: bool,
}

/// Applying is the default; the other two are what a stopped deployment needs.
#[derive(Debug, Clone, Subcommand)]
enum Action {
    /// Reset into the half that gets you back in, then import the other half
    Apply,
    /// Read what the router says about itself into the record the checks read
    Download,
    /// Import the second half onto the router as it is, without resetting it
    ImportRest,
}

/// Written by nix: all of it is known when the deployment is built.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Router {
    name: String,
    username: String,
    address: IpAddr,
    port: u16,
    prefix: PathBuf,
    rest: PathBuf,
    checked_against: PathBuf,
    record_into: PathBuf,
    /// A command, not a path to run through this one: what reads the router is
    /// built from no configuration, so it is there to be named even when this
    /// is pointing at a router the checks no longer answer for.
    download_with: String,
    /// Built from the configuration, which the post-flight compares the record
    /// with.
    postflight_with: PathBuf,
    /// Seconds the router waits to be confirmed reachable before it rolls
    /// itself back, or nothing to deploy without that.
    confirm_within: Option<u64>,
}

pub fn command(flags: RouterFlags) -> Result<(), ssh2::Error> {
    let router: Router = match serde_json::from_slice(&contents_of(&flags.settings)) {
        Ok(router) => router,
        Err(complaint) => report::fatal(
            &format!("Could not read {}.", flags.settings.display()),
            &complaint.to_string(),
        ),
    };
    let session = SessionSettings {
        username: router.username.clone(),
        router_address: SocketAddr::new(router.address, router.port),
    };
    // Spelled out rather than taken from argv0: what a flake builds is this
    // program with these flags already on it, so the program on its own is not
    // a command that names a router.
    let invocation = format!(
        "{} router --settings {}",
        report::this_command(),
        flags.settings.display()
    );
    let deadman = Deadman::from_seconds(router.confirm_within).unwrap_or_else(|complaint| {
        report::fatal(&format!("Could not read {}.", flags.settings.display()), &complaint)
    });
    match flags.action.unwrap_or(Action::Apply) {
        Action::Apply => apply::command(
            session,
            apply::ApplySettings {
                name: router.name,
                prefix: router.prefix,
                rest: router.rest,
                checked_against: router.checked_against,
                record_into: router.record_into,
                download_with: router.download_with,
                postflight_with: router.postflight_with,
                invocation,
                asking: if flags.yes {
                    apply::Asking::AlreadyAnswered
                } else {
                    apply::Asking::Ask
                },
                staleness: if flags.force {
                    apply::Staleness::Ignore
                } else {
                    apply::Staleness::Refuse
                },
                deadman,
            },
        ),
        Action::Download => {
            download::command_with(session, download::download_into(&router.record_into))
        }
        Action::ImportRest => apply::import_rest(session, &router.name, &router.rest, deadman),
    }
}

