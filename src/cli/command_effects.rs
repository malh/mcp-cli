use std::collections::HashSet;

use usage_rs::spec::Effect::{self, Destructive, Read, Write};

use crate::cli::Cli;

const EFFECTS: &[(&str, Effect)] = &[
    ("add", Write),
    ("check", Read),
    ("completion", Read),
    ("disable", Write),
    ("enable", Write),
    ("list", Read),
    ("remove", Destructive),
    ("search", Read),
    ("sync", Write),
    ("tui", Write),
    ("usage", Read),
];

fn all_commands() -> Vec<String> {
    let mut out = Vec::new();
    collect(Cli::spec().root, &mut Vec::new(), &mut out);
    out
}

fn collect(cmd: &usage_rs::spec::CommandMeta<'_>, path: &mut Vec<String>, out: &mut Vec<String>) {
    for sub in cmd.subcommands {
        path.push(sub.cmd.name.to_string());
        out.push(path.join(" "));
        collect(sub, path, out);
        path.pop();
    }
}

#[test]
fn derived_spec_carries_declared_effects() {
    for &(path, expected) in EFFECTS {
        let mut cmd = Cli::spec().root;
        for segment in path.split(' ') {
            cmd = cmd
                .subcommands
                .iter()
                .copied()
                .find(|c| c.cmd.name == segment)
                .unwrap_or_else(|| panic!("missing command `mcp-cli {path}`"));
        }
        assert_eq!(
            cmd.extra.effect,
            Some(expected),
            "wrong effect for `mcp-cli {path}`"
        );
    }
}

#[test]
fn every_command_is_classified() {
    let known: HashSet<&str> = EFFECTS.iter().map(|(name, _)| *name).collect();
    let missing: Vec<String> = all_commands()
        .into_iter()
        .filter(|cmd| !known.contains(cmd.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "unclassified commands in src/cli/command_effects.rs:\n  {}",
        missing.join("\n  ")
    );
}

#[test]
fn no_stale_or_duplicate_classifications() {
    let present: HashSet<String> = all_commands().into_iter().collect();
    let mut seen = HashSet::new();
    for &(name, _) in EFFECTS {
        assert!(seen.insert(name), "duplicate classification for `{name}`");
        assert!(
            present.contains(name),
            "stale classification `{name}` does not match any command"
        );
    }
}
