use std::fs;
use std::io::{stdin, stdout, Write};
use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use std::time::{Duration, Instant};

use crate::commands::deadman::{self, Confirmation, Deadman};
use crate::commands::import::{import_over, import_settings_for, Imported};
use crate::commands::reset_into::Then;
use crate::commands::wait::Patience;
use crate::commands::{download, preflight, reset_into, settle, wait};
use crate::report;
use crate::session::{connect, contents_of, SessionSettings};

pub struct ApplySettings {
    pub name: String,
    pub prefix: PathBuf,
    pub rest: PathBuf,
    pub checked_against: PathBuf,
    pub record_into: PathBuf,
    /// What to run to read the router, whole enough to paste. Its own command
    /// rather than an action of this one, because this one is built from a
    /// configuration and reading the router must not be.
    pub download_with: String,
    /// What to run, with the verbose export just recorded, to say which commands
    /// of the configuration the router does not have.
    pub postflight_with: PathBuf,
    /// This deployment, spelled out: the program this is reached through adds
    /// flags of its own before anything a person types, so an action of it is
    /// not something you can ask for by naming the program.
    pub invocation: String,
    pub asking: Asking,
    pub staleness: Staleness,
    pub deadman: Deadman,
}

pub enum Asking {
    Ask,
    AlreadyAnswered,
}

/// Whether to stop on a router that is not the one the checks read.
/// What the checks take from the record is which words this router's RouterOS
/// accepts, and the router answers that itself before anything is changed.
/// What the gate adds is that nobody's change to the router is thrown away
/// unread, which is what forcing it is for after a deployment that stopped:
/// the router is then in a state nobody wants kept.
pub enum Staleness {
    Refuse,
    Ignore,
}

/// A missing file is not an empty one: reading it as empty would deploy half a
/// configuration and call it done.
enum Half {
    Missing,
    Empty,
    HasContent,
}

/// `/import` compiles a whole file before running any of it, so one RouterOS
/// cannot compile leaves a reset router with nothing. Hence two halves: the
/// reset is paired with the prefix, and the rest is imported after it, where
/// being refused costs the firewall and NAT but not the way back in.
/// The router imports both by itself, because once it has been told to reset
/// nothing here can be relied on to still be there for the second.
pub fn command(
    session_settings: SessionSettings,
    apply_settings: ApplySettings,
) -> Result<(), ssh2::Error> {
    // A deployment that has already run cannot be told to run somewhere else.
    if !apply_settings.record_into.is_dir() {
        report::problem(&format!(
            "There is no {} here to record this in.",
            apply_settings.record_into.display()
        ));
        report::detail("Run this from the directory that holds it.");
        exit(1);
    }

    report::step(&format!(
        "applying {}'s configuration to {}@{}",
        apply_settings.name, session_settings.username, session_settings.router_address
    ));
    report::detail(&format!("prefix: {}", apply_settings.prefix.display()));
    report::detail(&format!("rest: {}", apply_settings.rest.display()));

    // Before the router is touched: a deployment that skipped it would reset
    // the router into the other half and call it done.
    let then = match half_at(&apply_settings.rest) {
        Half::Missing => report::fatal(
            &format!("There is no {}.", apply_settings.rest.display()),
            &format!("Nothing was applied to {}.", apply_settings.name),
        ),
        Half::Empty => Then::Nothing,
        Half::HasContent => Then::Import(apply_settings.rest.clone()),
    };

    let forced = format!("{} --force", apply_settings.invocation);

    match apply_settings.staleness {
        Staleness::Ignore => report::step("not checking the router is the one the checks read"),
        Staleness::Refuse => {
            report::step("checking the router is the one the checks read");
            let live = {
                let session = connect(session_settings.clone())?;
                download::fetch_export(&session, "/export verbose")
                    .unwrap_or_else(|complaint| report::fatal("Could not read the router.", &complaint))
            };
            // A router changed since the checks read it is one they answer
            // nothing for.
            let checked = contents_of(&apply_settings.checked_against);
            if live != checked {
                report::problem(&format!("{} is not the router these checks read.", apply_settings.name));
                report::detail(&format!(
                    "If a deployment left it like this, deploy it again anyway: {}",
                    forced
                ));
                report::detail(&format!(
                    "If somebody changed it, download it, then build this again: {}",
                    apply_settings.download_with
                ));
                exit(1);
            }
            report::good(&format!("matches {}", apply_settings.checked_against.display()));
        }
    }

    // Before anything is changed, because a refused prefix is a reset router
    // with nothing on it, and a refused rest is one with no firewall or NAT.
    // The checks cannot rule either out: what they read is an export, which
    // only has the words the router already uses, and a vm, which may run
    // another RouterOS.
    report::step("asking the router whether it can compile both halves");
    for half in [&apply_settings.prefix, &apply_settings.rest] {
        if let Half::HasContent = half_at(half) {
            if !preflight::preflight(session_settings.clone(), half)? {
                report::detail(&format!("Nothing was applied to {}.", apply_settings.name));
                exit(1);
            }
        }
    }

    match apply_settings.asking {
        Asking::AlreadyAnswered => (),
        Asking::Ask => {
            if !confirmed(&apply_settings.name) {
                report::detail("Not applying it.");
                return Ok(());
            }
        }
    }

    // Everything from here on can stop at any point, and the router finishes
    // the deployment by itself whenever it does: what is left is waiting for
    // it, and reading what it became.
    let stopped = format!(
        "Whatever it says, deploying it again resets it into the whole configuration: {}",
        forced
    );

    report::step(match then {
        Then::Nothing => "resetting into the prefix, with no rest to import after it",
        Then::Import(_) => "resetting into the prefix, for the router to import the rest after it",
    });
    reset_into::command_with(
        session_settings.clone(),
        reset_into::reset_into_then_settings_for(
            &apply_settings.prefix,
            then.clone(),
            apply_settings.deadman,
        ),
    )?;
    // The router is seen to have reset only once it answers, after its window
    // started.
    let watch = watch_from_now(apply_settings.deadman);
    let patience = watch.patience();

    report::step(&format!(
        "connecting to {} and running :put ready until it answers",
        session_settings.router_address
    ));
    if let Err(complaint) = wait::wait_for(session_settings.clone(), patience) {
        not_confirmed(&apply_settings.name, &format!("It did not answer in time: {}", complaint));
    }

    if let Then::Import(_) = then {
        report::step("waiting for the router to have imported the rest");
        if let Err(complaint) =
            wait::wait_for_file_gone(&session_settings, reset_into::THEN_FILENAME, patience)
        {
            report::problem(&format!("{} has not finished importing.", apply_settings.name));
            report::detail(&complaint);
            report::detail("Its log says which line stopped it: /log print where topics~\"script\"");
            match apply_settings.deadman {
                Deadman::Off => report::detail(&stopped),
                Deadman::Within(_) => report::detail(ROLLS_BACK),
            }
            exit(1);
        }
    }

    confirm(&session_settings, &apply_settings.name, watch);

    // Reading it back sooner records a router half way through coming up.
    report::step("reading /export until it has no error comments");
    settle::settle_for(session_settings.clone())?;

    // Not into the record until the post-flight passes: the next build's
    // checks read the record, and they refuse a configuration over a router
    // that does not have it, which is the one the next deployment needs.
    let attempt = attempt_directory(&apply_settings.name);
    report::step(&format!("reading the router into {}", attempt.display()));
    let downloaded = download::download_into(&attempt);
    let export = downloaded.verbose_output_file.clone();
    download::command_with(session_settings, downloaded)?;

    report::step("looking up every command of the configuration in what was read");
    let looked_up = match Command::new(&apply_settings.postflight_with).arg(&export).status() {
        Ok(status) => status.success(),
        Err(complaint) => report::fatal(
            &format!("Could not run {}.", apply_settings.postflight_with.display()),
            &complaint.to_string(),
        ),
    };
    if !looked_up {
        report::problem(&format!(
            "{} has been changed, and is not what its configuration says.",
            apply_settings.name
        ));
        report::detail(&format!(
            "{} is left as it was. What the router is now is in {}.",
            apply_settings.record_into.display(),
            attempt.display()
        ));
        report::detail(&stopped);
        exit(1);
    }

    report::step(&format!("recording into {}", apply_settings.record_into.display()));
    download::copy_record(&attempt, &apply_settings.record_into);
    if let Err(complaint) = fs::remove_dir_all(&attempt) {
        report::warn(&format!("Could not remove {}: {}", attempt.display(), complaint));
    }
    report::good("recorded");
    Ok(())
}

/// The second half onto the router as it is, which is what a deployment that
/// stopped half way needs, and which can lock you out as well as a reset can.
pub fn import_rest(
    session_settings: SessionSettings,
    name: &str,
    rest: &Path,
    deadman: Deadman,
) -> Result<(), ssh2::Error> {
    let session = connect(session_settings.clone())?;
    if let Deadman::Within(window) = deadman {
        report::step("arming the router to roll back unless it is confirmed");
        if let Err(complaint) = deadman::arm(&session, deadman) {
            report::fatal("Could not arm the router to roll back.", &complaint)
        }
        // A rule that drops this connection leaves the import waiting on a
        // router that will not answer it, and that has rolled back by the
        // time this gives up.
        session.set_timeout(window.as_millis() as u32);
    }
    let watch = watch_from_now(deadman);
    report::step("importing the rest");
    match import_over(&session, import_settings_for(rest)) {
        Imported::Done => (),
        Imported::Refused => match deadman {
            Deadman::Off => exit(1),
            Deadman::Within(_) => not_confirmed(name, "It refused the file, part way through."),
        },
        Imported::Lost(complaint) => match deadman {
            Deadman::Off => report::fatal("Lost the router while it was importing.", &complaint),
            // It may yet let itself be confirmed, and if not, this says why.
            Deadman::Within(_) => {
                report::detail(&format!("lost the router while it was importing: {}", complaint))
            }
        },
    }
    confirm(&session_settings, name, watch);
    Ok(())
}

/// What is left to do about a router told to roll itself back.
#[derive(Clone, Copy)]
enum Watch {
    Unarmed,
    /// Given up on at `deadline`, after the router has given up on whatever
    /// deployed it.
    Armed { window: Duration, deadline: Instant },
}

/// From now, which has to be after the router's window started.
fn watch_from_now(deadman: Deadman) -> Watch {
    match deadman {
        Deadman::Off => Watch::Unarmed,
        Deadman::Within(window) => Watch::Armed {
            window,
            deadline: Instant::now() + window + deadman::GRACE,
        },
    }
}

impl Watch {
    fn patience(self) -> Patience {
        match self {
            Watch::Unarmed => Patience::Forever,
            Watch::Armed { deadline, .. } => Patience::Until(deadline),
        }
    }
}

fn confirm(session_settings: &SessionSettings, name: &str, watch: Watch) {
    let (window, deadline) = match watch {
        Watch::Unarmed => return,
        Watch::Armed { window, deadline } => (window, deadline),
    };
    report::step("confirming the router can be reached, so that it does not roll back");
    match deadman::confirm(session_settings, window, deadline) {
        Confirmation::Confirmed => report::good("confirmed"),
        Confirmation::RolledBack => not_confirmed(
            name,
            "It came back without what would have rolled it back, which is what rolling back does.",
        ),
        Confirmation::TooLate(left) => not_confirmed(
            name,
            &format!(
                "It was reached with {} left, too late to tell it not to.",
                written_seconds(left)
            ),
        ),
        Confirmation::Unreachable(complaint) => {
            not_confirmed(name, &format!("It could not be reached in time: {}", complaint))
        }
    }
}

fn written_seconds(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{} second{}", seconds, report::plural(seconds as usize))
}

const ROLLS_BACK: &str =
    "Nothing confirmed it, so it rolls back to the configuration it had before this deployment.";

/// Its record is left alone, which is what the router goes back to.
fn not_confirmed(name: &str, why: &str) -> ! {
    report::problem(&format!("{} was not confirmed.", name));
    report::detail(why);
    report::detail(ROLLS_BACK);
    exit(1)
}

/// Outside the record, so that a deployment that stops leaves nothing in it,
/// and one per run, so two never read into the same one.
fn attempt_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "declarative-routeros-{}-{}",
        name,
        std::process::id()
    ));
    if let Err(complaint) = fs::create_dir_all(&directory) {
        report::fatal(
            &format!("Could not make {}.", directory.display()),
            &complaint.to_string(),
        )
    }
    directory
}

fn half_at(path: &Path) -> Half {
    match fs::metadata(path) {
        Err(_) => Half::Missing,
        Ok(file) if file.len() == 0 => Half::Empty,
        Ok(_) => Half::HasContent,
    }
}

fn confirmed(name: &str) -> bool {
    print!("Apply it to {}? [y/N] ", name);
    stdout().flush().unwrap();
    let mut answer = String::new();
    if stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}
