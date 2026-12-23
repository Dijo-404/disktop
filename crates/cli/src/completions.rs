use crate::parser::{COMMANDS, CommandSpec, OptionKind, OptionSpec, command_options};
use std::collections::BTreeSet;

pub const SHELLS: [&str; 3] = ["bash", "zsh", "fish"];

pub fn is_shell(value: &str) -> bool {
    SHELLS.contains(&value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueCompletion {
    Words(&'static [&'static str]),
    Path,
    None,
}

pub fn option_completion(option: &OptionSpec) -> ValueCompletion {
    value_completion(option.placeholder, option.choices)
}

pub fn operand_completion(command: &CommandSpec) -> ValueCompletion {
    command.operand.map_or(ValueCompletion::None, |operand| {
        value_completion(operand.name, operand.choices)
    })
}

fn value_completion(name: &str, choices: &'static [&'static str]) -> ValueCompletion {
    if !choices.is_empty() {
        ValueCompletion::Words(choices)
    } else if matches!(name, "PATH" | "FILE") {
        ValueCompletion::Path
    } else {
        ValueCompletion::None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionChild {
    pub word: &'static str,
    pub summary: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionNode {
    pub words: &'static [&'static str],
    pub children: Vec<CompletionChild>,
    pub command: Option<&'static CommandSpec>,
}

impl CompletionNode {
    fn label(&self) -> String {
        self.words.join(" ")
    }

    fn options(&self) -> Vec<OptionSpec> {
        self.command.map(command_options).unwrap_or_default()
    }

    fn value_options(&self) -> impl Iterator<Item = OptionSpec> {
        self.options()
            .into_iter()
            .filter(|option| option.kind == OptionKind::Value)
    }

    fn operand(&self) -> ValueCompletion {
        self.command
            .map_or(ValueCompletion::None, operand_completion)
    }

    fn option_labels(&self, option: &OptionSpec) -> String {
        option_flags(option)
            .iter()
            .map(|flag| shell_quote(&format!("{}|{flag}", self.label())))
            .collect::<Vec<_>>()
            .join("|")
    }
}

pub fn completion_tree() -> Vec<CompletionNode> {
    let mut nodes: Vec<CompletionNode> = Vec::new();
    for command in COMMANDS {
        for (depth, word) in command.path.iter().enumerate() {
            let prefix = &command.path[..=depth];
            let summary = COMMANDS
                .iter()
                .find(|candidate| candidate.path == prefix)
                .unwrap_or(command)
                .summary;
            let children = &mut node(&mut nodes, &command.path[..depth]).children;
            if !children.iter().any(|child| child.word == *word) {
                children.push(CompletionChild { word, summary });
            }
        }
        node(&mut nodes, command.path).command = Some(command);
    }
    nodes
}

fn node<'a>(
    nodes: &'a mut Vec<CompletionNode>,
    words: &'static [&'static str],
) -> &'a mut CompletionNode {
    let index = nodes
        .iter()
        .position(|node| node.words == words)
        .unwrap_or_else(|| {
            nodes.push(CompletionNode {
                words,
                children: Vec::new(),
                command: None,
            });
            nodes.len() - 1
        });
    &mut nodes[index]
}

pub fn completion_script(shell: &str) -> String {
    let tree = completion_tree();
    match shell {
        "bash" => bash_script(&tree),
        "zsh" => zsh_script(&tree),
        _ => fish_script(&tree),
    }
}

fn fill(template: &str, sections: &[(&str, String)]) -> String {
    sections
        .iter()
        .fold(template.to_owned(), |script, (marker, text)| {
            script.replace(marker, text)
        })
}

fn value_option_names(tree: &[CompletionNode], separator: &str) -> String {
    tree.iter()
        .flat_map(CompletionNode::value_options)
        .flat_map(|option| option_flags(&option))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(separator)
}

fn option_flags(option: &OptionSpec) -> Vec<String> {
    let mut flags = vec![format!("--{}", option.name)];
    flags.extend(option.alias.map(|alias| format!("-{alias}")));
    flags
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn lines(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join("\n")
}

fn with_children(tree: &[CompletionNode]) -> impl Iterator<Item = &CompletionNode> {
    tree.iter().filter(|node| !node.children.is_empty())
}

fn bash_script(tree: &[CompletionNode]) -> String {
    let case =
        |label: String, reply: &str| format!("        {label}) echo {} ;;", shell_quote(reply));
    let key = |node: &CompletionNode| shell_quote(&node.label());
    fill(
        include_str!("completions/disktop.bash"),
        &[
            ("@value-options@", value_option_names(tree, "|")),
            (
                "@children@",
                lines(with_children(tree).map(|node| {
                    let words: Vec<_> = node.children.iter().map(|child| child.word).collect();
                    case(key(node), &words.join(" "))
                })),
            ),
            (
                "@options@",
                lines(
                    tree.iter()
                        .filter(|node| node.command.is_some())
                        .map(|node| {
                            let flags: Vec<_> =
                                node.options().iter().flat_map(option_flags).collect();
                            case(key(node), &flags.join(" "))
                        }),
                ),
            ),
            (
                "@operands@",
                lines(tree.iter().filter_map(|node| {
                    bash_spec(node.operand()).map(|spec| case(key(node), &spec))
                })),
            ),
            (
                "@option-values@",
                lines(tree.iter().flat_map(|node| {
                    node.value_options().filter_map(move |option| {
                        bash_spec(option_completion(&option))
                            .map(|spec| case(node.option_labels(&option), &spec))
                    })
                })),
            ),
        ],
    )
}

fn bash_spec(completion: ValueCompletion) -> Option<String> {
    match completion {
        ValueCompletion::Words(words) => Some(format!("words {}", words.join(" "))),
        ValueCompletion::Path => Some("path".into()),
        ValueCompletion::None => None,
    }
}

fn describe_entry(name: &str, summary: &str) -> String {
    shell_quote(&format!("{}:{summary}", name.replace(':', "\\:")))
}

fn zsh_reply(completion: ValueCompletion) -> Option<String> {
    match completion {
        ValueCompletion::Words(words) => {
            let words: Vec<_> = words.iter().map(|word| shell_quote(word)).collect();
            Some(format!("compadd -- {}", words.join(" ")))
        }
        ValueCompletion::Path => Some("_files".into()),
        ValueCompletion::None => None,
    }
}

fn zsh_script(tree: &[CompletionNode]) -> String {
    let key = |node: &CompletionNode| shell_quote(&node.label());
    let child_labels: Vec<_> = tree
        .iter()
        .flat_map(|node| {
            node.children
                .iter()
                .map(|child| shell_quote(&format!("{}|{}", node.label(), child.word)))
        })
        .collect();
    fill(
        include_str!("completions/disktop.zsh"),
        &[
            ("@value-options@", value_option_names(tree, "|")),
            ("@child-labels@", child_labels.join("|")),
            (
                "@option-values@",
                lines(tree.iter().flat_map(|node| {
                    node.value_options().filter_map(|option| {
                        zsh_reply(option_completion(&option)).map(|reply| {
                            format!("      ({}) {reply} ;;", node.option_labels(&option))
                        })
                    })
                })),
            ),
            (
                "@options@",
                lines(
                    tree.iter()
                        .filter(|node| node.command.is_some())
                        .map(|node| {
                            let entries: Vec<_> = node
                                .options()
                                .iter()
                                .flat_map(|option| {
                                    option_flags(option)
                                        .into_iter()
                                        .map(|flag| describe_entry(&flag, option.summary))
                                })
                                .collect();
                            format!(
                                "      ({}) candidates=({}) ;;",
                                key(node),
                                entries.join(" ")
                            )
                        }),
                ),
            ),
            (
                "@children@",
                lines(with_children(tree).map(|node| {
                    let entries: Vec<_> = node
                        .children
                        .iter()
                        .map(|child| describe_entry(child.word, child.summary))
                        .collect();
                    format!("    ({}) candidates=({}) ;;", key(node), entries.join(" "))
                })),
            ),
            (
                "@operands@",
                lines(tree.iter().filter_map(|node| {
                    zsh_reply(node.operand()).map(|reply| format!("    ({}) {reply} ;;", key(node)))
                })),
            ),
        ],
    )
}

fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn fish_key(node: &CompletionNode) -> String {
    [&["disktop"], node.words].concat().join(".")
}

fn fish_script(tree: &[CompletionNode]) -> String {
    let child_labels: Vec<_> = tree
        .iter()
        .flat_map(|node| {
            node.children
                .iter()
                .map(|child| fish_quote(&format!("{} {}", fish_key(node), child.word)))
        })
        .collect();
    fill(
        include_str!("completions/disktop.fish"),
        &[
            ("@value-options@", value_option_names(tree, " ")),
            ("@child-labels@", child_labels.join(" ")),
            ("@completions@", lines(tree.iter().flat_map(fish_node))),
        ],
    )
}

fn fish_node(node: &CompletionNode) -> Vec<String> {
    let key = fish_key(node);
    let operand_at = format!(
        "complete -c disktop -n {}",
        fish_quote(&format!("__disktop_operand_at {key}"))
    );
    let mut lines: Vec<String> = node
        .children
        .iter()
        .map(|child| {
            format!(
                "{operand_at} -a {} -d {}",
                fish_quote(child.word),
                fish_quote(child.summary)
            )
        })
        .collect();
    match node.operand() {
        ValueCompletion::Words(words) => {
            lines.push(format!("{operand_at} -a {}", fish_quote(&words.join(" "))));
        }
        ValueCompletion::Path => lines.push(format!("{operand_at} -F")),
        ValueCompletion::None => {}
    }
    for option in node.options() {
        let mut line = format!(
            "complete -c disktop -n {}",
            fish_quote(&format!("__disktop_at {key}"))
        );
        if let Some(alias) = option.alias {
            line += &format!(" -s {alias}");
        }
        line += &format!(" -l {}", option.name);
        if option.kind == OptionKind::Value {
            line += &match option_completion(&option) {
                ValueCompletion::Words(words) => {
                    format!(" -x -a {}", fish_quote(&words.join(" ")))
                }
                ValueCompletion::Path => " -r -F".into(),
                ValueCompletion::None => " -x".into(),
            };
        }
        lines.push(format!("{line} -d {}", fish_quote(option.summary)));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("disktop-completion-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn script(&self, shell: &str) -> PathBuf {
            let path = self.0.join(format!("disktop.{}", shell));
            std::fs::write(&path, completion_script(shell)).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn available(shell: &str) -> bool {
        Command::new(shell)
            .args(["-c", "exit 0"])
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn run(command: &mut Command) -> Vec<String> {
        let output = command.output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.is_empty(), "{errors}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect()
    }

    fn sorted(mut words: Vec<String>) -> Vec<String> {
        words.sort();
        words
    }

    #[test]
    fn every_script_parses_without_running() {
        let scratch = Scratch::new("syntax");
        for (shell, flag) in [("bash", "-n"), ("zsh", "-n"), ("fish", "--no-execute")] {
            if available(shell) {
                run(Command::new(shell).arg(flag).arg(scratch.script(shell)));
            }
        }
    }

    #[test]
    fn every_word_and_option_is_in_every_script() {
        for shell in SHELLS {
            let script = completion_script(shell);
            let unfilled = script
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0].is_ascii_lowercase() && pair[1] == b'@');
            assert!(!unfilled, "{shell:?} has an unfilled section");
            for command in COMMANDS {
                for word in command.path {
                    assert!(script.contains(word), "{shell:?} {word}");
                }
                for option in command_options(command) {
                    let needle = match shell {
                        "fish" => format!("-l {} ", option.name),
                        _ => format!("--{}", option.name),
                    };
                    assert!(script.contains(&needle), "{shell:?} {needle}");
                    for choice in option.choices {
                        assert!(script.contains(choice), "{shell:?} {choice}");
                    }
                }
                for choice in command.operand.iter().flat_map(|operand| operand.choices) {
                    assert!(script.contains(choice), "{shell:?} {choice}");
                }
            }
        }
    }

    #[test]
    fn only_what_names_a_file_completes_file_names() {
        let names: BTreeSet<_> = COMMANDS
            .iter()
            .flat_map(|command| command.options)
            .filter(|option| option_completion(option) == ValueCompletion::Path)
            .map(|option| option.name)
            .collect();
        let expected = [
            "destination",
            "keep-path",
            "keep-under",
            "output",
            "path",
            "replace",
        ];
        assert_eq!(names, BTreeSet::from(expected));

        for (path, completion) in [
            (&["scan"][..], ValueCompletion::Path),
            (&["explore"], ValueCompletion::Path),
            (
                &["find"],
                ValueCompletion::Words(&["duplicates", "stale", "empty", "broken"]),
            ),
            (&["snapshots"], ValueCompletion::Words(&["list", "diff"])),
            (
                &["timer"],
                ValueCompletion::Words(&["install", "uninstall"]),
            ),
            (
                &["completion"],
                ValueCompletion::Words(&["bash", "zsh", "fish"]),
            ),
            (&["clean", "apply"], ValueCompletion::None),
        ] {
            let command = COMMANDS
                .iter()
                .find(|command| command.path == path)
                .unwrap();
            assert_eq!(operand_completion(command), completion, "{path:?}");
        }
    }

    #[test]
    fn the_tree_has_a_node_for_words_that_only_lead_to_commands() {
        let tree = completion_tree();
        for (word, children, is_command) in [
            ("alerts", &["check"][..], false),
            ("clean", &["plan", "apply"], true),
        ] {
            let node = tree.iter().find(|node| node.words == [word]).unwrap();
            let words: Vec<_> = node.children.iter().map(|child| child.word).collect();
            assert_eq!(words, children);
            assert_eq!(node.command.is_some(), is_command);
        }
    }

    const BASH_DRIVER: &str = r##"
source "$1"
shift
COMP_WORDS=("$@")
COMP_CWORD=$((${#COMP_WORDS[@]} - 1))
_disktop
printf '%s\n' "${COMPREPLY[@]}"
"##;

    fn bash_complete(script: &Path, directory: &Path, words: &[&str]) -> Vec<String> {
        run(Command::new("bash")
            .args(["--noprofile", "--norc", "-c", BASH_DRIVER, "driver"])
            .arg(script)
            .arg("disktop")
            .args(words)
            .current_dir(directory))
    }

    #[test]
    fn bash_completes_words_options_values_and_files() {
        if !available("bash") {
            return;
        }
        let scratch = Scratch::new("bash");
        let script = scratch.script("bash");
        let complete = |words: &[&str]| bash_complete(&script, &scratch.0, words);

        let root = complete(&[""]);
        for command in COMMANDS.iter().filter(|command| !command.path.is_empty()) {
            assert!(root.iter().any(|word| word == command.path[0]));
        }
        for (words, expected) in [
            (&["alerts", ""][..], &["check"][..]),
            (&["clean", ""], &["apply", "plan"]),
            (&["find", ""], &["broken", "duplicates", "empty", "stale"]),
            (&["find", "st"], &["stale"]),
            (&["snapshots", ""], &["diff", "list"]),
            (&["timer", ""], &["install", "uninstall"]),
            (&["completion", ""], &["bash", "fish", "zsh"]),
            (&["find", "stale", ""], &[]),
            (&["report", "--format", ""], &["csv", "html", "json"]),
            (&["report", "--f"], &["--findings", "--format"]),
            (&["scan", "--no"], &["--no-sudo"]),
            (&["clean", "plan", "--operation", "h"], &["hardlink"]),
            (&["--"], &["--help", "--json", "--units", "--version"]),
            (&["--units", "si", "find", "du"], &["duplicates"]),
            (&["devices", "--units", "=", "s"], &["si"]),
            (&["devices", "--units", "="], &["iec", "si"]),
            (&["devices", "--units=s"], &["--units=si"]),
            (&["report", "--limit", ""], &[]),
            (&["bogus", ""], &[]),
        ] {
            assert_eq!(sorted(complete(words)), expected, "{words:?}");
        }
        let destination = "--destination".to_owned();
        assert!(complete(&["clean", "plan", "--"]).contains(&destination));
        assert!(!complete(&["clean", "--"]).contains(&destination));

        let files = scratch.0.join("files");
        std::fs::create_dir_all(files.join("reports-dir")).unwrap();
        std::fs::write(files.join("report one.html"), "").unwrap();
        for (words, expected) in [
            (
                &["report", "--output", "report"][..],
                &["report one.html", "reports-dir"][..],
            ),
            (&["scan", "reports"], &["reports-dir"]),
            (
                &["clean", "plan", "--path", "rep"],
                &["report one.html", "reports-dir"],
            ),
        ] {
            assert_eq!(sorted(bash_complete(&script, &files, words)), expected);
        }
    }

    const ZSH_DRIVER: &str = r##"
compdef() { :; }
compset() { :; }
compadd() { [[ $1 == -- ]] && shift; print -l -- "$@"; }
_describe() { local -a items; items=("${(@P)4}"); print -l -- "${items[@]%%:*}"; }
_files() { print -- "<files>"; }
source "$1"
shift
words=(disktop "$@")
CURRENT=${#words}
_disktop
"##;

    #[test]
    fn zsh_offers_the_same_words_with_their_summaries() {
        assert!(completion_script("zsh").contains("'report:Export a JSON, CSV, or HTML report'"));
        if !available("zsh") {
            return;
        }
        let scratch = Scratch::new("zsh");
        let script = scratch.script("zsh");
        let complete = |words: &[&str]| {
            run(Command::new("zsh")
                .args(["-f", "-c", ZSH_DRIVER, "driver"])
                .arg(&script)
                .args(words))
        };
        for (words, expected) in [
            (&["alerts", ""][..], &["check"][..]),
            (&["find", ""], &["duplicates", "stale", "empty", "broken"]),
            (&["completion", ""], &["bash", "zsh", "fish"]),
            (&["report", "--format", ""], &["json", "csv", "html"]),
            (&["report", "--output", ""], &["<files>"]),
            (&["scan", ""], &["<files>"]),
            (
                &["--units", "si", "find", ""],
                &["duplicates", "stale", "empty", "broken"],
            ),
            (&["devices", "--units=s"], &["iec", "si"]),
            (&["find", "stale", ""], &[]),
        ] {
            assert_eq!(complete(words), expected, "{words:?}");
        }
        assert!(complete(&[""]).contains(&"report".to_owned()));
        assert!(complete(&["report", "-"]).contains(&"--findings".to_owned()));
    }
}
