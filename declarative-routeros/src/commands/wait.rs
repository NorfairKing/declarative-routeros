use std::thread::sleep;
use std::time::{Duration, Instant};

use clap::Args;

use crate::report;
use crate::session::{combine_to_session_settings, try_capture_command_remotely, try_connect, SessionFlags, SessionSettings};

#[derive(Debug, Clone, Args)]
pub struct WaitFlags {
    #[command(flatten)]
    session: SessionFlags,
}

/// RouterOS listens well before it will authenticate, so a port that answers
/// promises nothing. No deadline: one that fires half way through a deployment
/// is worse than waiting.
pub fn command(flags: WaitFlags) -> Result<(), ssh2::Error> {
    wait_for(combine_to_session_settings(flags.session))
}

pub fn wait_for(session_settings: SessionSettings) -> Result<(), ssh2::Error> {
    let mut attempts = 1;
    loop {
        match answers(&session_settings) {
            Ok(()) => {
                report::good(&format!("answered after {} attempt{}", attempts, report::plural(attempts)));
                return Ok(());
            }
            Err(complaint) => {
                // One that prints once looks like one that has hung.
                report::detail(&format!("attempt {}: {}", attempts, complaint));
                attempts += 1;
                sleep(Duration::from_secs(2));
            }
        }
    }
}

/// A router told to reset goes on answering, on the configuration it is about
/// to throw away, for a moment that can outlast a whole import, so one that
/// answers may not have reset yet.
/// Nor does seeing it go down work: a connection attempt can last through the
/// whole reboot.
/// What does is its uptime, which a router that has not rebooted has had for
/// at least as long as it had before plus the time since.
/// No deadline, for the same reason as waiting for it to answer.
pub fn wait_for_reset(
    session_settings: &SessionSettings,
    uptime_before: Duration,
    asked_at: Instant,
) {
    let mut attempts = 1;
    loop {
        let reset = uptime(session_settings).and_then(|uptime| {
            if has_rebooted(uptime_before, asked_at.elapsed(), uptime) {
                Ok(())
            } else {
                Err(format!(
                    "up for {}s, so it has not reset yet",
                    uptime.as_secs()
                ))
            }
        });
        match reset {
            Ok(()) => {
                report::good(&format!(
                    "reset, after {} attempt{}",
                    attempts,
                    report::plural(attempts)
                ));
                return;
            }
            Err(complaint) => {
                report::detail(&format!("attempt {}: {}", attempts, complaint));
                attempts += 1;
                sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Some slack for the time between reading the uptime and starting to count,
/// far less than any reboot takes.
fn has_rebooted(uptime_before: Duration, since: Duration, uptime_now: Duration) -> bool {
    uptime_now + Duration::from_secs(2) < uptime_before + since
}

pub fn uptime(settings: &SessionSettings) -> Result<Duration, String> {
    let session = try_connect(settings)?;
    uptime_over(&session)
}

pub fn uptime_over(session: &ssh2::Session) -> Result<Duration, String> {
    let answer = try_capture_command_remotely(session, ":put [/system resource get uptime]")?;
    parse_uptime(answer.trim()).ok_or_else(|| format!("an uptime of {:?}", answer.trim()))
}

/// RouterOS writes a duration as weeks and days, then hours, minutes and
/// seconds: `1w2d03:04:05`, `00:00:34`.
fn parse_uptime(text: &str) -> Option<Duration> {
    let mut seconds: u64 = 0;
    let mut rest = text;
    for (unit, length) in [('w', 7 * 24 * 3600), ('d', 24 * 3600)] {
        if let Some((count, after)) = rest.split_once(unit) {
            seconds += count.parse::<u64>().ok()? * length;
            rest = after;
        }
    }
    let parts: Vec<u64> = rest
        .split(':')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    match parts.as_slice() {
        [hours, minutes, secs] => Some(Duration::from_secs(
            seconds + hours * 3600 + minutes * 60 + secs,
        )),
        _ => None,
    }
}

fn answers(settings: &SessionSettings) -> Result<(), String> {
    let session = try_connect(settings)?;
    let response = try_capture_command_remotely(&session, ":put ready").map_err(|complaint| {
        format!(
            "the router took the connection but not a command: {}",
            complaint
        )
    })?;
    if response.trim() == "ready" {
        Ok(())
    } else {
        Err(format!(
            "the router said {:?} rather than ready",
            response.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_uptime_of_seconds() {
        assert_eq!(parse_uptime("00:00:34"), Some(Duration::from_secs(34)));
    }

    #[test]
    fn reads_an_uptime_of_weeks_and_days() {
        assert_eq!(
            parse_uptime("1w2d03:04:05"),
            Some(Duration::from_secs(9 * 24 * 3600 + 3 * 3600 + 4 * 60 + 5))
        );
        assert_eq!(
            parse_uptime("3d00:00:01"),
            Some(Duration::from_secs(3 * 24 * 3600 + 1))
        );
    }

    #[test]
    fn refuses_what_is_not_an_uptime() {
        assert_eq!(parse_uptime("ready"), None);
        assert_eq!(parse_uptime(""), None);
        assert_eq!(parse_uptime("00:34"), None);
    }

    #[test]
    fn a_router_up_for_all_that_time_has_not_rebooted() {
        let before = Duration::from_secs(30);
        let since = Duration::from_secs(10);
        assert!(!has_rebooted(before, since, Duration::from_secs(40)));
        assert!(!has_rebooted(before, since, Duration::from_secs(39)));
    }

    #[test]
    fn a_router_up_for_less_than_that_has_rebooted() {
        assert!(has_rebooted(
            Duration::from_secs(30),
            Duration::from_secs(40),
            Duration::from_secs(15)
        ));
    }
}
