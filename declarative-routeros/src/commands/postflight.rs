use std::path::{Path, PathBuf};
use std::process::exit;

use clap::Args;

use crate::report;
use crate::session::contents_of;

/// Compares configuration files with an export of the router they were applied
/// to, and says which of their commands the router does not have.
#[derive(Debug, Clone, Args)]
pub struct PostflightFlags {
    /// A verbose export, as `download` records it
    #[arg(long)]
    export: PathBuf,
    /// Every file that was applied, since one may change what another added
    #[arg(required = true)]
    configuration: Vec<PathBuf>,
}

pub fn command(flags: PostflightFlags) -> Result<(), ssh2::Error> {
    if postflight(&flags.configuration, &flags.export) {
        Ok(())
    } else {
        exit(1)
    }
}

/// A router can take every line of a file and still not end up as it says:
/// one command may undo another, and a script may change things afterwards.
/// The export is the router's own account of what it ended up with, and a
/// verbose one spells out every value, so every value a configuration gives can
/// be looked up in it.
pub fn postflight(configuration: &[PathBuf], export: &Path) -> bool {
    let asked: Vec<Command> = configuration
        .iter()
        .flat_map(|file| commands_in(file, &String::from_utf8_lossy(&contents_of(file))))
        .collect();
    let has = commands_in(export, &String::from_utf8_lossy(&contents_of(export)));
    let compared = asked.iter().filter(|command| comparable(command)).count();
    report::detail(&format!(
        "looking up {} command{} in {}",
        compared,
        report::plural(compared),
        export.display()
    ));
    let missing = missing(&asked, &has);
    for command in &missing {
        report::problem(&format!(
            "{}:{}: the router does not have this",
            command.file.display(),
            command.line
        ));
        report::detail(&format!("/{} {}", command.section, command.text));
        for difference in closest_differences(command, &has) {
            report::detail(&difference);
        }
    }
    if missing.is_empty() {
        report::good("the router has every command the configuration gave");
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Command {
    file: PathBuf,
    /// Of the first line, from one, as an editor counts them.
    line: usize,
    section: String,
    verb: String,
    /// Without what a selector such as `[ find ... ]` says, since the export
    /// names what it selects some other way.
    args: Vec<(String, String)>,
    text: String,
}

/// Only these say what something should be. Removing it, and scripting, say
/// what to do, which an export does not record.
fn comparable(command: &Command) -> bool {
    command.verb == "add" || command.verb == "set"
}

/// A line starting with a hash is a comment, a line starting with a slash is a
/// menu the lines below are in, unless it carries a command of its own, and every
/// other line is a command in the menu above it.
// [check:ref ReadingOfAFile]
fn commands_in(file: &Path, text: &str) -> Vec<Command> {
    let mut section = String::new();
    let mut commands = Vec::new();
    for (line, joined) in unwrapped(text) {
        let body = joined.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let (in_section, rest) = match body.strip_prefix('/') {
            Some(path) => match on_menu_line(&words_of(path)) {
                Some((menu, rest)) => (menu, rest),
                None => {
                    section = path.trim().to_string();
                    continue;
                }
            },
            None => (section.clone(), words_of(body)),
        };
        let mut words = rest.into_iter();
        let verb = words.next().unwrap_or_default();
        let args = words
            .filter_map(|word| {
                word.split_once('=')
                    .map(|(key, value)| (key.to_string(), value.to_string()))
            })
            .collect();
        commands.push(Command {
            file: file.to_path_buf(),
            line,
            section: in_section,
            verb,
            args,
            text: body.to_string(),
        });
    }
    commands
}

/// The menu and the rest of a line that names its menu and carries a command,
/// whose verb is the first word that is one, or None for a line that is only a
/// menu.
/// An unnamed argument like the `ether1` of `set ether1 mtu=1500` comes after
/// the verb, so the first command word is the verb and not the last word before
/// an argument.
fn on_menu_line(words: &[String]) -> Option<(String, Vec<String>)> {
    let verb = words
        .iter()
        .position(|word| COMMAND_WORDS.contains(&word.as_str()))?;
    Some((words[..verb].join(" "), words[verb..].to_vec()))
}

/// The commands RouterOS menus have in common, none of which names a menu.
const COMMAND_WORDS: &[&str] = &[
    "add",
    "comment",
    "disable",
    "edit",
    "enable",
    "export",
    "find",
    "get",
    "import",
    "monitor",
    "move",
    "print",
    "reboot",
    "remove",
    "reset",
    "reset-configuration",
    "run",
    "set",
    "shutdown",
    "unset",
];

/// An export wraps long lines with a trailing backslash, and the indent of the
/// line after it is part of nothing.
fn unwrapped(text: &str) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    let mut pending: Option<(usize, String)> = None;
    for (index, raw) in text.lines().enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let (line, joined) = match pending.take() {
            Some((line, beginning)) => (line, beginning + raw.trim_start()),
            None => (index + 1, raw.to_string()),
        };
        match joined.strip_suffix('\\') {
            Some(beginning) => pending = Some((line, beginning.to_string())),
            None => lines.push((line, joined)),
        }
    }
    lines.extend(pending);
    lines
}

/// Words as RouterOS splits them: on spaces outside quotes, with quotes and
/// escapes taken away, so that `"a b"`, `a\_b` and `a\ b` are one same word.
/// What is between square brackets selects, and is left out.
fn words_of(body: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut selecting = 0;
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('_') => word.push(' '),
                Some(escaped) => word.push(escaped),
                None => (),
            },
            '"' => quoted = !quoted,
            '[' if !quoted => selecting += 1,
            ']' if !quoted && selecting > 0 => selecting -= 1,
            _ if selecting > 0 => (),
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Every command the router has nothing to answer for. An `add` needs one of its
/// own, since two the same are two things on the router, while two `set`s may
/// well be about the one thing.
fn missing<'a>(asked: &'a [Command], has: &[Command]) -> Vec<&'a Command> {
    let adds: Vec<&Command> = asked.iter().filter(|c| c.verb == "add").collect();
    let added: Vec<&Command> = has.iter().filter(|c| c.verb == "add").collect();
    let fits: Vec<Vec<usize>> = adds
        .iter()
        .map(|add| {
            added
                .iter()
                .enumerate()
                .filter(|(_, candidate)| answers(candidate, add))
                .map(|(index, _)| index)
                .collect()
        })
        .collect();
    let matched = matching(&fits, added.len());
    let mut missing: Vec<&Command> = adds
        .iter()
        .zip(matched)
        .filter(|(_, matched)| !matched)
        .map(|(add, _)| *add)
        .collect();
    missing.extend(
        asked
            .iter()
            .filter(|c| c.verb == "set")
            .filter(|set| !has.iter().any(|candidate| answers(candidate, set))),
    );
    missing.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    missing
}

/// Whether each of the asked can have one of the candidates of its own, as many
/// as can at once, by Kuhn's augmenting paths: taking the first that fits would
/// let an add that fits many take the only one another add fits.
fn matching(fits: &[Vec<usize>], candidates: usize) -> Vec<bool> {
    fn augment(
        asked: usize,
        fits: &[Vec<usize>],
        owner: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for &candidate in &fits[asked] {
            if !seen[candidate] {
                seen[candidate] = true;
                let free = match owner[candidate] {
                    None => true,
                    Some(other) => augment(other, fits, owner, seen),
                };
                if free {
                    owner[candidate] = Some(asked);
                    return true;
                }
            }
        }
        false
    }
    let mut owner = vec![None; candidates];
    for asked in 0..fits.len() {
        augment(asked, fits, &mut owner, &mut vec![false; candidates]);
    }
    let mut matched = vec![false; fits.len()];
    for asked in owner.into_iter().flatten() {
        matched[asked] = true;
    }
    matched
}

fn answers(candidate: &Command, asked: &Command) -> bool {
    candidate.section == asked.section
        && candidate.verb == asked.verb
        && asked.args.iter().all(|(key, value)| {
            value_of(candidate, key).is_some_and(|recorded| same_value(value, recorded))
        })
}

fn value_of<'a>(command: &'a Command, key: &str) -> Option<&'a str> {
    command
        .args
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value.as_str())
}

/// Only what a router has been seen to write differently from how it was
/// told: a MAC address in capitals, and an address with the prefix length it
/// chose when it was given none.
fn same_value(asked: &str, recorded: &str) -> bool {
    asked == recorded
        || (is_mac_address(asked) && asked.eq_ignore_ascii_case(recorded))
        || (!asked.contains('/')
            && recorded
                .strip_prefix(asked)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|length| {
                    !length.is_empty() && length.bytes().all(|b| b.is_ascii_digit())
                }))
}

fn is_mac_address(value: &str) -> bool {
    let pairs: Vec<&str> = value.split(':').collect();
    pairs.len() == 6
        && pairs
            .iter()
            .all(|pair| pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What the most alike of what the router has says differently, which is
/// usually what to look at.
fn closest_differences(asked: &Command, has: &[Command]) -> Vec<String> {
    let alike = |candidate: &&Command| {
        asked
            .args
            .iter()
            .filter(|(key, value)| value_of(candidate, key).is_some_and(|r| same_value(value, r)))
            .count()
    };
    let closest = has
        .iter()
        .filter(|candidate| candidate.section == asked.section && candidate.verb == asked.verb)
        .max_by_key(alike);
    match closest {
        None => vec![format!(
            "The router has no {} in /{} at all.",
            asked.verb, asked.section
        )],
        Some(closest) => asked
            .args
            .iter()
            .filter_map(|(key, value)| match value_of(closest, key) {
                None => Some(format!("The closest one on the router has no {}.", key)),
                Some(recorded) if !same_value(value, recorded) => Some(format!(
                    "The closest one on the router has {}={}, not {}.",
                    key, recorded, value
                )),
                Some(_) => None,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<Command> {
        commands_in(Path::new("configuration.rsc"), text)
    }

    #[test]
    fn a_wrapped_line_is_one_command_from_its_first_line() {
        assert_eq!(
            unwrapped("/tool netwatch\r\nadd comment=adguard down-script=\"/ip fi\\\r\n    rewall nat disable [find\\\r\n    \\_where comment=x]\"\r\n"),
            vec![
                (1, "/tool netwatch".to_string()),
                (
                    2,
                    "add comment=adguard down-script=\"/ip firewall nat disable [find\\_where comment=x]\""
                        .to_string()
                ),
            ]
        );
    }

    #[test]
    fn words_lose_their_quotes_and_escapes_and_selectors() {
        assert_eq!(
            words_of(
                r#"set [ find default=yes ] comment="a b" script="x [find where c=\"d\"]\_e" mtu=1500"#
            ),
            vec![
                "set".to_string(),
                "comment=a b".to_string(),
                r#"script=x [find where c="d"] e"#.to_string(),
                "mtu=1500".to_string(),
            ]
        );
    }

    #[test]
    fn commands_carry_their_section_and_line() {
        assert_eq!(
            read("# a comment\n/ip firewall nat\n\nadd chain=srcnat action=masquerade\n"),
            vec![Command {
                file: PathBuf::from("configuration.rsc"),
                line: 4,
                section: "ip firewall nat".to_string(),
                verb: "add".to_string(),
                args: vec![
                    ("chain".to_string(), "srcnat".to_string()),
                    ("action".to_string(), "masquerade".to_string()),
                ],
                text: "add chain=srcnat action=masquerade".to_string(),
            }]
        );
    }

    #[test]
    fn a_command_on_the_line_of_its_menu_is_looked_up_and_leaves_the_menu_alone() {
        assert_eq!(
            read("/ip firewall nat\n/tool netwatch add host=192.168.88.9\nadd chain=srcnat\n"),
            vec![
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 2,
                    section: "tool netwatch".to_string(),
                    verb: "add".to_string(),
                    args: vec![("host".to_string(), "192.168.88.9".to_string())],
                    text: "/tool netwatch add host=192.168.88.9".to_string(),
                },
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 3,
                    section: "ip firewall nat".to_string(),
                    verb: "add".to_string(),
                    args: vec![("chain".to_string(), "srcnat".to_string())],
                    text: "add chain=srcnat".to_string(),
                },
            ]
        );
    }

    #[test]
    fn the_verb_on_the_line_of_its_menu_is_the_first_command_word() {
        assert_eq!(
            on_menu_line(&words_of("interface ethernet set ether1 mtu=1500")),
            Some((
                "interface ethernet".to_string(),
                vec!["set".to_string(), "ether1".to_string(), "mtu=1500".to_string()]
            ))
        );
        assert_eq!(
            on_menu_line(&words_of("system reboot")),
            Some(("system".to_string(), vec!["reboot".to_string()]))
        );
        assert_eq!(on_menu_line(&words_of("ip firewall nat")), None);
    }

    #[test]
    fn an_export_with_every_value_spelled_out_has_what_was_asked() {
        let asked = read("/ip dhcp-server lease\nadd address=192.168.88.10 mac-address=a0:36:9f:28:d7:7a comment=\"dec\"\n/ipv6 address\nadd address=::1 interface=lan\n");
        let has = read("/ip dhcp-server lease\nadd address=192.168.88.10 comment=dec disabled=no mac-address=A0:36:9F:28:D7:7A\n/ipv6 address\nadd address=::1/64 advertise=yes interface=lan\n");
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn a_value_the_router_has_otherwise_is_missing() {
        let asked = read("/system identity\nset name=wanted\n");
        let has = read("/system identity\nset name=something-else\n");
        assert_eq!(missing(&asked, &has), vec![&asked[0]]);
    }

    #[test]
    fn two_adds_the_same_need_two_on_the_router() {
        let asked = read(
            "/ip firewall filter\nadd chain=input action=accept\nadd chain=input action=accept\n",
        );
        let has = read("/ip firewall filter\nadd action=accept chain=input disabled=no\n");
        assert_eq!(missing(&asked, &has), vec![&asked[1]]);
    }

    #[test]
    fn an_add_that_fits_many_leaves_the_one_another_needs() {
        let asked = read("/ip firewall filter\nadd chain=input\nadd chain=input action=drop\n");
        let has = read(
            "/ip firewall filter\nadd chain=input action=drop\nadd chain=input action=accept\n",
        );
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn two_sets_may_be_about_the_same_thing() {
        let asked = read("/interface ethernet\nset [ find default-name=ether1 ] name=wan\nset [ find name=wan ] mtu=1500\n");
        let has = read("/interface ethernet\nset [ find default-name=ether1 ] mtu=1500 name=wan\n");
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn what_says_what_to_do_is_not_looked_up() {
        let asked = read("/ip firewall filter\nremove [ find comment=old ]\n:delay 1s\n");
        assert_eq!(missing(&asked, &[]), Vec::<&Command>::new());
    }

    #[test]
    fn mac_addresses_are_the_same_in_any_case_and_nothing_else_is() {
        assert!(same_value("aa:bb:cc:dd:ee:ff", "AA:BB:CC:DD:EE:FF"));
        assert!(!same_value("wan", "WAN"));
    }

    #[test]
    fn an_address_without_a_length_is_the_one_with_the_length_the_router_chose() {
        assert!(same_value("::1", "::1/64"));
        assert!(same_value("192.168.88.1", "192.168.88.1/32"));
        assert!(!same_value("192.168.88.1", "192.168.88.10/32"));
        assert!(!same_value("192.168.88.1/24", "192.168.88.1/32"));
    }

    #[test]
    fn the_closest_says_what_it_has_instead() {
        let asked = read("/system identity\nset name=wanted\n");
        let has = read("/system identity\nset name=other\n");
        assert_eq!(
            closest_differences(&asked[0], &has),
            vec!["The closest one on the router has name=other, not wanted.".to_string()]
        );
    }
}
