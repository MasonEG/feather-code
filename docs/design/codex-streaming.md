# Stream Codex replies in chat

Streaming is the default for desktop Codex chats. The goal is to show the first part of a Codex reply while the same message is still being generated. Live command output and changes to approval UX are separate work.

## Baseline behavior

Claude Code requests partial messages. ACP (including Antigravity) forwards chunks when supplied. OpenAI-compatible endpoints receive a streaming request and can also return a single response. All three feed the existing transcript, which batches redraws with a minimum interval of 40 ms.

Feather reads Codex events throughout a turn, including tool activity. In `src/backends/codex.rs`, the `agent_message` branch emits text only on `item.completed`. A turn can contain several messages. Reducing the redraw interval would leave this limitation in place.

## Transport design

Desktop chats use [Codex App Server](https://developers.openai.com/codex/app-server/) over stdio. The locally inspected CLI (0.180.0-alpha.5.1) labels app-server experimental. With the installed CLI and a loopback provider sending two text chunks, exec emitted one completed message. The app-server returned both chunks separately on a new thread and on resume.

1. **Connect.** Start one app-server child per active turn through the existing platform process helpers. Send `initialize`, then `initialized`. Use `thread/start` or `thread/resume` with the saved thread ID, then `turn/start`. Ignore historical items returned on resume. This keeps idle tabs free of extra processes. Measure startup latency and check MCP server reuse across turns.
2. **Render.** Route `item/agentMessage/delta` to Feather text deltas keyed by turn and item ID. Filter events by thread and active turn. Keep request IDs separate from notification routing. Reuse the transcript's batching, Markdown rendering and scroll behavior.
3. **Finish once.** For an item with no deltas, emit its completed text as a block. Skip an identical final snapshot. Append only a missing suffix when possible. For a corrected snapshot, replace the same keyed block. Verify replacement in archive replay, subagent traces and downstream text consumers before enabling it. Bound comparison state using existing transcript limits. Preserve tool events, reasoning summaries, usage and a single terminal result.
4. **Stop and recover.** Interrupt the active turn on Stop, with bounded process cleanup if unresponsive. Preserve partial text and mark interruptions. Ignore late events after a generation change. Fall back to exec only before submitting a turn and when settings can be preserved. After submission, surface failures and let the user decide whether to retry. Automatic replay could run tools twice.

## Implementation decisions

- An empty Extra args field selects app-server. Feather ignores the retired opt-in flag. Custom arguments select exec. Team workers keep exec because their accumulated output cannot apply a replacement snapshot.
- Startup times out after 45 seconds. Stop sends `turn/interrupt` when the turn ID is known. Closing stdin gives the child two seconds to exit before process cleanup.
- Failure during startup returns the draft and preserves the thread ID. No failed request is automatically resubmitted.
- Codex archive records preserve append semantics for coalesced deltas. A final keyed block replaces earlier text during transcript replay and fork summaries.

## Compatibility and rollout

Keep the working directory, sandbox, noninteractive approval policy, instructions, model, effort, attachments, environment and MCP overrides equivalent to exec. Keep secrets out of arguments. Route exec-only flags to the existing driver before starting. Fail closed if the selected permissions cannot be represented. Handle unexpected approval requests explicitly so the server cannot hang.

Use a fake stdio server in tests that sends a first chunk and waits for the test to observe it before releasing the rest. Cover interleaved tools, split Markdown and Unicode, final corrections, completion without deltas, cancellation, disconnects and resume. Check that saved chats reopen with one copy of each reply.

For performance checks, compare both transports on a live two-turn chat. Record time to first visible text, peak memory and idle child count. Confirm the first chunk appears before item completion, scrolling up holds position, Stop works and sandbox settings survive resume.
