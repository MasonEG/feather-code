---
name: teamwork-workflow
description: Structured multi-agent teamwork workflow for requirements discovery, parallel worktree-isolated implementation, code review, and adversarial challenge.
user-invocable: true
disable-model-invocation: true
---

# Teamwork Workflow

Use this workflow when coordinating multi-step engineering tasks with the `teamwork` orchestration schema (`interviewer`, `implementer`, `reviewer`, `challenger`).

## Phase 1 — Clarify & Interview
- Read relevant repository files and conventions before asking the user anything.
- When user decisions are needed (requirements, UX preferences, tradeoffs, scope), gather them via a structured multi-question interview:
  - **MCP-capable backends (Claude, Codex, Antigravity, OpenClaw/ACP):** call `ask_user_interview` (`mcp__feather-orchestrator__ask_user_interview`).
  - **CLI fallback / Gemini CLI:** invoke `"$FEATHER_ORCH_BIN" --orch-ctl interview --payload '<json>'` (or `--question`, `--options`, `--multi`).
  - Or delegate discovery to the `interviewer` slot (`teamwork:interviewer`).

## Phase 2 — Plan & Disjoint File Ownership
- Define clear interface contracts and acceptance criteria before parallel work begins.
- Assign strictly disjoint file ownership to concurrent `implementer` workers so parallel git worktrees merge cleanly without conflicts.

## Phase 3 — Parallel Worktree Implementation
- Spawn `implementer` workers (`worktree_isolation: true`) in parallel for independent milestones.
- Each worker must stay within its assigned files, write unit/integration tests covering the requirements, and run the project's check/test suite before reporting back.

## Phase 4 — Review & Adversarial Challenge
- Run `reviewer` to check spec compliance, edge cases, error handling, and idiomatic style.
- Run `challenger` to actively try to break the implementation (boundary inputs, race conditions, path traversal, resource leaks, stale state, UI/CLI parity).
- Fix any genuine defects uncovered before concluding.
