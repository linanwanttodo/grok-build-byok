//! Renders the engineering policy into a mode-appropriate instruction block.
//!
//! One policy file is the single source of truth; each mode gets only the
//! sections that make sense for it. A read-only mode must not be told to edit
//! files or run verification, and a compaction call must get nothing at all.

use crate::cursor::prompting::Mode;

/// Sections of `engineering.md`, in file order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Workflow,
    ToolUse,
    Rules,
    Evidence,
    CodeQuality,
    Verification,
    Safety,
    FinalResponse,
}

impl Section {
    fn heading(self) -> &'static str {
        match self {
            Self::Workflow => "## Workflow",
            Self::ToolUse => "## Tool use",
            Self::Rules => "## Rules and durable knowledge",
            Self::Evidence => "## Work from evidence",
            Self::CodeQuality => "## Code quality",
            Self::Verification => "## Verification and completion",
            Self::Safety => "## Ambiguity and safety",
            Self::FinalResponse => "## Final response",
        }
    }

    /// Whether the mode may change files at all.
    fn needs_write_access(self) -> bool {
        matches!(
            self,
            Self::Workflow | Self::CodeQuality | Self::Verification | Self::Rules
        )
    }
}

/// Modes that read and report but never edit the workspace.
fn is_read_only(mode: Mode) -> bool {
    matches!(mode, Mode::Ask | Mode::Plan)
}

/// Sections a mode receives, in policy order.
fn sections_for(mode: Mode) -> &'static [Section] {
    const READ_ONLY: [Section; 6] = [
        Section::Workflow,
        Section::ToolUse,
        Section::Rules,
        Section::Evidence,
        Section::Safety,
        Section::FinalResponse,
    ];
    match mode {
        Mode::Compaction => &[],
        Mode::Ask | Mode::Plan => &READ_ONLY,
        Mode::Agent | Mode::Debug | Mode::Multitask | Mode::Projects | Mode::Subagent => {
            &ALL_SECTIONS
        }
    }
}

/// The policy block for `mode`, or `None` when the mode gets no policy.
///
/// `policy` is the full `engineering.md` text. Sections are selected by their
/// `## ` headings, so editing the policy file never requires touching code.
pub fn render(policy: &str, mode: Mode) -> Option<String> {
    let wanted = sections_for(mode);
    if wanted.is_empty() || policy.trim().is_empty() {
        return None;
    }
    let read_only = is_read_only(mode);
    let mut output = String::new();
    let mut current: Option<Section> = None;
    for line in policy.lines() {
        if let Some(section) = ALL_SECTIONS
            .iter()
            .copied()
            .find(|section| line.trim() == section.heading())
        {
            current = Some(section);
            if !wanted.contains(&section) {
                continue;
            }
            if read_only && section.needs_write_access() {
                // Handled by the read-only rewrite below.
                continue;
            }
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(line.trim_end());
            output.push('\n');
            continue;
        }
        let Some(section) = current else {
            continue;
        };
        if !wanted.contains(&section) || (read_only && section.needs_write_access()) {
            continue;
        }
        if !line.trim().is_empty() {
            output.push_str(line.trim_end());
            output.push('\n');
        }
    }
    let output = output.trim_end();
    if output.is_empty() {
        return None;
    }
    Some(if read_only {
        format!("{output}\n{}", READ_ONLY_NOTE)
    } else {
        output.to_string()
    })
}

const ALL_SECTIONS: [Section; 8] = [
    Section::Workflow,
    Section::ToolUse,
    Section::Rules,
    Section::Evidence,
    Section::CodeQuality,
    Section::Verification,
    Section::Safety,
    Section::FinalResponse,
];

const READ_ONLY_NOTE: &str = "## Read-only mode\nThis mode does not change files. Do not edit, write, or run commands that modify the workspace; report findings and propose changes instead.";

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> &'static str {
        "# Engineering policy\n\n## Workflow\n\n1. Edit the file.\n\n## Tool use\n\n- Use Read.\n\n## Rules and durable knowledge\n\n- Save rules.\n\n## Work from evidence\n\n- Run git status.\n\n## Code quality\n\n- Keep it small.\n\n## Verification and completion\n\n- Run tests.\n\n## Ambiguity and safety\n\n- Ask when blocked.\n\n## Final response\n\n- Lead with the outcome.\n"
    }

    #[test]
    fn editing_modes_receive_every_section() {
        let rendered = render(policy(), Mode::Agent).unwrap();
        for heading in [
            "## Workflow",
            "## Tool use",
            "## Rules and durable knowledge",
            "## Work from evidence",
            "## Code quality",
            "## Verification and completion",
            "## Ambiguity and safety",
            "## Final response",
        ] {
            assert!(rendered.contains(heading), "missing {heading}:\n{rendered}");
        }
        assert!(!rendered.contains("## Read-only mode"), "{rendered}");
    }

    #[test]
    fn read_only_modes_lose_the_editing_sections() {
        for mode in [Mode::Ask, Mode::Plan] {
            let rendered = render(policy(), mode).unwrap();
            assert!(rendered.contains("## Work from evidence"), "{rendered}");
            assert!(rendered.contains("## Tool use"), "{rendered}");
            assert!(rendered.contains("## Ambiguity and safety"), "{rendered}");
            assert!(!rendered.contains("## Code quality"), "{rendered}");
            assert!(
                !rendered.contains("## Verification and completion"),
                "{rendered}"
            );
            assert!(!rendered.contains("Run tests."), "{rendered}");
            assert!(rendered.contains("## Read-only mode"), "{rendered}");
        }
    }

    #[test]
    fn compaction_receives_no_policy() {
        assert!(render(policy(), Mode::Compaction).is_none());
        assert!(render("", Mode::Agent).is_none());
    }

    #[test]
    fn rendering_is_deterministic_and_drops_unknown_text() {
        let first = render(policy(), Mode::Agent).unwrap();
        let second = render(policy(), Mode::Agent).unwrap();
        assert_eq!(first, second);
        // The top-level title and anything outside a known section are dropped.
        assert!(!first.contains("# Engineering policy"), "{first}");
    }

    #[test]
    fn the_real_policy_renders_for_every_mode_without_empty_output() {
        let policy = include_str!("../../../prompt/cursor/engineering.md");
        for mode in [
            Mode::Agent,
            Mode::Ask,
            Mode::Plan,
            Mode::Debug,
            Mode::Multitask,
            Mode::Projects,
            Mode::Subagent,
        ] {
            let rendered =
                render(policy, mode).unwrap_or_else(|| panic!("{mode:?} must receive a policy"));
            assert!(rendered.contains("## Work from evidence"), "{mode:?}");
        }
        assert!(render(policy, Mode::Compaction).is_none());
    }
}
