use noel_parity::{
    docs_dir, fixture_dir, fixture_script_name, json_file_names, load_fixture, repo_root,
    script_dir,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const EXPECTED_FIXTURES: &[&str] = &[
    "agent-tool-loop.json",
    "anthropic-api-key.json",
    "anthropic-claude-code-oauth.json",
    "anthropic-tools.json",
    "auth-discovery.json",
    "bedrock-claude-opus-4.6.json",
    "bedrock-tools.json",
    "chord-delta.json",
    "chord-v2-contracts.json",
    "chord-v2-messages.json",
    "cli-contract.json",
    "cloudflare-ai-gateway-kimi.json",
    "codemode-declarations.json",
    "durable-afterRun.json",
    "durable-afterTools.json",
    "durable-chat.json",
    "durable-childTasks.json",
    "durable-documents.json",
    "durable-forks.json",
    "durable-harnessMany.json",
    "durable-inbox.json",
    "durable-observers.json",
    "durable-onYield.json",
    "durable-print.json",
    "durable-readOnly.json",
    "durable-taskGraph.json",
    "durable-taskRecovery.json",
    "durable-taskSignals.json",
    "durable-taskSleep.json",
    "durable-tasks.json",
    "durable-toolParks.json",
    "durable-turnLimit.json",
    "error-classification.json",
    "github-copilot-gpt-6.1-sol.json",
    "google-gemini-2.5-pro.json",
    "google-tool-image-routing.json",
    "google-tools.json",
    "local-env.json",
    "local-tools.json",
    "mistral-medium.json",
    "mistral-tool-id.json",
    "mistral-tools.json",
    "model-catalog.json",
    "model-resolution.json",
    "model-thinking.json",
    "openai-codex-chatgpt-oauth.json",
    "openai-responses-tool-id.json",
    "openai-responses-tools.json",
    "openrouter-kimi.json",
    "pi-env-ssh.json",
    "pi-env.json",
    "rpc-protocol.json",
    "session-export.json",
    "settings.json",
    "skills.json",
    "slash-commands.json",
    "system-prompt.json",
    "tool-behavior.json",
    "tool-search.json",
    "tui-transcripts.json",
];

const EXPECTED_SCRIPTS: &[&str] = &[
    "agent-tool-loop-fixture.ts",
    "anthropic-oauth-fixture.ts",
    "auth-discovery-fixture.ts",
    "bedrock-fixture.ts",
    "chord-delta-fixture.ts",
    "chord-v2-contracts-fixture.ts",
    "chord-v2-messages-fixture.ts",
    "cli-contract-fixture.ts",
    "cloudflare-fixture.ts",
    "codemode-declarations-fixture.ts",
    "codex-oauth-fixture.ts",
    "copilot-fixture.ts",
    "durable-fixture.ts",
    "error-classification-fixture.ts",
    "google-fixture.ts",
    "local-env-fixture.ts",
    "local-tools-fixture.ts",
    "mistral-fixture.ts",
    "model-catalog-fixture.ts",
    "model-resolution-fixture.ts",
    "model-thinking-fixture.ts",
    "openai-tools-fixture.ts",
    "openrouter-fixture.ts",
    "pi-env-fixture.ts",
    "pi-env-ssh-fixture.ts",
    "rpc-protocol-fixture.ts",
    "session-export-fixture.ts",
    "settings-fixture.ts",
    "skills-fixture.ts",
    "slash-command-fixture.ts",
    "system-prompt-fixture.ts",
    "tool-behavior-fixture.ts",
    "tool-search-fixture.ts",
    "tui-transcript-fixture.ts",
];

#[test]
fn fixture_and_script_inventory_is_declared() {
    let fixtures = json_file_names(fixture_dir());
    assert_eq!(fixtures, EXPECTED_FIXTURES);

    let mut scripts = fs::read_dir(script_dir())
        .expect("read script dir")
        .map(|entry| entry.expect("read dir entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| name.ends_with("-fixture.ts"))
        .collect::<Vec<_>>();
    scripts.sort();
    assert_eq!(scripts, EXPECTED_SCRIPTS);
}

#[test]
fn fixtures_have_source_metadata_and_payloads() {
    for fixture_name in EXPECTED_FIXTURES {
        let fixture = load_fixture(fixture_name);
        let source = fixture
            .get("source")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{fixture_name} missing source object"));
        assert_eq!(
            source.get("repository").and_then(Value::as_str),
            Some("https://github.com/earendil-works/pi")
        );
        assert_eq!(
            source.get("ref").and_then(Value::as_str),
            Some(expected_ref(fixture_name).as_str()),
            "{fixture_name} source.ref"
        );
        let script = fixture_script_name(&fixture);
        assert!(
            EXPECTED_SCRIPTS.contains(&script),
            "{fixture_name} references undeclared script {script}"
        );
        let object = fixture.as_object().expect("fixture root object");
        assert!(
            object.keys().any(|key| key != "source"),
            "{fixture_name} must contain data beyond source metadata"
        );
    }
}

#[test]
fn every_script_output_is_committed() {
    let mut by_script: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for fixture_name in EXPECTED_FIXTURES {
        let fixture = load_fixture(fixture_name);
        by_script
            .entry(fixture_script_name(&fixture).to_string())
            .or_default()
            .insert(fixture_name.to_string());
    }

    let expected = [
        (
            "agent-tool-loop-fixture.ts",
            fixture_set(&["agent-tool-loop.json"]),
        ),
        (
            "anthropic-oauth-fixture.ts",
            fixture_set(&[
                "anthropic-api-key.json",
                "anthropic-claude-code-oauth.json",
                "anthropic-tools.json",
            ]),
        ),
        (
            "auth-discovery-fixture.ts",
            fixture_set(&["auth-discovery.json"]),
        ),
        (
            "bedrock-fixture.ts",
            fixture_set(&["bedrock-claude-opus-4.6.json", "bedrock-tools.json"]),
        ),
        ("chord-delta-fixture.ts", fixture_set(&["chord-delta.json"])),
        (
            "chord-v2-contracts-fixture.ts",
            fixture_set(&["chord-v2-contracts.json"]),
        ),
        (
            "chord-v2-messages-fixture.ts",
            fixture_set(&["chord-v2-messages.json"]),
        ),
        (
            "cli-contract-fixture.ts",
            fixture_set(&["cli-contract.json"]),
        ),
        (
            "cloudflare-fixture.ts",
            fixture_set(&["cloudflare-ai-gateway-kimi.json"]),
        ),
        (
            "codemode-declarations-fixture.ts",
            fixture_set(&["codemode-declarations.json"]),
        ),
        (
            "codex-oauth-fixture.ts",
            fixture_set(&["openai-codex-chatgpt-oauth.json"]),
        ),
        (
            "copilot-fixture.ts",
            fixture_set(&["github-copilot-gpt-6.1-sol.json"]),
        ),
        (
            "error-classification-fixture.ts",
            fixture_set(&["error-classification.json"]),
        ),
        (
            "durable-fixture.ts",
            fixture_set(&[
                "durable-afterRun.json",
                "durable-afterTools.json",
                "durable-chat.json",
                "durable-childTasks.json",
                "durable-documents.json",
                "durable-forks.json",
                "durable-harnessMany.json",
                "durable-inbox.json",
                "durable-observers.json",
                "durable-onYield.json",
                "durable-print.json",
                "durable-readOnly.json",
                "durable-taskGraph.json",
                "durable-taskRecovery.json",
                "durable-taskSignals.json",
                "durable-taskSleep.json",
                "durable-tasks.json",
                "durable-toolParks.json",
                "durable-turnLimit.json",
            ]),
        ),
        (
            "google-fixture.ts",
            fixture_set(&[
                "google-gemini-2.5-pro.json",
                "google-tool-image-routing.json",
                "google-tools.json",
            ]),
        ),
        ("local-env-fixture.ts", fixture_set(&["local-env.json"])),
        ("local-tools-fixture.ts", fixture_set(&["local-tools.json"])),
        (
            "mistral-fixture.ts",
            fixture_set(&[
                "mistral-medium.json",
                "mistral-tool-id.json",
                "mistral-tools.json",
            ]),
        ),
        (
            "model-catalog-fixture.ts",
            fixture_set(&["model-catalog.json"]),
        ),
        (
            "model-resolution-fixture.ts",
            fixture_set(&["model-resolution.json"]),
        ),
        (
            "model-thinking-fixture.ts",
            fixture_set(&["model-thinking.json"]),
        ),
        (
            "openai-tools-fixture.ts",
            fixture_set(&[
                "openai-responses-tool-id.json",
                "openai-responses-tools.json",
            ]),
        ),
        (
            "openrouter-fixture.ts",
            fixture_set(&["openrouter-kimi.json"]),
        ),
        ("pi-env-fixture.ts", fixture_set(&["pi-env.json"])),
        ("pi-env-ssh-fixture.ts", fixture_set(&["pi-env-ssh.json"])),
        (
            "rpc-protocol-fixture.ts",
            fixture_set(&["rpc-protocol.json"]),
        ),
        (
            "session-export-fixture.ts",
            fixture_set(&["session-export.json"]),
        ),
        ("settings-fixture.ts", fixture_set(&["settings.json"])),
        ("skills-fixture.ts", fixture_set(&["skills.json"])),
        (
            "slash-command-fixture.ts",
            fixture_set(&["slash-commands.json"]),
        ),
        (
            "system-prompt-fixture.ts",
            fixture_set(&["system-prompt.json"]),
        ),
        (
            "tool-behavior-fixture.ts",
            fixture_set(&["tool-behavior.json"]),
        ),
        ("tool-search-fixture.ts", fixture_set(&["tool-search.json"])),
        (
            "tui-transcript-fixture.ts",
            fixture_set(&["tui-transcripts.json"]),
        ),
    ]
    .into_iter()
    .map(|(script, fixtures)| (script.to_string(), fixtures))
    .collect::<BTreeMap<_, _>>();

    assert_eq!(by_script, expected);
}

/// The upstream ref a fixture records: `main`, except for Chord v2's, which
/// follow `CHORD2_REFERENCE_REF` in the Makefile.
fn expected_ref(fixture_name: &str) -> String {
    if fixture_name.starts_with("chord-v2-") {
        let makefile = fs::read_to_string(repo_root().join("Makefile")).expect("read Makefile");
        return makefile
            .lines()
            .find_map(|line| line.strip_prefix("CHORD2_REFERENCE_REF ?= "))
            .expect("the Makefile pins Chord v2")
            .trim()
            .to_string();
    }
    "main".to_string()
}

fn fixture_set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

#[test]
fn provider_request_headers_are_redacted() {
    for fixture_name in EXPECTED_FIXTURES {
        let fixture = load_fixture(fixture_name);
        let Some(headers) = fixture
            .pointer("/request/headers")
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (name, value) in headers {
            let Some(value) = value.as_str() else {
                continue;
            };
            let header = name.to_ascii_lowercase();
            if header.contains("authorization") || header.contains("api-key") {
                assert!(
                    value.contains("<redacted>"),
                    "{fixture_name} header {name} must be redacted"
                );
            }
        }
    }
}

#[test]
fn committed_fixtures_are_referenced_by_rust_parity_tests() {
    let expected = [
        ("agent-tool-loop.json", "crates/noel-core/src/tests.rs"),
        ("anthropic-api-key.json", "crates/noel-ai/src/tests.rs"),
        (
            "anthropic-claude-code-oauth.json",
            "crates/noel-ai/src/tests.rs",
        ),
        ("anthropic-tools.json", "crates/noel-ai/src/tests.rs"),
        ("auth-discovery.json", "crates/noel-config/src/tests.rs"),
        (
            "bedrock-claude-opus-4.6.json",
            "crates/noel-ai/src/tests.rs",
        ),
        ("bedrock-tools.json", "crates/noel-ai/src/tests.rs"),
        (
            "chord-delta.json",
            "crates/noel-chord/tests/chord_delta_parity.rs",
        ),
        (
            "chord-v2-contracts.json",
            "crates/noel-chord/tests/chord_v2_contracts.rs",
        ),
        (
            "chord-v2-messages.json",
            "crates/noel-chord/tests/chord_v2_messages.rs",
        ),
        ("cli-contract.json", "crates/noel-cli/src/tests.rs"),
        (
            "cloudflare-ai-gateway-kimi.json",
            "crates/noel-ai/src/tests.rs",
        ),
        (
            "codemode-declarations.json",
            "crates/noel-codemode/src/declarations.rs",
        ),
        ("error-classification.json", "crates/noel-ai/src/tests.rs"),
        (
            "durable-afterRun.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        (
            "durable-afterTools.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        ("durable-chat.json", "crates/noel-durable/tests/slice1.rs"),
        (
            "durable-childTasks.json",
            "crates/noel-durable/tests/child_tasks.rs",
        ),
        (
            "durable-documents.json",
            "crates/noel-durable/tests/documents.rs",
        ),
        ("durable-forks.json", "crates/noel-durable/tests/multi.rs"),
        (
            "durable-harnessMany.json",
            "crates/noel-durable/tests/multi.rs",
        ),
        ("durable-inbox.json", "crates/noel-durable/tests/slice1.rs"),
        (
            "durable-observers.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        (
            "durable-onYield.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        ("durable-print.json", "crates/noel-durable/tests/slice1.rs"),
        (
            "durable-readOnly.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        (
            "durable-taskGraph.json",
            "crates/noel-durable/tests/inspection.rs",
        ),
        (
            "durable-taskRecovery.json",
            "crates/noel-durable/tests/tasks.rs",
        ),
        (
            "durable-taskSignals.json",
            "crates/noel-durable/tests/tasks.rs",
        ),
        (
            "durable-taskSleep.json",
            "crates/noel-durable/tests/tasks.rs",
        ),
        ("durable-tasks.json", "crates/noel-durable/tests/tasks.rs"),
        (
            "durable-toolParks.json",
            "crates/noel-durable/tests/tool_parks.rs",
        ),
        (
            "durable-turnLimit.json",
            "crates/noel-durable/tests/slice1.rs",
        ),
        (
            "github-copilot-gpt-6.1-sol.json",
            "crates/noel-ai/src/tests.rs",
        ),
        ("google-gemini-2.5-pro.json", "crates/noel-ai/src/tests.rs"),
        (
            "google-tool-image-routing.json",
            "crates/noel-ai/src/tests.rs",
        ),
        ("google-tools.json", "crates/noel-ai/src/tests.rs"),
        (
            "local-env.json",
            "crates/noel-env/tests/local_env_conformance.rs",
        ),
        ("local-tools.json", "crates/noel-tools/src/lib.rs"),
        ("mistral-medium.json", "crates/noel-ai/src/tests.rs"),
        ("mistral-tool-id.json", "crates/noel-ai/src/tests.rs"),
        ("mistral-tools.json", "crates/noel-ai/src/tests.rs"),
        ("model-catalog.json", "crates/noel-ai/src/catalog.rs"),
        (
            "model-resolution.json",
            "crates/noel-config/src/model_resolver.rs",
        ),
        ("model-thinking.json", "crates/noel-ai/src/catalog.rs"),
        (
            "openai-codex-chatgpt-oauth.json",
            "crates/noel-ai/src/tests.rs",
        ),
        (
            "openai-responses-tool-id.json",
            "crates/noel-ai/src/tests.rs",
        ),
        ("openai-responses-tools.json", "crates/noel-ai/src/tests.rs"),
        ("openrouter-kimi.json", "crates/noel-ai/src/tests.rs"),
        (
            "pi-env-ssh.json",
            "crates/noel-env-daemon/tests/ssh_deploy.rs",
        ),
        (
            "pi-env.json",
            "crates/noel-env-daemon/tests/pi_env_golden.rs",
        ),
        ("rpc-protocol.json", "crates/noel-cli/tests/rpc_parity.rs"),
        ("session-export.json", "crates/noel-core/src/tests.rs"),
        ("settings.json", "crates/noel-config/src/tests.rs"),
        ("skills.json", "crates/noel-config/src/skills.rs"),
        ("slash-commands.json", "crates/noel-tui/src/lib.rs"),
        (
            "system-prompt.json",
            "crates/noel-core/src/system_prompt.rs",
        ),
        (
            "tool-behavior.json",
            "crates/noel-core/src/tool_parity_tests.rs",
        ),
        ("tool-search.json", "crates/noel-codemode/src/search.rs"),
        ("tui-transcripts.json", "crates/noel-tui/src/lib.rs"),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();

    assert_eq!(
        expected.keys().copied().collect::<Vec<_>>(),
        EXPECTED_FIXTURES
    );

    for (fixture_name, source_path) in expected {
        let path = repo_root().join(source_path);
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        assert!(
            source.contains(fixture_name),
            "{source_path} must reference {fixture_name}"
        );
    }
}

#[test]
fn parity_docs_track_every_fixture_and_non_parity_decisions() {
    let status =
        fs::read_to_string(docs_dir().join("parity-status.md")).expect("read parity status doc");
    for fixture_name in EXPECTED_FIXTURES {
        assert!(
            status.contains(fixture_name),
            "parity-status.md must mention {fixture_name}"
        );
    }

    let non_parity = fs::read_to_string(docs_dir().join("non-parity-register.md"))
        .expect("read non-parity register");
    assert!(non_parity.contains("## Active Non-Parity Decisions"));
}

/// Light sanity check of the upstream RPC goldens. The record-by-record
/// comparison with noel's RPC mode is `crates/noel-cli/tests/rpc_parity.rs`.
#[test]
fn rpc_protocol_fixture_parses_and_every_run_settles() {
    let fixture = load_fixture("rpc-protocol.json");
    let scenarios = fixture["scenarios"].as_array().expect("scenarios");
    assert!(!scenarios.is_empty());
    for scenario in scenarios {
        let name = scenario["name"].as_str().expect("scenario name");
        let records = scenario["records"].as_array().expect("records");
        let commands = scenario["commands"].as_array().expect("commands");
        assert!(!commands.is_empty(), "{name} sends no commands");
        for command in commands {
            let after = command["afterRecords"].as_u64().expect("afterRecords");
            assert!(after as usize <= records.len(), "{name}: {command}");
        }
        let types = records
            .iter()
            .map(|record| record["type"].as_str().expect("record type"))
            .collect::<Vec<_>>();
        if !types.contains(&"agent_start") {
            continue;
        }
        let last_lifecycle = types
            .iter()
            .rev()
            .find(|kind| matches!(**kind, "agent_start" | "agent_end" | "agent_settled"));
        assert_eq!(
            last_lifecycle,
            Some(&"agent_settled"),
            "{name} starts a run that never settles"
        );
    }
}

/// The model catalog's recorded sources (`model-catalog-sources/`): every
/// listing `snapshot.json` names is present, parses, and matches the hash
/// recorded for it, so a half-applied re-recording cannot ship, and the
/// catalog built from it in the image is the one the fixture was made from.
#[test]
fn model_catalog_sources_recording_is_intact() {
    let dir = fixture_dir().join("model-catalog-sources");
    let snapshot: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("snapshot.json")).expect("read snapshot.json"),
    )
    .expect("snapshot.json parses");
    let recorded_at = snapshot["recordedAt"]
        .as_str()
        .expect("snapshot.recordedAt");
    assert!(!recorded_at.is_empty(), "snapshot.recordedAt is set");

    let sources = snapshot["sources"]
        .as_array()
        .expect("snapshot.sources is an array");
    // models.dev twice, OpenRouter three times, the Vercel AI Gateway, NVIDIA
    // NIM and Radius: what generate-models fetches.
    assert_eq!(sources.len(), 8, "eight recorded listings");

    let mut names = BTreeSet::new();
    for source in sources {
        let name = source["name"].as_str().expect("source.name");
        let url = source["url"].as_str().expect("source.url");
        let file = source["file"].as_str().expect("source.file");
        assert_eq!(file, format!("{name}.json"), "{name}: file is its name");
        assert!(url.starts_with("https://"), "{name}: {url}");
        assert!(names.insert(name.to_owned()), "{name} listed twice");

        let path: &Path = &dir.join(file);
        let body = fs::read(path).unwrap_or_else(|error| panic!("{file}: {error}"));
        let digest = Sha256::digest(&body)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            digest,
            source["sha256"].as_str().expect("source.sha256"),
            "{file}: SHA-256"
        );
        serde_json::from_slice::<Value>(&body)
            .unwrap_or_else(|error| panic!("{file} is not JSON: {error}"));
    }

    // The fixture was built from this recording, not from an older one.
    let catalog = load_fixture("model-catalog.json");
    assert_eq!(
        catalog["source"]["catalogSources"]["recordedAt"].as_str(),
        Some(recorded_at),
        "model-catalog.json was built from this recording"
    );
}
