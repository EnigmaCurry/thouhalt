# thouhalt

> Think freely. Act rashly, and thou halt.

A second opinion on every tool call your coding agent makes, before it runs.
[VISION.md](VISION.md) is where this is going. This file says what is built.

## Built

- The daemon (`thouhalt serve`): one JSON request a line over a unix socket,
  one verdict back, every verdict logged.
- Step 1, the rules: the path whitelist (`write`, `read`, `protected`,
  `otherwise`) for file tools, and for shell lines a tree-sitter parse, the
  `allow` and `deny` command rules, and the same whitelist for every path and
  redirect the parse can see.
- Step 2, the model: any OpenAI-compatible endpoint. It is shown the user's
  messages, the call and the policy.
- The modes `observe`, `enforce` and `strict`; the policy is read again when
  its file changes.
- `thouhalt init`, `check`, `mode`, `log`, `install pi`.
- The pi extension (`integrations/pi/thouhalt.ts`): asks before every tool
  call and obeys. An "ask" is a confirm dialog, or a block where there is no
  terminal. Three denials in a row end the turn.

## Not built yet

- `thouhalt replay` and the Claude Code hook.
- A project's own `.thouhalt.toml`.
- The verdict cache.
- Intent written by another agent (`"by": "agent"`): the pi extension sends
  only what the user typed.

## Try it

```bash
cargo build --release
thouhalt init                 # ~/.config/thouhalt/config.toml, mode observe
thouhalt serve &
pi -e integrations/pi/thouhalt.ts
thouhalt log -f
```

`pi -e` gates that one session. `thouhalt install pi` gates every pi session
on the machine, and a gated session with no daemon to ask can run nothing
(unless it last heard the daemon in observe mode, or `THOUHALT_FAIL=open`):
do that only once the daemon is a service.

```bash
cargo test
```
