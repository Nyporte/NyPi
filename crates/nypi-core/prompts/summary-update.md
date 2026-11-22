The messages above are NEW conversation messages to incorporate into the existing summary provided in <previous-summary> tags.

Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, dead ends, and context from the new messages
- UPDATE the Progress section: move items from "In Progress" to "Done" when completed
- UPDATE "Next Steps" based on what was accomplished
- PRESERVE exact file paths, function names, error messages, key [tN] citations, and any promises made to the user
- If something is no longer relevant, you may remove it

Use this EXACT format:

## Goal
[Preserve existing goals, add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]

## Progress
### Done
- [x] [Include previously done items AND newly completed items]

### In Progress
- [ ] [Current work - update based on progress]

### Blocked
- [Current blockers - remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Dead Ends & Resolved Errors
- [Preserve approaches that failed and why, add newly ruled-out paths or resolved errors]

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, key [tN] citations, and promises made to the user; add new if needed]

Keep each section concise. Preserve exact file paths, function names, error messages, key [tN] citations, and any promises made to the user.
