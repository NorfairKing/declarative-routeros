use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::commands::wait;
use crate::report;
use crate::session::{try_capture_command_remotely, try_probe, SessionSettings};

/// A deployment can leave a router that nothing can reach, and nothing the
/// checks read can say so beforehand.
/// So the router is told to roll itself back unless whatever deployed it
/// reaches it in time to say not to.
#[derive(Clone, Copy)]
pub enum Deadman {
    Off,
    Within(Duration),
}

impl Deadman {
    /// A window no longer than the margin is one nothing can confirm in, and
    /// every deployment would roll back.
    pub fn from_seconds(seconds: Option<u64>) -> Result<Deadman, String> {
        match seconds {
            None => Ok(Deadman::Off),
            Some(seconds) if Duration::from_secs(seconds) > MARGIN => {
                Ok(Deadman::Within(Duration::from_secs(seconds)))
            }
            Some(seconds) => Err(format!(
                "{} seconds to confirm a router in is too short: confirming it stops {} seconds before its deadline",
                seconds,
                MARGIN.as_secs()
            )),
        }
    }
}

/// What the router is told to do, and what confirming it undoes.
/// A scheduler entry is part of the configuration, so rolling back removes it
/// along with everything else, and the configuration a deployment records
/// never has it.
const ENTRY: &str = "declarative-routeros-deadman";

/// Files survive a reset, and a backup is the only thing RouterOS restores the
/// whole of, users and all.
const BACKUP: &str = "declarative-routeros-rollback";

fn backup_file() -> String {
    format!("{}.backup", BACKUP)
}

/// How close to the router's own deadline confirming it stops being safe: the
/// router could already be loading the backup.
pub const MARGIN: Duration = Duration::from_secs(30);

/// What whatever deployed the router allows on top of the window for the
/// router to come back after rolling back, so that it can say which happened.
pub const GRACE: Duration = Duration::from_secs(5 * 60);

/// Before anything is changed, so there is something to roll back to.
pub fn save_backup(session: &ssh2::Session) -> Result<(), String> {
    try_capture_command_remotely(
        session,
        &format!("/system backup save name={} dont-encrypt=yes", BACKUP),
    )?;
    // Arming a router without one would roll it back into nothing.
    let answer = try_capture_command_remotely(
        session,
        &format!(":put [:len [/file find name=\"{}\"]]", backup_file()),
    )?;
    match answer.trim() {
        "1" => Ok(()),
        other => Err(format!(
            "the router said {:?} about {} after saving it",
            other,
            backup_file()
        )),
    }
}

/// One line, because it is both a line of the script a router runs after a
/// reset and a command run over ssh.
/// The timing is a `:delay`, which counts the router's uptime, rather than a
/// scheduler interval, which follows its clock: a router without a clock of
/// its own sets it over the network after it boots, and a scheduler interval
/// then fires early or hours late.
/// A `:delay` does not survive a reboot, so the entry starts it again on every
/// boot, and the window starts again with it.
/// The countdown writes down when it started, so whatever confirms the router
/// can tell how long it has left.
pub fn arming(deadman: Deadman) -> Option<String> {
    match deadman {
        Deadman::Off => None,
        Deadman::Within(window) => {
            let countdown = countdown(window);
            let quoted = quoted(&countdown);
            Some(
                [
                    format!("/system scheduler remove [find name={}]", ENTRY),
                    format!("/system scheduler add name={} start-time=startup on-event={}", ENTRY, quoted),
                    format!(":execute script={}", quoted),
                ]
                .join("; "),
            )
        }
    }
}

fn countdown(window: Duration) -> String {
    [
        format!(
            "/system scheduler set [find name={}] comment=[:tostr [/system resource get uptime]]",
            ENTRY
        ),
        format!(":delay {}s", window.as_secs()),
        format!(
            ":if ([:len [/system scheduler find name={}]] > 0) do={{ /system backup load name={} password=\"\" }}",
            ENTRY,
            backup_file()
        ),
    ]
    .join("; ")
}

/// A RouterOS string, which substitutes variables after a `$`.
fn quoted(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$");
    format!("\"{}\"", escaped)
}

pub fn arm(session: &ssh2::Session, deadman: Deadman) -> Result<(), String> {
    match arming(deadman) {
        None => Ok(()),
        Some(arming) => {
            save_backup(session)?;
            try_capture_command_remotely(session, &arming)?;
            // A router that refused it would be deployed onto unguarded, and
            // then look rolled back when it is confirmed.
            let answer = try_capture_command_remotely(
                session,
                &format!(":put [:len [/system scheduler find name={}]]", ENTRY),
            )?;
            match answer.trim() {
                "1" => Ok(()),
                other => Err(format!("the router said {:?} about {} after arming it", other, ENTRY)),
            }
        }
    }
}

pub enum Confirmation {
    Confirmed,
    /// Nothing to confirm: the router came back without the entry, which is
    /// what rolling back does.
    RolledBack,
    /// Too close to the router's deadline to tell it not to.
    TooLate(Duration),
    /// The router did not let itself be confirmed before the deadline.
    Unreachable(String),
}

/// Over a connection of its own, made after the deployment: that the router
/// lets one be made is what is being confirmed.
pub fn confirm(session_settings: &SessionSettings, window: Duration, deadline: Instant) -> Confirmation {
    let mut attempts = 1;
    loop {
        match try_confirm(session_settings, window) {
            Ok(confirmation) => return confirmation,
            Err(complaint) if Instant::now() > deadline => return Confirmation::Unreachable(complaint),
            Err(complaint) => {
                report::detail(&format!("attempt {}: {}", attempts, complaint));
                attempts += 1;
                sleep(Duration::from_secs(2));
            }
        }
    }
}

fn try_confirm(session_settings: &SessionSettings, window: Duration) -> Result<Confirmation, String> {
    let session = try_probe(session_settings)?;
    let question = format!(
        ":local entry [/system scheduler find name={}]; :if ([:len $entry] = 0) do={{ :put none }} else={{ :put ([/system scheduler get $entry comment] . \" \" . [/system resource get uptime]) }}",
        ENTRY
    );
    let answer = try_capture_command_remotely(&session, &question)?;
    let (armed_at, now) = match parse_armed(answer.trim())? {
        // The backup has everything on the router in it, unencrypted, and has
        // done what it was saved for.
        Armed::Not => {
            if let Err(complaint) = try_capture_command_remotely(
                &session,
                &format!("/file remove [find name=\"{}\"]", backup_file()),
            ) {
                report::warn(&format!("Could not remove {}: {}", backup_file(), complaint));
            }
            return Ok(Confirmation::RolledBack);
        }
        Armed::At { armed_at, now } => (armed_at, now),
    };
    let left = time_left(window, armed_at, now);
    if left < MARGIN {
        return Ok(Confirmation::TooLate(left));
    }
    let disarming = format!(
        "/system scheduler remove [find name={}]; /file remove [find name=\"{}\"]; :put [:len [/system scheduler find name={}]]",
        ENTRY,
        backup_file(),
        ENTRY
    );
    match try_capture_command_remotely(&session, &disarming)?.trim() {
        "0" => Ok(Confirmation::Confirmed),
        other => Err(format!("the router said {:?} about {} after removing it", other, ENTRY)),
    }
}

#[derive(Debug, PartialEq)]
enum Armed {
    Not,
    At { armed_at: Duration, now: Duration },
}

fn parse_armed(answer: &str) -> Result<Armed, String> {
    if answer == "none" {
        return Ok(Armed::Not);
    }
    let unexpected = || format!("the router said {:?} about {}", answer, ENTRY);
    match answer.split_whitespace().collect::<Vec<_>>().as_slice() {
        [armed_at, now] => Ok(Armed::At {
            armed_at: wait::parse_uptime(armed_at).ok_or_else(unexpected)?,
            now: wait::parse_uptime(now).ok_or_else(unexpected)?,
        }),
        // The entry is there before the countdown writes down when it
        // started, which is a moment to ask again after.
        [_now] => Err(format!("{} has not started counting down yet", ENTRY)),
        _ => Err(unexpected()),
    }
}

/// Saturating, because a router that has rebooted since it was armed has an
/// uptime from before the countdown it is now on.
fn time_left(window: Duration, armed_at: Duration, now: Duration) -> Duration {
    window.saturating_sub(now.saturating_sub(armed_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_window_nothing_could_confirm_in() {
        assert!(Deadman::from_seconds(Some(MARGIN.as_secs())).is_err());
        assert!(Deadman::from_seconds(Some(0)).is_err());
    }

    #[test]
    fn takes_a_window_longer_than_the_margin() {
        assert!(matches!(
            Deadman::from_seconds(Some(MARGIN.as_secs() + 1)),
            Ok(Deadman::Within(window)) if window == MARGIN + Duration::from_secs(1)
        ));
        assert!(matches!(Deadman::from_seconds(None), Ok(Deadman::Off)));
    }

    #[test]
    fn nothing_is_armed_when_it_is_off() {
        assert_eq!(arming(Deadman::Off), None);
    }

    #[test]
    fn arms_a_countdown_now_and_on_every_boot() {
        assert_eq!(
            arming(Deadman::Within(Duration::from_secs(300))),
            Some(
                "/system scheduler remove [find name=declarative-routeros-deadman]; \
                 /system scheduler add name=declarative-routeros-deadman start-time=startup on-event=\"/system scheduler set [find name=declarative-routeros-deadman] comment=[:tostr [/system resource get uptime]]; :delay 300s; :if ([:len [/system scheduler find name=declarative-routeros-deadman]] > 0) do={ /system backup load name=declarative-routeros-rollback.backup password=\\\"\\\" }\"; \
                 :execute script=\"/system scheduler set [find name=declarative-routeros-deadman] comment=[:tostr [/system resource get uptime]]; :delay 300s; :if ([:len [/system scheduler find name=declarative-routeros-deadman]] > 0) do={ /system backup load name=declarative-routeros-rollback.backup password=\\\"\\\" }\""
                    .to_string()
            )
        );
    }

    #[test]
    fn quotes_what_routeros_would_read_as_its_own() {
        assert_eq!(quoted("a \"b\" $c \\d"), "\"a \\\"b\\\" \\$c \\\\d\"");
    }

    #[test]
    fn reads_a_router_that_is_not_armed() {
        assert_eq!(parse_armed("none"), Ok(Armed::Not));
    }

    #[test]
    fn reads_when_a_router_was_armed() {
        assert_eq!(
            parse_armed("00:01:30 00:02:00"),
            Ok(Armed::At {
                armed_at: Duration::from_secs(90),
                now: Duration::from_secs(120)
            })
        );
    }

    #[test]
    fn asks_again_about_a_countdown_that_has_not_started() {
        assert!(parse_armed("00:02:00").is_err());
    }

    #[test]
    fn refuses_what_is_not_an_answer() {
        assert!(parse_armed("bad command name").is_err());
    }

    #[test]
    fn time_left_never_exceeds_the_window() {
        fn never_exceeds(window: u16, armed_at: u32, now: u32) -> bool {
            let window = Duration::from_secs(u64::from(window));
            time_left(
                window,
                Duration::from_secs(u64::from(armed_at)),
                Duration::from_secs(u64::from(now)),
            ) <= window
        }
        quickcheck::quickcheck(never_exceeds as fn(u16, u32, u32) -> bool);
    }

    #[test]
    fn time_left_is_what_is_left_of_the_window() {
        assert_eq!(
            time_left(
                Duration::from_secs(300),
                Duration::from_secs(100),
                Duration::from_secs(160)
            ),
            Duration::from_secs(240)
        );
        assert_eq!(
            time_left(
                Duration::from_secs(60),
                Duration::from_secs(100),
                Duration::from_secs(200)
            ),
            Duration::ZERO
        );
    }
}
