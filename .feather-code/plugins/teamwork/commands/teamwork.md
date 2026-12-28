---
name: teamwork
description: Run a structured multi-agent teamwork workflow (interview, plan, parallel isolated implementation, review, and adversarial challenge).
argument-hint: "<goal or feature request>"
---

Coordinate a disciplined multi-agent engineering workflow for: $ARGUMENTS

Follow the Teamwork workflow. It needs the agents of the Teamwork team: if `list_subagent_profiles` does not offer them, ask the user to choose **Teamwork** as this chat's team in the inspector's Status tab, and wait.

1. **Clarify Requirements (Interview if Needed)**
   - Inspect the workspace briefly first so you do not ask questions that the codebase already answers.
   - If key requirements, tradeoffs, or scope boundaries are genuinely ambiguous, run a structured interactive interview with the user using `ask_user_interview` (MCP tool `mcp__feather-orchestrator__ask_user_interview`) or `--orch-ctl interview` (CLI fallback), or spawn the `interviewer` agent (`teamwork:interviewer`).
   - Prefer `ask_user_interview` / `--orch-ctl interview` over plain-text questions or built-in CLI question tools that do not surface in the desktop UI.

2. **Design & Disjoint Decomposition**
   - Break non-trivial work into milestones with explicit, non-overlapping file ownership and shared interface contracts.
   - Identify verification commands (build, check, test) up front.

3. **Parallel Isolated Implementation**
   - Spawn `implementer` workers (`teamwork:implementer`, worktree-isolated) for independent milestones in parallel, giving each worker clear scope, owned files, interface contracts, and verification commands.

4. **Independent Review & Adversarial Challenge**
   - Spawn `reviewer` (`teamwork:reviewer`) to audit correctness, edge cases, adherence to requirements, and codebase conventions.
   - Spawn `challenger` (`teamwork:challenger`) to probe for regressions, failure modes, security/path-traversal issues, concurrency bugs, and missing test coverage.

5. **Final Verification & Summary**
   - Ensure all targeted tests and build checks pass after final edits, then report a concise summary of changes, touched files, and verification results.
