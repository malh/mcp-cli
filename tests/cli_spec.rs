use mcp_cli::cli::Cli;
use usage_rs::test as harness;

#[test]
fn cli_spec_kdl_parses_and_includes_schemas() {
    let kdl = Cli::to_kdl();
    let spec: usage_parser::Spec = kdl.parse().expect("Cli::to_kdl() must be valid KDL");
    assert_eq!(spec.bin, "mcp-cli");
    assert!(kdl.contains("exit_code 0"));
    assert!(kdl.contains("exit_code 1"));
    assert!(kdl.contains("exit_code 2"));
}

#[test]
fn mcp_cli_subcommands_parse_and_emit_json_schemas() {
    let add_argv = harness::argv([
        "-g",
        "add",
        "filesystem",
        "--command",
        "npx",
        "--arg=-y",
        "--arg",
        "@modelcontextprotocol/server-filesystem",
        "--env",
        "ROOT=${HOME}",
        "--target",
        "claude",
        "--target",
        "pi",
        "--no-sync",
    ]);
    let parsed_add =
        harness::parse(Cli::spec(), &add_argv.words(), Cli::parse_from).expect("add should parse");
    assert!(parsed_add.global);

    let check_argv = harness::argv(["check", "--probe", "--timeout", "3", "--offline", "--json"]);
    let parsed_check = harness::parse(Cli::spec(), &check_argv.words(), Cli::parse_from)
        .expect("check should parse");
    assert!(!parsed_check.global);

    let sync_argv = harness::argv([
        "sync",
        "--target",
        "cursor",
        "--dry-run",
        "--force",
        "--json",
    ]);
    let parsed_sync = harness::parse(Cli::spec(), &sync_argv.words(), Cli::parse_from)
        .expect("sync should parse");
    assert!(!parsed_sync.global);

    let search_argv = harness::argv(["search", "postgres", "--limit", "5", "--json"]);
    let parsed_search = harness::parse(Cli::spec(), &search_argv.words(), Cli::parse_from)
        .expect("search should parse");
    assert!(!parsed_search.global);

    let list_schema =
        serde_json::to_value(schemars::schema_for!(mcp_cli::mcp::types::McpListReport))
            .expect("McpListReport schema must serialize");
    for field in ["scope", "manifestPath", "defaultTargets", "servers"] {
        assert!(list_schema["properties"].get(field).is_some());
    }
}

#[test]
fn committed_usage_kdl_is_up_to_date() {
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/mcp-cli.usage.kdl"))
            .expect("mcp-cli.usage.kdl must exist");
    assert_eq!(
        committed,
        Cli::to_kdl(),
        "mcp-cli.usage.kdl is out of date; run `(cd mcp-cli && mise run render)`"
    );
}
