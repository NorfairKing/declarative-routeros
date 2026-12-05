use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::{Duration, Instant};

use clap::Args;
use ssh2::Session;
use tracing::debug;

use crate::commands::deadman::{self, Deadman};
use crate::commands::preflight::preflight;
use crate::commands::wait;
use crate::report;
use crate::session::{combine_to_session_settings, connect, contents_of, upload, SessionFlags, SessionSettings};

#[derive(Debug, Clone, Args)]
pub struct ResetIntoFlags {
    #[command(flatten)]
    session: SessionFlags,
    #[arg()]
    script_file: PathBuf,
}

pub struct ResetIntoSettings {
    script_file: PathBuf,
    then: Then,
    deadman: Deadman,
}

/// What the router imports by itself once it has run the script it was reset
/// into.
#[derive(Clone)]
pub enum Then {
    Nothing,
    Import(PathBuf),
}

pub fn reset_into_settings_for(script_file: &Path) -> ResetIntoSettings {
    ResetIntoSettings {
        script_file: script_file.to_path_buf(),
        then: Then::Nothing,
        deadman: Deadman::Off,
    }
}

pub fn reset_into_then_settings_for(
    script_file: &Path,
    then: Then,
    deadman: Deadman,
) -> ResetIntoSettings {
    ResetIntoSettings {
        script_file: script_file.to_path_buf(),
        then,
        deadman,
    }
}

pub fn command(flags: ResetIntoFlags) -> Result<(), ssh2::Error> {
    let session_settings = combine_to_session_settings(flags.session);
    // A file the router refuses after the reset leaves it with nothing on it.
    if !preflight(session_settings.clone(), &flags.script_file)? {
        exit(1)
    }
    command_with(session_settings, reset_into_settings_for(&flags.script_file))
}

pub fn command_with(
    session_settings: SessionSettings,
    reset_into_settings: ResetIntoSettings,
) -> Result<(), ssh2::Error> {
    let session = connect(session_settings.clone())?;
    let uptime_before = wait::uptime_over(&session).unwrap_or_else(|complaint| {
        report::fatal("Could not read the router's uptime.", &complaint)
    });
    let asked_at = Instant::now();
    reset_into(reset_into_settings, session)?;
    report::detail("waiting for the router to have reset");
    wait::wait_for_reset(&session_settings, uptime_before, asked_at);
    Ok(())
}

const REMOTE_FILENAME: &str = "declarative-routeros-script.rsc";

const PREFIX_FILENAME: &str = "declarative-routeros-prefix.rsc";

/// Removed by the router once it has imported it, which is how whatever is
/// waiting for the router tells a router that has finished from one that is
/// still importing.
pub const THEN_FILENAME: &str = "declarative-routeros-then.rsc";

const RESET_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

fn reset_into(reset_into_settings: ResetIntoSettings, session: Session) -> Result<(), ssh2::Error> {
    let remote_filename = Path::new(REMOTE_FILENAME);
    let arming = deadman::arming(reset_into_settings.deadman);
    // Before the reset, which leaves nothing to roll back to.
    if arming.is_some() {
        deadman::save_backup(&session).unwrap_or_else(|complaint| {
            report::fatal("Could not save what the router is to roll back to.", &complaint)
        });
    }
    match (&reset_into_settings.then, arming) {
        (Then::Nothing, None) => upload(
            &session,
            remote_filename,
            &contents_of(&reset_into_settings.script_file),
        )?,
        // On the router rather than from here, because whatever deploys it can
        // go away at any moment after the reset, and the router drops the
        // connection that told it to reset whenever it likes.
        // Files survive a reset, so both are there for the router to read
        // when it comes back up.
        // Two imports rather than one file, because /import compiles a whole
        // file before running any of it: one word the router refuses in the
        // second must not cost it the first.
        // A script stops at the first command that fails, so a router that
        // could not import the first never imports the second onto it.
        // Armed before either import, so that a router that stops at any line
        // of either rolls back too.
        (then, arming) => {
            upload(
                &session,
                Path::new(PREFIX_FILENAME),
                &contents_of(&reset_into_settings.script_file),
            )?;
            if let Then::Import(then) = then {
                upload(&session, Path::new(THEN_FILENAME), &contents_of(then))?;
            }
            upload(&session, remote_filename, chained_script(arming, then).as_bytes())?;
        }
    }
    reset_into_configuration(session, remote_filename)
}

fn chained_script(arming: Option<String>, then: &Then) -> String {
    let importing_then = match then {
        Then::Nothing => vec![],
        Then::Import(_) => vec![
            format!("/import file-name={}", THEN_FILENAME),
            format!("/file remove [find name=\"{}\"]", THEN_FILENAME),
        ],
    };
    arming
        .into_iter()
        .chain([format!("/import file-name={}", PREFIX_FILENAME)])
        .chain(importing_then)
        .map(|line| format!("{}\n", line))
        .collect()
}

fn reset_into_configuration(session: Session, remote_filename: &Path) -> Result<(), ssh2::Error> {
    let mut channel = session.channel_session()?;
    let reset_command = format!(
        "/system reset-configuration keep-users=yes no-defaults=yes run-after-reset={}",
        remote_filename.display()
    );
    report::detail(&format!("running: {}", reset_command));
    // A router that goes down before it closes the channel could otherwise
    // keep this waiting forever.
    session.set_timeout(RESET_ANSWER_TIMEOUT.as_millis() as u32);
    channel.exec(&reset_command)?;
    let mut answer = String::new();
    // Before the channel has closed, the exit status is 0 whatever the command
    // did.
    let closed = channel
        .read_to_string(&mut answer)
        .map_err(|complaint| complaint.to_string())
        .and_then(|_| channel.wait_close().map_err(|complaint| complaint.to_string()));
    match closed {
        // A router that is resetting drops this connection, and one that never
        // got the command does not reboot: its uptime is what says which.
        Err(complaint) => {
            report::detail(&format!(
                "the router dropped the connection that told it to reset: {}",
                complaint
            ));
            Ok(())
        }
        Ok(()) => {
            let exit_status = channel.exit_status()?;
            debug!("Exit code: {}", exit_status);
            // A router that refused the reset keeps its configuration, and
            // waiting for it to reboot would wait for nothing.
            if exit_status != 0 {
                report::fatal(
                    "The router refused to reset.",
                    &format!("Exit code {}: {}", exit_status, answer.trim()),
                );
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_router_removes_what_it_imports_second_only_after_importing_it() {
        assert_eq!(
            chained_script(None, &Then::Import(PathBuf::from("rest.rsc"))),
            "/import file-name=declarative-routeros-prefix.rsc\n\
             /import file-name=declarative-routeros-then.rsc\n\
             /file remove [find name=\"declarative-routeros-then.rsc\"]\n"
        );
    }

    #[test]
    fn the_router_is_armed_before_it_imports_anything() {
        assert_eq!(
            chained_script(Some("arm".to_string()), &Then::Nothing),
            "arm\n/import file-name=declarative-routeros-prefix.rsc\n"
        );
    }
}
