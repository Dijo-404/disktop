use std::collections::{BTreeMap, BTreeSet};

pub trait CliOutput: Send + Sync {
    fn stdout(&self, message: &str);
    fn stderr(&self, message: &str);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionKind {
    Flag,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionSpec {
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub summary: &'static str,
    pub kind: OptionKind,
    pub placeholder: &'static str,
    pub choices: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperandSpec {
    pub name: &'static str,
    pub required: bool,
    pub choices: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub path: &'static [&'static str],
    pub summary: &'static str,
    pub operand: Option<OperandSpec>,
    pub options: &'static [OptionSpec],
}

const fn flag(name: &'static str, summary: &'static str) -> OptionSpec {
    OptionSpec {
        name,
        alias: None,
        summary,
        kind: OptionKind::Flag,
        placeholder: "",
        choices: &[],
    }
}

const fn value(name: &'static str, summary: &'static str, placeholder: &'static str) -> OptionSpec {
    choice(name, summary, placeholder, &[])
}

const fn choice(
    name: &'static str,
    summary: &'static str,
    placeholder: &'static str,
    choices: &'static [&'static str],
) -> OptionSpec {
    OptionSpec {
        name,
        alias: None,
        summary,
        kind: OptionKind::Value,
        placeholder,
        choices,
    }
}

const JSON_OPTION: OptionSpec = flag("json", "Write one JSON object to stdout instead of text");
const UNITS_OPTION: OptionSpec = choice(
    "units",
    "Human-readable unit base",
    "iec|si",
    &["iec", "si"],
);
const HELP_OPTION: OptionSpec = OptionSpec {
    alias: Some("h"),
    ..flag("help", "Show this help")
};
const VERSION_OPTION: OptionSpec = OptionSpec {
    alias: Some("v"),
    ..flag("version", "Show the package version")
};

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        path: &[],
        summary: "Open the dashboard, or print it as JSON without a terminal",
        operand: None,
        options: &[JSON_OPTION, UNITS_OPTION],
    },
    CommandSpec {
        path: &["devices"],
        summary: "List devices, filesystems, free space, and mounts",
        operand: None,
        options: &[JSON_OPTION, UNITS_OPTION],
    },
    CommandSpec {
        path: &["alerts", "check"],
        summary: "Check space and inode thresholds; exit 1 when reached",
        operand: None,
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            value(
                "threshold",
                "Used percentage that raises an alert",
                "PERCENT",
            ),
            flag("notify", "Also notify the desktop when one is reached"),
        ],
    },
    CommandSpec {
        path: &["scan"],
        summary: "Scan a path, index it, and save a snapshot",
        operand: Some(OperandSpec {
            name: "PATH",
            required: false,
            choices: &[],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            choice(
                "accounting",
                "Count bytes on disk or the size files claim",
                "allocated|apparent",
                &["allocated", "apparent"],
            ),
            flag(
                "cross-filesystems",
                "Descend into nested mounts instead of stopping at them",
            ),
            value(
                "throttle",
                "Hold the scan to a byte rate, for example 50MiB",
                "RATE",
            ),
            value("max-depth", "Stop descending below this depth", "DEPTH"),
            flag(
                "sudo",
                "Scan as administrator, read-only, to reach every dir",
            ),
            flag("no-sudo", "Never ask for administrator access"),
        ],
    },
    CommandSpec {
        path: &["explore"],
        summary: "Sort and filter what the last scan of a path found",
        operand: Some(OperandSpec {
            name: "PATH",
            required: false,
            choices: &[],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            choice(
                "sort",
                "Ranking column",
                "allocated|apparent|modified|name",
                &["allocated", "apparent", "modified", "name"],
            ),
            choice(
                "order",
                "Ranking direction",
                "ascending|descending",
                &["ascending", "descending"],
            ),
            choice(
                "kind",
                "Show only entries of one kind",
                "file|directory|symlink|other",
                &["file", "directory", "symlink", "other"],
            ),
            value(
                "min-size",
                "Only entries at least this large, for example 1GiB",
                "SIZE",
            ),
            value("max-size", "Only entries at most this large", "SIZE"),
            value("ext", "Only files with this extension", "EXTENSION"),
            value("name", "Only entries whose name contains this text", "TEXT"),
            value(
                "older-than",
                "Only entries not modified for this many days",
                "DAYS",
            ),
            value("limit", "Entries per page, up to 1000", "COUNT"),
            value("cursor", "Continue from a previous page", "CURSOR"),
            flag("type-totals", "Also report bytes per file extension"),
            flag("owners", "Also report bytes per owning user"),
        ],
    },
    CommandSpec {
        path: &["find"],
        summary: "Find duplicates, stale files, empty dirs, broken links",
        operand: Some(OperandSpec {
            name: "KIND",
            required: true,
            choices: &["duplicates", "stale", "empty", "broken"],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            value("path", "The directory to search within", "PATH"),
            value("limit", "Entries or groups to list, up to 1000", "COUNT"),
            value(
                "cursor",
                "Stale, empty, broken: continue from a page",
                "CURSOR",
            ),
            choice(
                "keep",
                "Duplicates: which copy of each group survives",
                "oldest|newest|in-path",
                &["oldest", "newest", "in-path"],
            ),
            value(
                "keep-under",
                "Duplicates: the directory '--keep in-path' keeps from",
                "PATH",
            ),
            value(
                "min-size",
                "Duplicates: ignore files below this size",
                "SIZE",
            ),
            value(
                "older-than",
                "Stale: not modified for this many days",
                "DAYS",
            ),
        ],
    },
    CommandSpec {
        path: &["snapshots"],
        summary: "List saved snapshots or compare two of them",
        operand: Some(OperandSpec {
            name: "ACTION",
            required: true,
            choices: &["list", "diff"],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            value("from", "The earlier snapshot ID to compare", "SNAPSHOT_ID"),
            value("to", "The later snapshot ID to compare", "SNAPSHOT_ID"),
        ],
    },
    CommandSpec {
        path: &["clean"],
        summary: "List what the detectors found, changing nothing",
        operand: None,
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            flag("dry-run", "Accepted and redundant: listing changes nothing"),
            value("category", "Show only one category of finding", "CATEGORY"),
            flag("no-sizes", "Skip measuring footprints; sizes stay unknown"),
            value("limit", "Findings to list, up to 1000", "COUNT"),
        ],
    },
    CommandSpec {
        path: &["clean", "plan"],
        summary: "Review a finding or path as a plan, changing nothing",
        operand: Some(OperandSpec {
            name: "FINDING_ID",
            required: false,
            choices: &[],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            value("path", "Review this path instead of a finding", "PATH"),
            choice(
                "operation",
                "The operation the plan fixes",
                "OPERATION",
                &[
                    "trash",
                    "permanent",
                    "empty-trash",
                    "move",
                    "compress",
                    "hardlink",
                    "manager",
                ],
            ),
            value(
                "destination",
                "Move or compress: the directory to publish into",
                "PATH",
            ),
            value(
                "keep-path",
                "Hardlink: which copy of a group survives",
                "PATH",
            ),
            value("replace", "Hardlink: the copy that becomes a link", "PATH"),
            choice(
                "source",
                "Move or compress: what becomes of the source",
                "trash|permanent",
                &["trash", "permanent"],
            ),
        ],
    },
    CommandSpec {
        path: &["clean", "apply"],
        summary: "Apply a reviewed plan, revalidating each item",
        operand: Some(OperandSpec {
            name: "PLAN_ID",
            required: true,
            choices: &[],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            flag("yes", "Confirm a reviewed plan without a terminal"),
            flag(
                "permanent",
                "Acknowledge a plan that is already irreversible",
            ),
        ],
    },
    CommandSpec {
        path: &["history"],
        summary: "Inspect the action journal",
        operand: None,
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            value("cursor", "Continue from a previous page", "CURSOR"),
            value("limit", "Records per page, up to 200", "COUNT"),
        ],
    },
    CommandSpec {
        path: &["undo"],
        summary: "Put back what a Trash action moved",
        operand: Some(OperandSpec {
            name: "ACTION_ID",
            required: true,
            choices: &[],
        }),
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            flag("yes", "Confirm the restore without a terminal"),
        ],
    },
    CommandSpec {
        path: &["report"],
        summary: "Export a JSON, CSV, or HTML report",
        operand: None,
        options: &[
            JSON_OPTION,
            UNITS_OPTION,
            choice(
                "format",
                "What to write",
                "json|csv|html",
                &["json", "csv", "html"],
            ),
            value("output", "Write to this new file instead of stdout", "FILE"),
            value(
                "path",
                "Include the stored scan that covers this path",
                "PATH",
            ),
            value("limit", "Largest entries to list, up to 1000", "COUNT"),
            flag(
                "findings",
                "Also run the detectors and include what they found",
            ),
        ],
    },
    CommandSpec {
        path: &["timer"],
        summary: "Install or remove the opt-in alert timer",
        operand: Some(OperandSpec {
            name: "ACTION",
            required: true,
            choices: &["install", "uninstall"],
        }),
        options: &[JSON_OPTION],
    },
    CommandSpec {
        path: &["completion"],
        summary: "Generate a shell completion script",
        operand: Some(OperandSpec {
            name: "SHELL",
            required: true,
            choices: &["bash", "zsh", "fish"],
        }),
        options: &[],
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommand {
    pub command: &'static CommandSpec,
    pub operand: Option<String>,
    pub flags: BTreeSet<String>,
    pub values: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseResult {
    Command(ParsedCommand),
    Help(&'static CommandSpec),
    Version,
    Error(String),
}

impl CommandSpec {
    pub fn label(&self) -> String {
        if self.path.is_empty() {
            "disktop".into()
        } else {
            self.path.join(" ")
        }
    }
}

pub fn command_options(command: &CommandSpec) -> Vec<OptionSpec> {
    let mut options = command.options.to_vec();
    options.push(HELP_OPTION);
    if command.path.is_empty() {
        options.push(VERSION_OPTION);
    }
    options
}

pub fn parse_arguments(args: &[String]) -> ParseResult {
    parse(args).unwrap_or_else(ParseResult::Error)
}

fn parse(args: &[String]) -> Result<ParseResult, String> {
    if args.iter().any(|argument| argument.contains('\u{fffd}')) {
        return Err("An argument held bytes that are not valid UTF-8, so Disktop cannot tell what it named. A path like that is reached through a finding, never typed.".into());
    }
    let positions = command_words(args);
    let words: Vec<&str> = positions
        .iter()
        .map(|&index| args[index].as_str())
        .collect();
    let command = select_command(&words).ok_or_else(|| {
        format!(
            "Unknown Disktop command '{}'. Run disktop --help.",
            words.join(" ")
        )
    })?;
    let label = command.label();
    let consumed = &positions[..command.path.len()];
    let mut remaining = args
        .iter()
        .enumerate()
        .filter(|(index, _)| !consumed.contains(index))
        .map(|(_, argument)| argument.as_str());

    let mut flags = BTreeSet::new();
    let mut values = BTreeMap::new();
    let mut operand = None;

    while let Some(argument) = remaining.next() {
        if matches!(argument, "--help" | "-h") {
            return Ok(ParseResult::Help(command));
        }
        if matches!(argument, "--version" | "-v") && command.path.is_empty() {
            return Ok(ParseResult::Version);
        }

        if !argument.starts_with('-') {
            let Some(spec) = command.operand else {
                return Err(format!(
                    "'{label}' takes no argument, but received '{argument}'."
                ));
            };
            if operand.is_some() {
                return Err(format!(
                    "'{label}' takes one {}, but received more than one.",
                    spec.name
                ));
            }
            if argument.is_empty() {
                return Err(format!(
                    "'{label}' received an empty {}, which names nothing.",
                    spec.name
                ));
            }
            operand = Some(argument.to_owned());
            continue;
        }

        let (dashed, inline) = match argument.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (argument, None),
        };
        let name = strip_dashes(dashed);
        let Some(option) = command
            .options
            .iter()
            .find(|option| option.name == name || option.alias == Some(name))
        else {
            return Err(format!(
                "'{label}' does not accept the option '{argument}'."
            ));
        };
        let name = option.name;

        if option.kind == OptionKind::Flag {
            if inline.is_some() {
                return Err(format!("'--{name}' is a flag and takes no value."));
            }
            flags.insert(name.to_owned());
            continue;
        }

        let value = inline
            .or_else(|| remaining.next().filter(|next| !next.starts_with('-')))
            .ok_or_else(|| format!("'--{name}' needs a {}.", option.placeholder))?;
        if value.is_empty() {
            return Err(format!(
                "'--{name}' received an empty {}, which names nothing.",
                option.placeholder
            ));
        }
        if !option.choices.is_empty() && !option.choices.contains(&value) {
            return Err(format!(
                "'--{name}' accepts {}, not '{value}'.",
                option.choices.join(" or ")
            ));
        }
        if values.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err(format!(
                "'--{name}' was given more than once; give it once."
            ));
        }
    }

    if flags.contains("sudo") && flags.contains("no-sudo") {
        return Err("'--sudo' and '--no-sudo' contradict each other; give one.".into());
    }
    if let Some(spec) = command.operand
        && spec.required
        && operand.is_none()
    {
        return Err(format!("'{label}' needs a {}.", spec.name));
    }

    Ok(ParseResult::Command(ParsedCommand {
        command,
        operand,
        flags,
        values,
    }))
}

fn select_command(words: &[&str]) -> Option<&'static CommandSpec> {
    COMMANDS
        .iter()
        .filter(|command| words.starts_with(command.path))
        .max_by_key(|command| command.path.len())
        .filter(|command| !command.path.is_empty() || words.is_empty())
}

fn command_words(args: &[String]) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if !argument.starts_with('-') {
            positions.push(index);
        } else if takes_value(strip_dashes(argument)) {
            index += 1;
        }
        index += 1;
    }
    positions
}

fn takes_value(name: &str) -> bool {
    COMMANDS
        .iter()
        .flat_map(|command| command.options)
        .any(|option| {
            option.kind == OptionKind::Value && (option.name == name || option.alias == Some(name))
        })
}

fn strip_dashes(argument: &str) -> &str {
    let rest = argument.strip_prefix('-').unwrap_or(argument);
    rest.strip_prefix('-').unwrap_or(rest)
}

pub fn render_help(command: &CommandSpec) -> String {
    let mut lines: Vec<String> = Vec::new();

    if command.path.is_empty() {
        lines.extend(
            [
                "Disktop: Linux terminal storage manager and analyzer",
                "",
                "Usage:",
                "  disktop [COMMAND] [OPTIONS]",
                "",
                "Commands:",
            ]
            .map(String::from),
        );
        for entry in COMMANDS.iter().filter(|entry| !entry.path.is_empty()) {
            let mut name = entry.path.join(" ");
            if let Some(operand) = entry.operand {
                name = format!("{name} {}", operand.name);
            }
            lines.push(format!("  {name:<22} {}", entry.summary));
        }
        lines.extend(
            [
                "",
                "With no command, on a terminal, Disktop opens its terminal UI (press ? in",
                "it for keys). With --json, or through a pipe, it prints the dashboard.",
                "Nothing on disk changes without a reviewed plan you confirm.",
            ]
            .map(String::from),
        );
    } else {
        let operand = match command.operand {
            None => String::new(),
            Some(operand) if operand.required => format!(" {}", operand.name),
            Some(operand) => format!(" [{}]", operand.name),
        };
        lines.extend([
            command.summary.into(),
            String::new(),
            "Usage:".into(),
            format!("  disktop {}{operand} [OPTIONS]", command.path.join(" ")),
        ]);
        if let Some(operand) = command.operand
            && !operand.choices.is_empty()
        {
            lines.push(String::new());
            lines.push(format!(
                "{} is one of: {}.",
                operand.name,
                operand.choices.join(", ")
            ));
        }
    }

    lines.extend([String::new(), "Options:".into()]);
    for option in command_options(command) {
        let name = match option.kind {
            OptionKind::Flag => format!("  --{}", option.name),
            OptionKind::Value => format!("  --{} {}", option.name, option.placeholder),
        };
        lines.push(format!("{name:<24} {}", option.summary));
    }
    lines.extend(
        [
            "",
            "Exit status: 0 complete, 1 alert threshold reached, 2 input or operational",
            "error, 3 incomplete result, 130 interrupted.",
            "",
        ]
        .map(String::from),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(args: &[&str]) -> ParseResult {
        parse_arguments(&args.iter().map(|text| text.to_string()).collect::<Vec<_>>())
    }

    fn parsed(args: &[&str]) -> ParsedCommand {
        match arguments(args) {
            ParseResult::Command(parsed) => parsed,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn refusal(args: &[&str]) -> String {
        match arguments(args) {
            ParseResult::Error(message) => message,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn command(path: &[&str]) -> &'static CommandSpec {
        COMMANDS
            .iter()
            .find(|command| command.path == path)
            .unwrap()
    }

    #[test]
    fn root_help_names_every_command() {
        let help = render_help(&COMMANDS[0]);
        for command in COMMANDS {
            assert!(help.contains(&command.path.join(" ")), "{:?}", command.path);
        }
        assert!(!help.contains("[planned]") && !help.contains("not implemented"));
        assert!(help.contains("Exit status: 0 complete, 1 alert threshold reached"));
        assert!(
            help.contains("  scan PATH              Scan a path, index it, and save a snapshot\n")
        );
    }

    #[test]
    fn operands_with_fixed_words_list_them_in_help() {
        for (path, text) in [
            ("find", "KIND is one of: duplicates, stale, empty, broken."),
            ("completion", "SHELL is one of: bash, zsh, fish."),
        ] {
            assert!(render_help(command(&[path])).contains(text));
        }
    }

    #[test]
    fn help_fits_eighty_columns() {
        for command in COMMANDS {
            for line in render_help(command).lines() {
                assert!(line.len() <= 80, "{line}");
            }
        }
    }

    #[test]
    fn the_longest_command_wins_and_option_values_are_never_commands() {
        for (args, path, option) in [
            (
                &["alerts", "check", "--threshold", "80"][..],
                &["alerts", "check"][..],
                ("threshold", "80"),
            ),
            (
                &["--threshold", "80", "alerts", "check"],
                &["alerts", "check"],
                ("threshold", "80"),
            ),
            (&["--units", "si", "devices"], &["devices"], ("units", "si")),
            (&["devices", "--units", "si"], &["devices"], ("units", "si")),
            (&["--units=si", "devices"], &["devices"], ("units", "si")),
            (&["--units", "si"], &[], ("units", "si")),
        ] {
            let parsed = parsed(args);
            assert_eq!(parsed.command.path, path, "{args:?}");
            assert_eq!(parsed.values[option.0], option.1, "{args:?}");
        }
    }

    #[test]
    fn help_and_version_short_circuit() {
        assert_eq!(
            arguments(&["devices", "--help"]),
            ParseResult::Help(command(&["devices"]))
        );
        assert_eq!(arguments(&["-h"]), ParseResult::Help(&COMMANDS[0]));
        assert_eq!(arguments(&["--version"]), ParseResult::Version);
        assert_eq!(arguments(&["-v"]), ParseResult::Version);
        assert!(refusal(&["devices", "--version"]).contains("does not accept the option"));
    }

    #[test]
    fn bad_input_is_refused_before_any_work() {
        for (args, text) in [
            (
                &["wipe-everything"][..],
                "Unknown Disktop command 'wipe-everything'. Run disktop --help.",
            ),
            (&["alerts"], "Unknown Disktop command 'alerts'"),
            (
                &["devices", "--force"],
                "'devices' does not accept the option '--force'.",
            ),
            (
                &["devices", "extra"],
                "'devices' takes no argument, but received 'extra'.",
            ),
            (
                &["devices", "--units", "furlongs"],
                "'--units' accepts iec or si, not 'furlongs'.",
            ),
            (&["report", "--format", "pdf"], "not 'pdf'."),
            (
                &["devices", "--json=yes"],
                "'--json' is a flag and takes no value.",
            ),
            (&["--units"], "'--units' needs a iec|si."),
            (
                &["devices", "--units", "--json"],
                "'--units' needs a iec|si.",
            ),
            (
                &["scan", "/a", "/b"],
                "'scan' takes one PATH, but received more than one.",
            ),
            (&["find"], "'find' needs a KIND."),
            (
                &["history", "--limit", "5", "--limit", "500"],
                "'--limit' was given more than once; give it once.",
            ),
            (
                &["clean", "plan", "--path="],
                "'--path' received an empty PATH",
            ),
            (
                &["clean", "plan", "--path", ""],
                "'--path' received an empty PATH",
            ),
            (&["scan", ""], "'scan' received an empty PATH"),
            (
                &["explore", "--min-size="],
                "'--min-size' received an empty SIZE",
            ),
            (
                &["find", "empty", "--path="],
                "'--path' received an empty PATH",
            ),
            (&["scan", "dir\u{fffd}"], "not valid UTF-8"),
            (
                &["clean", "plan", "--path", "/home/example/\u{fffd}"],
                "not valid UTF-8",
            ),
            (&["scan", "--sudo", "--no-sudo"], "contradict each other"),
        ] {
            let message = refusal(args);
            assert!(message.contains(text), "{args:?}: {message}");
        }
    }

    #[test]
    fn a_repeated_flag_is_harmless() {
        assert!(
            parsed(&["devices", "--json", "--json"])
                .flags
                .contains("json")
        );
    }

    #[test]
    fn scan_takes_either_administrator_flag() {
        for name in ["sudo", "no-sudo"] {
            let parsed = parsed(&["scan", "/srv", &format!("--{name}")]);
            assert!(parsed.flags.contains(name));
            assert_eq!(parsed.operand.as_deref(), Some("/srv"));
        }
    }
}
