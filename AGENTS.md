# Promptato

Promptato is a desktop frontend for Codex built with GPUI.

## Design requirements

- Never block the UI thread. Run blocking I/O and expensive computation off the UI thread. Keep UI updates short and apply them through GPUI's UI context.
- Answer every server request exactly once, including approval requests, user questions, and dynamic tool calls. Preserve the request ID and send a protocol-appropriate response on every terminal path, including errors, cancellation, and dismissal, so no turn hangs waiting for a reply.
- Coalesce streaming deltas in the backend and publish at most one combined update per frame, preserving delta order. Apply each update to the unfinished transcript block. Keep completed blocks stable so streaming does not rerender them. Flush pending deltas before finalizing the block.

- Prefer existing GPUI Kit components, icons, and interaction primitives when they fit. Use custom elements for Promptato-specific layout and behavior.

## Rust quality rules

- Run `./scripts/check.sh` before committing. CI runs the same gate.
- Use the pinned toolchain and rustfmt settings. Compiler warnings are errors, unsafe code is forbidden, and Clippy enforces the thresholds in `clippy.toml`.
- Fix lint findings. Use a narrowly scoped `#[expect(specific_lint, reason = "concrete justification")]` only when the exception is necessary.
- Each Rust source file has a default limit of 1,000 physical lines, including blank lines and comments. Prefer splitting files. An intentional exception must appear once in the first ten lines and give the exact limit and a reason, for example `// promptato: max-lines=1500 -- generated protocol definitions kept together`.
