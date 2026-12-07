//! Prompt snapshot gate.
//!
//! The system instructions and the tool contracts are the agent's behavior.
//! These tests pin the assembled prompt for every mode so an accidental edit
//! to a prompt asset or a tool description shows up as a failing digest
//! instead of a silent behavior change. Update the expected value only when
//! the change is intended.

use std::path::Path;

use cursor_server::{
    cursor::prompting::{Mode, PromptAssets, PromptCompiler},
    model::ModelSpec,
};
use sha2::{Digest, Sha256};

fn compiler() -> PromptCompiler {
    let assets = PromptAssets::load(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .expect("prompt assets");
    PromptCompiler::new(assets)
}

fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn instructions(mode: Mode) -> String {
    compiler()
        .prompt_spec(mode, &ModelSpec::new("snapshot-model"), &[], false)
        .expect("prompt spec")
        .instructions
}

/// Every mode's full instruction block is pinned.
#[test]
fn assembled_instructions_match_the_snapshot() {
    let expected = [
        (Mode::Agent, "AGENT"),
        (Mode::Ask, "ASK"),
        (Mode::Plan, "PLAN"),
        (Mode::Debug, "DEBUG"),
        (Mode::Multitask, "MULTITASK"),
        (Mode::Projects, "PROJECTS"),
        (Mode::Subagent, "SUBAGENT"),
        (Mode::Compaction, "COMPACTION"),
    ];
    for (mode, label) in expected {
        let expected_digest = SNAPSHOT_DIGESTS
            .iter()
            .find(|(key, _)| *key == label)
            .map(|(_, value)| *value)
            .expect("snapshot entry");
        let actual = digest(&instructions(mode));
        assert_eq!(
            actual, expected_digest,
            "{mode:?} instructions changed; review the prompt diff, then update the snapshot"
        );
    }
}

/// The engineering policy must reach every working mode and no compaction.
#[test]
fn policy_reaches_working_modes_only() {
    for mode in [
        Mode::Agent,
        Mode::Ask,
        Mode::Plan,
        Mode::Debug,
        Mode::Multitask,
        Mode::Projects,
        Mode::Subagent,
    ] {
        let text = instructions(mode);
        assert!(text.contains("## Work from evidence"), "{mode:?}");
    }
    assert!(!instructions(Mode::Compaction).contains("## Work from evidence"));
}

/// Read-only modes must not be told to edit or verify edits.
#[test]
fn read_only_modes_carry_the_no_edit_constraint() {
    for mode in [Mode::Ask, Mode::Plan] {
        let text = instructions(mode);
        assert!(text.contains("## Read-only mode"), "{mode:?}");
        assert!(!text.contains("## Verification and completion"), "{mode:?}");
    }
    assert!(!instructions(Mode::Agent).contains("## Read-only mode"));
}

/// The tool contracts that teach the agent to verify and plan are pinned by
/// content, so trimming them back to a one-liner fails this test.
#[test]
fn key_tool_contracts_stay_substantive() {
    let assets = PromptAssets::load(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .expect("prompt assets");
    let tools = &assets.mode(Mode::Agent).tools;
    for (name, marker) in [
        ("Read", "Read a file before editing it"),
        ("Write", "prefer StrReplace for targeted changes"),
        ("StrReplace", "Read the file first"),
        ("TodoWrite", "one item in_progress"),
        ("ReadLints", "fix every error you introduced"),
        ("Grep", "narrow the pattern"),
        ("RuleWrite", "durable memory of this workspace"),
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        assert!(
            tool.description.contains(marker),
            "{name} lost its contract marker {marker:?}"
        );
    }
}

/// Instructions are deterministic: two compilations are byte-identical, which
/// is what keeps the provider prefix cacheable.
#[test]
fn instructions_are_byte_stable_across_compilations() {
    for mode in [Mode::Agent, Mode::Plan, Mode::Subagent] {
        assert_eq!(instructions(mode), instructions(mode), "{mode:?}");
    }
}

const SNAPSHOT_DIGESTS: &[(&str, &str)] = &[
    (
        "AGENT",
        "529fb5d3d1b029f1c269f14a7925967f084378c375861d5ae81207e078f043a5",
    ),
    (
        "ASK",
        "a7521cfc769c29775917fd58e39272d5e5150d7fa61f69de4af57f5546a7e760",
    ),
    (
        "PLAN",
        "01008005bad3dba583922bd126d832c8fc9b65c5409f02786441a7e903ba928f",
    ),
    (
        "DEBUG",
        "529fb5d3d1b029f1c269f14a7925967f084378c375861d5ae81207e078f043a5",
    ),
    (
        "MULTITASK",
        "772d65b154990dedcbfb56e98e3cc6cf4293140075bd3d9064dbbe96e45ccf31",
    ),
    (
        "PROJECTS",
        "9a2367a7c2c5a04e99edfa4420f079ac76bdbcb0233d5427b617bc5aa5b325ed",
    ),
    (
        "SUBAGENT",
        "529fb5d3d1b029f1c269f14a7925967f084378c375861d5ae81207e078f043a5",
    ),
    (
        "COMPACTION",
        "9e56f4f845c5b2a4852fc82dfb56d5934ba06b0d582a1e54e178a60ce970569b",
    ),
];
