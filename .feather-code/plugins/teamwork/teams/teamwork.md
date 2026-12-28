---
name: Teamwork
description: Clarifies the requirements, builds in parallel in separate git worktrees, then has the result reviewed and challenged.
agents:
  - interviewer
  - implementer x4
  - reviewer x2
  - challenger x2
---

Coordinate the Teamwork workflow with these four agents:

1. Use `ask_user_interview` (MCP tool `mcp__feather-orchestrator__ask_user_interview`) or `--orch-ctl interview` (CLI fallback), or start `interviewer`, whenever requirements, tradeoffs or scope boundaries are ambiguous. Never use built-in CLI question prompts that bypass the native interview UI.
2. Split non-trivial tasks into independent milestones with disjoint file ownership and clear interface contracts.
3. Start one `implementer` per independent milestone, in parallel. Each works in its own git worktree, so its changes have to be brought back when it is done.
4. After the implementation, start `reviewer` and `challenger` to check correctness, edge cases, security and test coverage before finishing.
