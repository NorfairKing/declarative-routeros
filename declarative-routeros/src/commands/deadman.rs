use std::thread::sleep;
use std::time::Duration;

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
    pub fn from_seconds(seconds: Option<u64>) -> Deadman {
        match seconds {
            None => Deadman::Off,
            Some(seconds) => Deadman::Within(Duration::from_secs(seconds)),
        }
    }
}

/// What confirming the router removes.
/// A scheduler entry is part of the configuration, so rolling back removes it
/// along with everything else, which is how a router that rolled back is told
/// from one that did not.
const ENTRY: &str = "declarative-routeros-deadman";

/// Files survive a reset, and a backup is the only thing RouterOS restores the
/// whole of, users and all.
const BACKUP: &str = "declarative-routeros-rollback";

/// Before anything is changed, so there is something to roll back to.
pub fn save_backup(session: &ssh2::Session) -> Result<(), String> {
    try_capture_command_remotely(
        session,
        &format!("/system backup save name={} dont-encrypt=yes", BACKUP),
    )
    .map(|_| ())
}

/// One line, because it is both a line of the script a router runs after a
/// reset and a command run over ssh.
/// The timing is a `:delay`, which counts the router's uptime, rather than a
/// scheduler interval, which follows its clock: a router without a clock of
/// its own sets it over the network after it boots, and a scheduler interval
/// then fires early or hours late.
pub fn arming(deadman: Deadman) -> Option<String> {
    match deadman {
        Deadman::Off => None,
        Deadman::Within(window) => {
            let countdown = format!(
                ":delay {}s; :if ([:len [/system scheduler find name={}]] > 0) do={{ /system backup load name={}.backup password=\"\" }}",
                window.as_secs(),
                ENTRY,
                BACKUP
            );
            Some(
                [
                    format!("/system scheduler add name={} disabled=yes", ENTRY),
                    format!(":execute script={}", quoted(&countdown)),
                ]
                .join("; "),
            )
        }
    }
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
            try_capture_command_remotely(session, &arming).map(|_| ())
        }
    }
}

pub enum Confirmation {
    Confirmed,
    /// The router came back without the entry, which is what rolling back
    /// does.
    RolledBack,
}

/// Over a connection of its own, made after the deployment: that the router
/// lets one be made is what is being confirmed.
/// No deadline, as with waiting for a router: one that rolls back comes back,
/// and says so.
pub fn confirm(session_settings: &SessionSettings) -> Confirmation {
    let mut attempts = 1;
    loop {
        match try_confirm(session_settings) {
            Ok(confirmation) => return confirmation,
            Err(complaint) => {
                report::detail(&format!("attempt {}: {}", attempts, complaint));
                attempts += 1;
                sleep(Duration::from_secs(2));
            }
        }
    }
}

/// One command, so that nothing happens to the entry between asking about it
/// and removing it.
/// The backup goes either way: it holds everything on the router, unencrypted,
/// and there is nothing left for it to roll back.
fn try_confirm(session_settings: &SessionSettings) -> Result<Confirmation, String> {
    let session = try_probe(session_settings)?;
    let disarming = format!(
        ":local entry [/system scheduler find name={}]; /file remove [find name=\"{}.backup\"]; :if ([:len $entry] = 0) do={{ :put rolled-back }} else={{ /system scheduler remove $entry; :put confirmed }}",
        ENTRY, BACKUP
    );
    match try_capture_command_remotely(&session, &disarming)?.trim() {
        "confirmed" => Ok(Confirmation::Confirmed),
        "rolled-back" => Ok(Confirmation::RolledBack),
        other => Err(format!("the router said {:?} about {}", other, ENTRY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_armed_when_it_is_off() {
        assert_eq!(arming(Deadman::Off), None);
    }

    #[test]
    fn arms_a_countdown() {
        assert_eq!(
            arming(Deadman::Within(Duration::from_secs(300))),
            Some(
                "/system scheduler add name=declarative-routeros-deadman disabled=yes; \
                 :execute script=\":delay 300s; :if ([:len [/system scheduler find name=declarative-routeros-deadman]] > 0) do={ /system backup load name=declarative-routeros-rollback.backup password=\\\"\\\" }\""
                    .to_string()
            )
        );
    }

    #[test]
    fn quotes_what_routeros_would_read_as_its_own() {
        assert_eq!(quoted("a \"b\" $c \\d"), "\"a \\\"b\\\" \\$c \\\\d\"");
    }
}
