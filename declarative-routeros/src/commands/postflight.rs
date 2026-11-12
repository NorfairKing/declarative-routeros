use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::Duration;

use clap::Args;

use crate::commands::preflight::lines_in;
use crate::report;
use crate::session::contents_of;

/// Compares configuration files with an export of the router they were applied
/// to, and says which of their commands the router does not have.
#[derive(Debug, Clone, Args)]
pub struct PostflightFlags {
    /// A verbose export, as `download` records it
    #[arg(long)]
    export: PathBuf,
    /// Every file that was applied.
    /// Each command is looked up on its own, so one that a later command, in
    /// the same file or another, undid or changed is reported as missing.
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
        if command.text.starts_with('/') {
            report::detail(&command.text);
        } else {
            report::detail(&format!("/{} {}", command.section, command.text));
        }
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
    /// What picks out the thing a command is about: the name of an item
    /// written after the verb, as in `set telnet`, and what a selector such as
    /// `[ find default-name=ether1 ]` asks of it.
    selects: Vec<(String, String)>,
    args: Vec<(String, String)>,
    text: String,
}

/// Only these say what something should be. Removing it, and scripting, say
/// what to do, which an export does not record.
fn comparable(command: &Command) -> bool {
    command.verb == "add" || command.verb == "set"
}

/// A line starting with a slash is a menu the lines below are in, unless it
/// carries a command of its own, and every other line is a command in the menu
/// above it.
/// Scripting is left out: what it does depends on what it runs into, so there
/// is nothing to look up for it.
// [check:ref ReadingOfAFile]
fn commands_in(file: &Path, text: &str) -> Vec<Command> {
    let mut section = String::new();
    let mut commands = Vec::new();
    for line in lines_in(text) {
        let body = line.body.as_str();
        if body.starts_with(':') || opens_a_block(body) {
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
        let verb = match words.next() {
            Some(Word::Plain(verb)) => verb,
            _ => String::new(),
        };
        let mut selects = Vec::new();
        let mut args = Vec::new();
        for (position, word) in words.enumerate() {
            match word {
                Word::Selector(selector) => selects.extend(conditions_of(&selector)),
                Word::Plain(word) => match word.split_once('=') {
                    Some((key, value)) => args.push((key.to_string(), value.to_string())),
                    None if position == 0 && names_an_item(&word) => {
                        selects.push(("name".to_string(), word))
                    }
                    None => (),
                },
            }
        }
        commands.push(Command {
            file: file.to_path_buf(),
            line: line.number,
            section: in_section,
            verb,
            selects,
            args,
            text: body.to_string(),
        });
    }
    commands
}

/// Whether a line has a block in braces, outside any string, such as the
/// `do={ ... }` of a loop.
fn opens_a_block(body: &str) -> bool {
    let mut in_string = false;
    let mut escaped = false;
    for c in body.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => in_string = !in_string,
            '{' if !in_string => return true,
            _ => (),
        }
    }
    false
}

/// A number, or an id such as `*1`, picks out an item by where it is in a
/// listing, which an export does not say.
fn names_an_item(word: &str) -> bool {
    !word.starts_with('*') && !word.bytes().all(|b| b.is_ascii_digit())
}

/// The menu and the rest of a line that names its menu and carries a command,
/// whose verb is the first word that is one, or None for a line that is only a
/// menu.
/// An unnamed argument like the `ether1` of `set ether1 mtu=1500` comes after
/// the verb, so the first command word is the verb and not the last word before
/// an argument.
fn on_menu_line(words: &[Word]) -> Option<(String, Vec<Word>)> {
    let verb = words.iter().position(|word| match word {
        Word::Plain(word) => COMMAND_WORDS.contains(&word.as_str()),
        Word::Selector(_) => false,
    })?;
    let menu: Vec<&str> = words[..verb]
        .iter()
        .map(|word| match word {
            Word::Plain(word) | Word::Selector(word) => word.as_str(),
        })
        .collect();
    Some((menu.join(" "), words[verb..].to_vec()))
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

#[derive(Debug, Clone, PartialEq)]
enum Word {
    Plain(String),
    /// What is between the square brackets that start a word, as it was
    /// written.
    Selector(String),
}

/// Words as RouterOS splits them: on spaces outside quotes and brackets, with
/// quotes and escapes taken away, so that `"a b"`, `a\_b` and `a\ b` are one
/// same word, and `caf\C3\A9` is `café`.
/// Square brackets in the middle of a word are kept as they are.
fn words_of(body: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut word: Vec<u8> = Vec::new();
    let mut selector = String::new();
    let mut quoted = false;
    let mut brackets = 0;
    let mut selecting = false;
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if brackets > 0 {
            match c {
                '[' if !quoted => brackets += 1,
                ']' if !quoted => brackets -= 1,
                '"' => quoted = !quoted,
                _ => (),
            }
            let escaped = if c == '\\' { chars.next() } else { None };
            if selecting && brackets == 0 {
                selecting = false;
                words.push(Word::Selector(std::mem::take(&mut selector)));
            } else {
                for c in [Some(c), escaped].into_iter().flatten() {
                    if selecting {
                        selector.push(c);
                    } else {
                        push_char(&mut word, c);
                    }
                }
            }
            continue;
        }
        match c {
            '\\' => {
                let mut ahead = chars.clone();
                match (ahead.next(), ahead.next()) {
                    (Some(high), Some(low))
                        if high.is_ascii_hexdigit() && low.is_ascii_hexdigit() =>
                    {
                        word.push(
                            (high.to_digit(16).unwrap_or(0) * 16 + low.to_digit(16).unwrap_or(0))
                                as u8,
                        );
                        chars = ahead;
                    }
                    _ => match chars.next() {
                        Some('_') => word.push(b' '),
                        Some(escaped) => push_char(&mut word, escaped),
                        None => (),
                    },
                }
            }
            '"' => quoted = !quoted,
            '[' if !quoted => {
                brackets = 1;
                selecting = word.is_empty();
                if !selecting {
                    push_char(&mut word, c);
                }
            }
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(Word::Plain(
                        String::from_utf8_lossy(&std::mem::take(&mut word)).into_owned(),
                    ));
                }
            }
            _ => push_char(&mut word, c),
        }
    }
    if !word.is_empty() {
        words.push(Word::Plain(String::from_utf8_lossy(&word).into_owned()));
    }
    words
}

fn push_char(bytes: &mut Vec<u8>, c: char) {
    bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

/// What a selector such as `[ find where default-name=ether1 ]` asks of what
/// it picks, or nothing for one that asks more than that values be equal, which
/// is then not compared.
fn conditions_of(selector: &str) -> Vec<(String, String)> {
    let words = words_of(selector);
    let conditions = match words.split_first() {
        Some((Word::Plain(find), rest)) if find == "find" => match rest.split_first() {
            Some((Word::Plain(word), conditions)) if word == "where" => conditions,
            _ => rest,
        },
        _ => return Vec::new(),
    };
    conditions
        .iter()
        .map(|word| match word {
            Word::Plain(word) => word
                .split_once('=')
                .filter(|(key, value)| {
                    !key.is_empty()
                        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        && !value.contains(['[', '$'])
                })
                .map(|(key, value)| (key.to_string(), value.to_string())),
            Word::Selector(_) => None,
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// Keys whose values an export never shows, so that a configuration giving
/// one would always be reported missing.
/// RouterOS 7 leaves sensitive values out of an export unless asked to show
/// them, and the record is made without them so that it holds no secrets.
/// Where to put a new item, and what to copy it from, are how it was made
/// rather than what it is, and an export writes neither.
const UNSHOWN_KEYS: &[&str] = &[
    "authentication-password",
    "encryption-password",
    "ipsec-secret",
    "passphrase",
    "password",
    "preshared-key",
    "private-key",
    "secret",
    "wpa-pre-shared-key",
    "wpa2-pre-shared-key",
    "copy-from",
    "place-before",
];

fn shown(key: &str) -> bool {
    !UNSHOWN_KEYS.contains(&key)
}

/// Every command the router has nothing to answer for.
/// An `add` needs one of its own, since two the same are two things on the
/// router, while two `set`s may well be about the one thing.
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
    is_the_one(candidate, asked)
        && asked
            .args
            .iter()
            .filter(|(key, _)| shown(key))
            .all(|(key, value)| has_value(candidate, key, value))
}

/// Whether a candidate is about what a command picks out.
fn is_the_one(candidate: &Command, asked: &Command) -> bool {
    same_kind(candidate, asked)
        && asked.selects.iter().all(|(key, value)| {
            candidate
                .selects
                .iter()
                .any(|(k, v)| k == key && same_value(value, v))
                || has_value(candidate, key, value)
        })
}

/// An export writes something a configuration added and then changed with a
/// `set` as one `add` with the change in it.
fn same_kind(candidate: &Command, asked: &Command) -> bool {
    candidate.section == asked.section
        && (candidate.verb == asked.verb || (asked.verb == "set" && candidate.verb == "add"))
}

fn has_value(candidate: &Command, key: &str, value: &str) -> bool {
    value_of(candidate, key).is_some_and(|recorded| same_value(value, recorded))
}

fn value_of<'a>(command: &'a Command, key: &str) -> Option<&'a str> {
    command
        .args
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value.as_str())
}

/// Only what a router has been seen to write differently from how it was
/// told, or writes in a form of its own: a MAC address in capitals, an address
/// in its shortest form, and with the prefix length it chose when it was given
/// none, a duration in other units, and a boolean as yes or no.
fn same_value(asked: &str, recorded: &str) -> bool {
    asked == recorded
        || (is_mac_address(asked) && asked.eq_ignore_ascii_case(recorded))
        || same_address(asked, recorded)
        || both(duration_of, asked, recorded)
        || both(boolean_of, asked, recorded)
}

fn both<T: PartialEq>(parse: fn(&str) -> Option<T>, asked: &str, recorded: &str) -> bool {
    match (parse(asked), parse(recorded)) {
        (Some(asked), Some(recorded)) => asked == recorded,
        _ => false,
    }
}

fn is_mac_address(value: &str) -> bool {
    let pairs: Vec<&str> = value.split(':').collect();
    pairs.len() == 6
        && pairs
            .iter()
            .all(|pair| pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn same_address(asked: &str, recorded: &str) -> bool {
    match (address_of(asked), address_of(recorded)) {
        (Some((asked, asked_length)), Some((recorded, recorded_length))) => {
            asked == recorded
                && (asked_length == recorded_length
                    || (asked_length.is_none() && recorded_length.is_some()))
        }
        _ => false,
    }
}

/// An address, and its prefix length if it has one.
fn address_of(value: &str) -> Option<(IpAddr, Option<u8>)> {
    match value.split_once('/') {
        Some((address, length)) => Some((address.parse().ok()?, Some(length.parse().ok()?))),
        None => Some((value.parse().ok()?, None)),
    }
}

/// RouterOS takes a duration in units, such as `1h30m` or `500ms`, and writes
/// what is under a day as a clock: `1d02:00:00`, `00:10:00`.
fn duration_of(text: &str) -> Option<Duration> {
    let mut seconds: u64 = 0;
    let mut millis: u64 = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let count: u64 = rest[..digits].parse().ok()?;
        let after = &rest[digits..];
        if after.starts_with(':') {
            let parts: Vec<u64> = rest
                .split(':')
                .map(|part| part.parse().ok())
                .collect::<Option<_>>()?;
            let [hours, minutes, secs] = parts.as_slice() else {
                return None;
            };
            seconds = seconds.checked_add(
                hours.checked_mul(3600)?.checked_add(minutes.checked_mul(60)?)?.checked_add(*secs)?,
            )?;
            break;
        }
        let (length, unit) = [
            ("ms", 0),
            ("w", 7 * 24 * 3600),
            ("d", 24 * 3600),
            ("h", 3600),
            ("m", 60),
            ("s", 1),
        ]
        .into_iter()
        .find(|(unit, _)| after.starts_with(unit))?;
        if unit == 0 {
            millis = millis.checked_add(count)?;
        } else {
            seconds = seconds.checked_add(count.checked_mul(unit)?)?;
        }
        rest = &after[length.len()..];
    }
    if text.is_empty() {
        None
    } else {
        Some(Duration::from_secs(seconds).checked_add(Duration::from_millis(millis))?)
    }
}

fn boolean_of(value: &str) -> Option<bool> {
    match value {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

/// What the most alike of what the router has says differently, which is
/// usually what to look at.
fn closest_differences(asked: &Command, has: &[Command]) -> Vec<String> {
    let shown_args = || asked.args.iter().filter(|(key, _)| shown(key));
    let alike = |candidate: &&Command| {
        shown_args()
            .filter(|(key, value)| has_value(candidate, key, value))
            .count()
    };
    if !has.iter().any(|candidate| same_kind(candidate, asked)) {
        return vec![format!(
            "The router has no {} in /{} at all.",
            if asked.verb == "set" { "add or set" } else { asked.verb.as_str() },
            asked.section
        )];
    }
    let closest = has
        .iter()
        .filter(|candidate| is_the_one(candidate, asked))
        .max_by_key(alike);
    match closest {
        None => vec![format!(
            "Nothing the router has in /{} has {}.",
            asked.section,
            asked
                .selects
                .iter()
                .map(|(key, value)| format!("{}={}", key, value))
                .collect::<Vec<_>>()
                .join(" ")
        )],
        Some(closest) => shown_args()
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

    #[test]
    fn a_wrapped_line_is_one_command_from_its_first_line() {
        assert_eq!(
            commands_in(
                Path::new("export-verbose.rsc"),
                "/tool netwatch\r\nadd comment=adguard down-script=\"/ip fi\\\r\n    rewall nat disable [find\\\r\n    \\_where comment=x]\"\r\n"
            ),
            vec![Command {
                file: PathBuf::from("export-verbose.rsc"),
                line: 2,
                section: "tool netwatch".to_string(),
                verb: "add".to_string(),
                selects: vec![],
                args: vec![
                    ("comment".to_string(), "adguard".to_string()),
                    (
                        "down-script".to_string(),
                        "/ip firewall nat disable [find where comment=x]".to_string()
                    ),
                ],
                text: "add comment=adguard down-script=\"/ip firewall nat disable [find\\_where comment=x]\"".to_string(),
            }]
        );
    }

    #[test]
    fn words_lose_their_quotes_and_escapes_and_keep_selectors() {
        assert_eq!(
            words_of(
                r#"set [ find default=yes ] comment="a b" script="x [find where c=\"d\"]\_e" mtu=1500"#
            ),
            vec![
                Word::Plain("set".to_string()),
                Word::Selector(" find default=yes ".to_string()),
                Word::Plain("comment=a b".to_string()),
                Word::Plain(r#"script=x [find where c="d"] e"#.to_string()),
                Word::Plain("mtu=1500".to_string()),
            ]
        );
    }

    #[test]
    fn brackets_in_a_word_are_part_of_it() {
        assert_eq!(
            words_of(r#"set interface=[/interface get [find comment="a b"] name] mtu=1500"#),
            vec![
                Word::Plain("set".to_string()),
                Word::Plain(r#"interface=[/interface get [find comment="a b"] name]"#.to_string()),
                Word::Plain("mtu=1500".to_string()),
            ]
        );
    }

    #[test]
    fn a_selector_asks_for_equal_values() {
        assert_eq!(
            conditions_of(" find where default-name=ether1 comment=\"a b\" "),
            vec![
                ("default-name".to_string(), "ether1".to_string()),
                ("comment".to_string(), "a b".to_string()),
            ]
        );
    }

    #[test]
    fn a_selector_asking_more_than_equal_values_asks_nothing_comparable() {
        assert_eq!(conditions_of("find comment~\"x\""), vec![]);
        assert_eq!(conditions_of("find name!=x"), vec![]);
        assert_eq!(conditions_of("find name=a or name=b"), vec![]);
        assert_eq!(conditions_of("find name=$wanted"), vec![]);
    }

    #[test]
    fn commands_carry_their_section_and_line() {
        assert_eq!(
            commands_in(Path::new("configuration.rsc"), "# a comment\n/ip firewall nat\n\nadd chain=srcnat action=masquerade\n"),
            vec![Command {
                file: PathBuf::from("configuration.rsc"),
                line: 4,
                section: "ip firewall nat".to_string(),
                verb: "add".to_string(),
                selects: vec![],
                args: vec![
                    ("chain".to_string(), "srcnat".to_string()),
                    ("action".to_string(), "masquerade".to_string()),
                ],
                text: "add chain=srcnat action=masquerade".to_string(),
            }]
        );
    }

    #[test]
    fn commands_carry_what_they_pick_out() {
        assert_eq!(
            commands_in(
                Path::new("configuration.rsc"),
                "/ip service\nset telnet address=192.168.99.0/24\nset 0 port=23\n/interface ethernet\nset [ find default-name=ether1 ] mtu=1500\n"
            ),
            vec![
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 2,
                    section: "ip service".to_string(),
                    verb: "set".to_string(),
                    selects: vec![("name".to_string(), "telnet".to_string())],
                    args: vec![("address".to_string(), "192.168.99.0/24".to_string())],
                    text: "set telnet address=192.168.99.0/24".to_string(),
                },
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 3,
                    section: "ip service".to_string(),
                    verb: "set".to_string(),
                    selects: vec![],
                    args: vec![("port".to_string(), "23".to_string())],
                    text: "set 0 port=23".to_string(),
                },
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 5,
                    section: "interface ethernet".to_string(),
                    verb: "set".to_string(),
                    selects: vec![("default-name".to_string(), "ether1".to_string())],
                    args: vec![("mtu".to_string(), "1500".to_string())],
                    text: "set [ find default-name=ether1 ] mtu=1500".to_string(),
                },
            ]
        );
    }

    #[test]
    fn a_command_on_the_line_of_its_menu_is_looked_up_and_leaves_the_menu_alone() {
        assert_eq!(
            commands_in(Path::new("configuration.rsc"), "/ip firewall nat\n/tool netwatch add host=192.168.88.9\nadd chain=srcnat\n"),
            vec![
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 2,
                    section: "tool netwatch".to_string(),
                    verb: "add".to_string(),
                    selects: vec![],
                    args: vec![("host".to_string(), "192.168.88.9".to_string())],
                    text: "/tool netwatch add host=192.168.88.9".to_string(),
                },
                Command {
                    file: PathBuf::from("configuration.rsc"),
                    line: 3,
                    section: "ip firewall nat".to_string(),
                    verb: "add".to_string(),
                    selects: vec![],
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
                vec![
                    Word::Plain("set".to_string()),
                    Word::Plain("ether1".to_string()),
                    Word::Plain("mtu=1500".to_string()),
                ]
            ))
        );
        assert_eq!(
            on_menu_line(&words_of("system reboot")),
            Some(("system".to_string(), vec![Word::Plain("reboot".to_string())]))
        );
        assert_eq!(on_menu_line(&words_of("ip firewall nat")), None);
    }

    #[test]
    fn an_export_with_every_value_spelled_out_has_what_was_asked() {
        let asked = commands_in(Path::new("configuration.rsc"), "/ip dhcp-server lease\nadd address=192.168.88.10 mac-address=a0:36:9f:28:d7:7a comment=\"dec\"\n/ipv6 address\nadd address=::1 interface=lan\n");
        let has = commands_in(Path::new("configuration.rsc"), "/ip dhcp-server lease\nadd address=192.168.88.10 comment=dec disabled=no mac-address=A0:36:9F:28:D7:7A\n/ipv6 address\nadd address=::1/64 advertise=yes interface=lan\n");
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn a_value_the_router_has_otherwise_is_missing() {
        let asked = commands_in(Path::new("configuration.rsc"), "/system identity\nset name=wanted\n");
        let has = commands_in(Path::new("configuration.rsc"), "/system identity\nset name=something-else\n");
        assert_eq!(missing(&asked, &has), vec![&asked[0]]);
    }

    #[test]
    fn two_adds_the_same_need_two_on_the_router() {
        let asked = commands_in(Path::new("configuration.rsc"), 
            "/ip firewall filter\nadd chain=input action=accept\nadd chain=input action=accept\n",
        );
        let has = commands_in(Path::new("configuration.rsc"), "/ip firewall filter\nadd action=accept chain=input disabled=no\n");
        assert_eq!(missing(&asked, &has), vec![&asked[1]]);
    }

    #[test]
    fn an_add_that_fits_many_leaves_the_one_another_needs() {
        let asked = commands_in(Path::new("configuration.rsc"), "/ip firewall filter\nadd chain=input\nadd chain=input action=drop\n");
        let has = commands_in(Path::new("configuration.rsc"), 
            "/ip firewall filter\nadd chain=input action=drop\nadd chain=input action=accept\n",
        );
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn two_sets_may_be_about_the_same_thing() {
        let asked = commands_in(Path::new("configuration.rsc"), "/interface ethernet\nset [ find default-name=ether1 ] name=wan\nset [ find name=wan ] mtu=1500\n");
        let has = commands_in(Path::new("configuration.rsc"), "/interface ethernet\nset [ find default-name=ether1 ] mtu=1500 name=wan\n");
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn what_says_what_to_do_is_not_looked_up() {
        let asked = commands_in(Path::new("configuration.rsc"), "/ip firewall filter\nremove [ find comment=old ]\n:delay 1s\n");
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
        let asked = commands_in(Path::new("configuration.rsc"), "/system identity\nset name=wanted\n");
        let has = commands_in(Path::new("configuration.rsc"), "/system identity\nset name=other\n");
        assert_eq!(
            closest_differences(&asked[0], &has),
            vec!["The closest one on the router has name=other, not wanted.".to_string()]
        );
    }

    #[test]
    fn a_script_is_not_looked_up() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            ":foreach i in={1;2} do={\n/ip address add address=\"10.0.0.$i/24\" interface=lan\n}\n",
        );
        assert_eq!(missing(&asked, &[]), Vec::<&Command>::new());
    }

    #[test]
    fn a_set_on_what_was_added_is_found_in_the_add_it_changed() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/ip firewall filter\nadd chain=input comment=x\nset [ find comment=x ] disabled=yes\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/ip firewall filter\nadd chain=input comment=x disabled=yes\n",
        );
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn a_set_on_a_named_item_is_only_answered_by_that_item() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/ip service\nset telnet address=192.168.99.0/24\nset ftp address=192.168.99.0/24\nset www address=192.168.99.0/24\nset ssh address=192.168.99.0/24\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/ip service\nset telnet address=\"\" port=23\nset ftp address=\"\"\nset www address=\"\"\nset ssh address=192.168.99.0/24\n",
        );
        assert_eq!(missing(&asked, &has), vec![&asked[0], &asked[1], &asked[2]]);
    }

    #[test]
    fn a_set_on_a_default_name_is_only_answered_by_that_one() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/interface ethernet\nset [ find default-name=ether1 ] mtu=1500\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/interface ethernet\nset [ find default-name=ether1 ] mtu=1400 name=ether1\nset [ find default-name=ether2 ] mtu=1500 name=ether2\n",
        );
        assert_eq!(missing(&asked, &has), vec![&asked[0]]);
    }

    #[test]
    fn a_secret_the_export_leaves_out_is_not_looked_up() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/ppp secret\nadd name=a password=s service=pppoe\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/ppp secret\nadd name=a profile=default service=pppoe\n",
        );
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn where_to_put_something_is_not_looked_up() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/ip firewall filter\nadd chain=input action=drop place-before=0\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/ip firewall filter\nadd action=drop chain=input\n",
        );
        assert_eq!(missing(&asked, &has), Vec::<&Command>::new());
    }

    #[test]
    fn words_spell_bytes_in_hex() {
        assert_eq!(
            words_of(r#"set comment=caf\C3\A9 name="a\41""#),
            vec![
                Word::Plain("set".to_string()),
                Word::Plain("comment=caf\u{e9}".to_string()),
                Word::Plain("name=aA".to_string()),
            ]
        );
    }

    #[test]
    fn durations_are_the_same_however_they_are_spelled() {
        assert!(same_value("10m", "00:10:00"));
        assert!(same_value("600s", "10m"));
        assert!(same_value("1d2h", "1d02:00:00"));
        assert!(same_value("1w", "7d"));
        assert!(same_value("1500ms", "1s500ms"));
        assert!(!same_value("10m", "00:10:01"));
    }

    #[test]
    fn booleans_are_the_same_as_yes_and_no() {
        assert!(same_value("true", "yes"));
        assert!(same_value("no", "false"));
        assert!(!same_value("true", "no"));
    }

    #[test]
    fn addresses_are_the_same_however_they_are_spelled() {
        assert!(same_value("2001:DB8:0::1", "2001:db8::1"));
        assert!(same_value("2001:DB8::/32", "2001:db8::/32"));
        assert!(!same_value("2001:db8::/32", "2001:db8::/48"));
        assert!(!same_value("2001:db8::1", "2001:db8::2"));
    }

    #[test]
    fn only_an_address_gets_the_length_the_router_chose() {
        assert!(!same_value("lan", "lan/24"));
    }

    #[test]
    fn the_closest_says_when_nothing_is_the_one_picked_out() {
        let asked = commands_in(
            Path::new("configuration.rsc"),
            "/ip service\nset telnet address=192.168.99.0/24\n",
        );
        let has = commands_in(
            Path::new("export-verbose.rsc"),
            "/ip service\nset ssh address=192.168.99.0/24\n",
        );
        assert_eq!(
            closest_differences(&asked[0], &has),
            vec!["Nothing the router has in /ip service has name=telnet.".to_string()]
        );
    }
}
