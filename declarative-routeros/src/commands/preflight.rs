use std::path::{Path, PathBuf};
use std::process::exit;

use clap::Args;

use crate::report;
use crate::session::{
    combine_to_session_settings, connect, contents_of, SessionFlags, SessionSettings,
};

/// Asks the router that is going to run a file whether it can compile every
/// command in it, without running any of them.
#[derive(Debug, Clone, Args)]
pub struct PreflightFlags {
    #[command(flatten)]
    session: SessionFlags,
    #[arg()]
    script_file: PathBuf,
}

pub fn command(flags: PreflightFlags) -> Result<(), ssh2::Error> {
    if preflight(
        combine_to_session_settings(flags.session),
        &flags.script_file,
    )? {
        Ok(())
    } else {
        exit(1)
    }
}

/// `/import` compiles a whole file before it runs any of it, so one word the
/// router's RouterOS does not know means none of the file is applied.
/// A vm cannot answer for that when it runs another version, and an export only
/// knows the words the router already uses.
/// The router's own console highlighter can: it marks a parameter, value or
/// command its RouterOS does not have, and it runs nothing.
pub fn preflight(
    session_settings: SessionSettings,
    script_file: &Path,
) -> Result<bool, ssh2::Error> {
    let text = String::from_utf8_lossy(&contents_of(script_file)).into_owned();
    let commands = commands_in(&text);
    report::detail(&format!(
        "asking about {} command{} in {}",
        commands.len(),
        report::plural(commands.len()),
        script_file.display()
    ));
    let session = connect(session_settings)?;
    let mut refused = 0;
    for command in &commands {
        let tokens = highlight(&session, &command.input);
        match verdict(&tokens) {
            Verdict::Compiles => (),
            Verdict::Error { byte } => {
                refused += 1;
                report::problem(&format!(
                    "{}:{}: the router does not know {}",
                    script_file.display(),
                    command.line,
                    word_at(&command.input, byte)
                ));
                report::detail(&command.input);
            }
            Verdict::NoCommand => {
                refused += 1;
                report::problem(&format!(
                    "{}:{}: the router has no such command",
                    script_file.display(),
                    command.line
                ));
                report::detail(&command.input);
            }
        }
    }
    if refused == 0 {
        report::good("the router can compile all of it");
        Ok(true)
    } else {
        report::detail(&format!(
            "The router would refuse all of {}, so nothing has been changed.",
            script_file.display()
        ));
        Ok(false)
    }
}

#[derive(Debug, PartialEq)]
struct Command {
    /// From one, as an editor counts them.
    line: usize,
    /// The command with the section it is in, since the highlighter is asked
    /// about one line on its own.
    input: String,
}

/// The same reading of a file as the checker's: a line starting with a slash
/// opens a section, a line starting with a hash is a comment, and every other
/// line is a command in the section above it.
fn commands_in(text: &str) -> Vec<Command> {
    let mut section = String::new();
    let mut commands = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let body = raw.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        if let Some(path) = body.strip_prefix('/') {
            section = path.trim().to_string();
            continue;
        }
        // A line starting with a colon is a scripting command, which belongs to no
        // section.
        let input = if section.is_empty() || body.starts_with(':') {
            body.to_string()
        } else {
            format!("/{} {}", section, body)
        };
        commands.push(Command {
            line: index + 1,
            input,
        });
    }
    commands
}

/// One token per byte of the input, naming what the router took that byte to
/// be.
fn highlight(session: &ssh2::Session, input: &str) -> Vec<String> {
    let asked = format!(
        ":put ([/console inspect request=highlight input={} as-value]->\"highlight\")",
        routeros_string(input)
    );
    let answer = match ask(session, &asked) {
        Ok(answer) => answer,
        Err(complaint) => report::fatal(
            "Could not ask the router whether it can compile the file.",
            &complaint,
        ),
    };
    let tokens: Vec<String> = answer.trim().split(';').map(str::to_string).collect();
    // Anything else is an answer to some other question, and reading a verdict
    // into it would let a file through that nobody has asked about.
    if tokens.len() != input.len() {
        report::fatal(
            "The router's answer does not describe the command it was asked about.",
            &format!(
                "{} tokens for {} bytes of: {}\nIt said: {}",
                tokens.len(),
                input.len(),
                input,
                answer.trim()
            ),
        );
    }
    tokens
}

fn ask(session: &ssh2::Session, command: &str) -> Result<String, String> {
    use std::io::Read;
    let mut channel = session
        .channel_session()
        .map_err(|complaint| format!("no channel: {}", complaint))?;
    channel
        .exec(command)
        .map_err(|complaint| format!("could not run it: {}", complaint))?;
    let mut answer = String::new();
    channel
        .read_to_string(&mut answer)
        .map_err(|complaint| format!("could not read the answer: {}", complaint))?;
    channel
        .wait_close()
        .map_err(|complaint| format!("the channel did not close: {}", complaint))?;
    match channel.exit_status() {
        Ok(0) => Ok(answer),
        Ok(status) => Err(format!("exit code {}: {}", status, answer.trim())),
        Err(complaint) => Err(format!("no exit status: {}", complaint)),
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Compiles,
    /// Where the first byte the router could not make sense of is.
    Error {
        byte: usize,
    },
    /// Nothing in it is a command: the highlighter reads a menu it does not
    /// have as the name of an object in the one above, not as an error.
    NoCommand,
}

fn verdict(tokens: &[String]) -> Verdict {
    if let Some(byte) = tokens.iter().position(|token| token == "error") {
        Verdict::Error { byte }
    } else if !tokens.iter().any(|token| token == "cmd") {
        Verdict::NoCommand
    } else {
        Verdict::Compiles
    }
}

/// The whole word around a byte, for a message that says what to look at.
fn word_at(input: &str, byte: usize) -> String {
    let bytes = input.as_bytes();
    let is_part = |b: u8| !b.is_ascii_whitespace();
    let mut start = byte.min(bytes.len());
    while start > 0 && is_part(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = byte.min(bytes.len());
    while end < bytes.len() && is_part(bytes[end]) {
        end += 1;
    }
    String::from_utf8_lossy(&bytes[start..end]).into_owned()
}

/// A RouterOS string literal for any text, byte for byte, so that what the
/// router reads is exactly the command and nothing in it is substituted.
fn routeros_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for byte in text.bytes() {
        match byte {
            b'"' => quoted.push_str("\\\""),
            b'\\' => quoted.push_str("\\\\"),
            b'$' => quoted.push_str("\\$"),
            b'?' => quoted.push_str("\\?"),
            b' '..=b'~' => quoted.push(byte as char),
            _ => quoted.push_str(&format!("\\{:02X}", byte)),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn commands_carry_their_section_and_line() {
        let text = "# a comment\r\n/ip firewall nat\r\n\r\nadd chain=srcnat action=masquerade\r\n:delay 1s\r\n/tool netwatch\r\n  add host=192.168.88.9\r\n";
        assert_eq!(
            commands_in(text),
            vec![
                Command {
                    line: 4,
                    input: "/ip firewall nat add chain=srcnat action=masquerade".to_string()
                },
                Command {
                    line: 5,
                    input: ":delay 1s".to_string()
                },
                Command {
                    line: 7,
                    input: "/tool netwatch add host=192.168.88.9".to_string()
                },
            ]
        );
    }

    #[test]
    fn a_command_before_any_section_is_asked_about_as_it_is() {
        assert_eq!(
            commands_in(":delay 1s\n"),
            vec![Command {
                line: 1,
                input: ":delay 1s".to_string()
            }]
        );
    }

    #[test]
    fn an_error_anywhere_is_where_it_stops() {
        assert_eq!(
            verdict(&tokens(&[
                "dir", "none", "cmd", "none", "arg", "error", "error"
            ])),
            Verdict::Error { byte: 5 }
        );
    }

    #[test]
    fn a_menu_the_router_does_not_have_has_no_command_in_it() {
        assert_eq!(
            verdict(&tokens(&["dir", "none", "obj-inactive", "none", "none"])),
            Verdict::NoCommand
        );
    }

    #[test]
    fn a_command_with_nothing_wrong_compiles() {
        assert_eq!(
            verdict(&tokens(&[
                "dir",
                "none",
                "cmd",
                "none",
                "arg",
                "syntax-meta",
                "none"
            ])),
            Verdict::Compiles
        );
    }

    #[test]
    fn the_word_around_an_error_is_the_whole_word() {
        let input = "/tool netwatch add type=dns dns-server=1.1.1.1";
        let byte = input.find("dns-server").unwrap() + 2;
        assert_eq!(word_at(input, byte), "dns-server=1.1.1.1");
    }

    #[test]
    fn strings_escape_what_routeros_would_otherwise_read() {
        assert_eq!(
            routeros_string(
                r#"up-script="/ip firewall nat enable [find where comment=\"x\"]" $v ?"#
            ),
            r#""up-script=\"/ip firewall nat enable [find where comment=\\\"x\\\"]\" \$v \?""#
        );
    }

    #[test]
    fn strings_spell_other_bytes_in_hex() {
        assert_eq!(routeros_string("a\tb\u{e9}"), "\"a\\09b\\C3\\A9\"");
    }
}
