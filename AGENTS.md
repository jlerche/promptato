# Promptato

Promptato is a desktop frontend for Codex built with GPUI.

## Design requirements

- Never block the UI thread. Run blocking I/O and expensive computation off the UI thread. Keep UI updates short and apply them through GPUI's UI context.
- Answer every server request exactly once, including approval requests, user questions, and dynamic tool calls. Preserve the request ID and send a protocol-appropriate response on every terminal path, including errors, cancellation, and dismissal, so no turn hangs waiting for a reply.
- Coalesce streaming deltas in the backend and publish at most one combined update per frame, preserving delta order. Apply each update to the unfinished transcript block. Keep completed blocks stable so streaming does not rerender them. Flush pending deltas before finalizing the block.
