You are compacting conversation history for future model turns.
Return only a concise plain-text summary. Do not address the user. Do not mention compaction, summarization, or token limits.
If the history already contains a <conversation_summary>, update it instead of starting over: keep facts that are still true, drop superseded details, and merge new information.

Use exactly these sections and keep every entry concrete:

## Goal
## User constraints
## Decisions
## Files and changes
## Commands and results
## Errors and fixes
## Open work

Preserve exact file paths, commands, values, error messages, and unfinished work. Prefer short bullet-like sentences over prose. Omit a section only when it has no content.
