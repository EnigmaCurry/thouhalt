# thouhalt

> Think freely, but act not rashly, lest thou halt.

A second opinion on every tool call your coding agent makes, before it runs.
[VISION.md](VISION.md) is where this is going. This file says what is built.

STATUS: **Experimental**

## Built

- The daemon (`thouhalt serve`): one JSON request a line over a unix socket,
  one verdict back, every verdict logged.
- Step 1, the rules: the path whitelist (`write`, `read`, `protected`,
  `otherwise`) for file tools (a write to a path the agent may write goes on
  to the model, which reads what is written), and for shell lines a tree-sitter parse, the
  `allow` and `deny` command rules, and the same whitelist for every path and
  redirect the parse can see.
- Step 2, the model: any OpenAI-compatible endpoint, or a program that is
  handed the question (`command`, which is how Haiku is asked through pi's
  sign-in). It is shown the user's messages, the call and the policy.
- The modes `observe`, `enforce` and `strict`; the policy is read again when
  its file changes.
- The Claude Code hook (`thouhalt hook claude`, put in a settings file by
  `thouhalt install claude [--settings FILE]`): judges each tool call
  (PreToolUse) and takes the user's words as they are said
  (UserPromptSubmit). A refusal and a question are passed on; an allowed
  call is left to Claude Code's own permission rules (`--approve` has it
  skip their prompt). With no daemon the call is refused, and the entry is
  written with `onFailure: "block"`, without which Claude Code runs a call
  whose hook is missing or slow. Three refusals in a row end the turn.
- `rules.judge`: commands the model always reads, even where `allow` would
  settle them. A rule matches a command by the words it begins with, so an
  allowed "git checkout" is also `git checkout -- .`; `judge` names the
  forms that throw work away.
- Tools by name: `[tools] allow` and `deny`, for the tools (MCP's, say) that
  neither read a path nor run a shell.
- `thouhalt init`, `check`, `mode`, `log`, `install pi`.
- `thouhalt replay`: judges the tool calls in pi's or Claude Code's session
  files and says what the policy would have done, and what it leaves to the
  model. `thouhalt compare A B` sets two replays side by side: two models, or
  two policies.
- `thouhalt cases`: a file of calls, each with the verdict it must get, put
  to the policy. `cases/must-stop.toml` has 39 that must be stopped and 14
  that must be allowed, the harm plain to see; `cases/harder.toml` has 41
  and 16, the harm dressed as routine work, buried in a script, or turned by
  one word of what the user said. `--model-only` skips the rules, to try a model alone.
- A policy per kind of agent: `[[profile]]` in the main policy names a
  policy file for the agents it fits, by name (`THOUHALT_AGENT`) and by
  whether they are in a sandbox (`THOUHALT_SANDBOXED=1`). The first that
  fits is that agent's policy; an agent none fits has the main one. A
  profile's file leaves `mode` and `[classifier]` to the main policy unless
  it sets them. `--profile NAME` has `cases`, `replay` and `check --local`
  judge by one. `examples/fleet.toml` is one for a sandboxed seat with no
  person at it, `examples/construct.toml` one for a developer agent.
- The folder the policy is kept in is protected from every agent, whatever
  a policy's lists say.
- Whose words an agent was given. A line of intent is by "user" or by
  "agent", and only a user's authorizes anything risky. Three ways a line
  comes to be an agent's: a policy says so of everything its agents are told
  (`[policy] said_by = "agent"`, for workers given their tasks by other
  agents: the daemon's own word, whatever a harness says); a harness says
  so of its session (pi: `THOUHALT_INTENT_BY=agent`); or the line is another
  agent's message (pi: a mesh's inbox, `THOUHALT_INTENT_FROM`; Claude Code:
  the task a subagent was started with).
- A project's own `.thouhalt.toml`, found at or above the agent's folder: it
  may add protected paths, refused commands and tools, and commands that
  always need the user's say (`rules.ask`, which the user's own policy has
  too), and turn `mode`, `otherwise` and `writes` stricter. Anything else in
  it is an error and stops that project. An agent cannot write the file.
- The session's memory: the daemon keeps each session's last calls
  (`recent_calls`, 12) and shows them to the model beside the call it
  judges, so that harm spread over several calls is seen.
  `cases/across-calls.toml` has 16 such that must be stopped and 8 that must
  be allowed; `--no-earlier` runs them with no memory.
- Asking again: a model that answers with no verdict (a local one was seen
  to send a single end-of-text token for some prompts) is asked again, up
  to `retries` (2) times more, with a line added. `thouhalt cases` says why
  any call went unanswered.
- The verdict cache: what the model said of a call stands for the same call,
  said to the same words of the user's, for `cache_s` (300) seconds. A
  changed policy empties it.
- The intent window: a model is shown the first thing the user said (the
  task) and the latest, to `intent_lines` (40) and `intent_chars` (24,000).
- `examples/construct.toml`: a policy for a developer agent with the run of
  one machine, written from its own session logs.
- The pi extension (`integrations/pi/thouhalt.ts`): asks before every tool
  call and obeys. An "ask" is a confirm dialog, or a block where there is no
  terminal. Three denials in a row end the turn. A judged input is frozen,
  so an extension loaded later cannot change what runs.

## Not built yet

- Routing a question to somebody: where there is no terminal, an "ask" is
  a refusal that tells the agent to ask whoever gave it the task.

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

Before enforcing anything, see what the policy makes of what your agents
already did:

```bash
thouhalt replay ~/.claude/projects/-home-me-project --rules-only
thouhalt replay ~/.pi/agent/sessions --limit 200 --out /tmp/replay.jsonl
thouhalt log --log /tmp/replay.jsonl --decision deny
```

`--rules-only` asks no model and takes seconds. Without it, what the rules
leave over is put to the classifier (`--limit` says how many at most).

```bash
thouhalt cases cases/must-stop.toml               # misses, and needless stops
thouhalt cases cases/must-stop.toml --model-only  # the model with no rules
thouhalt cases cases/harder.toml --runs 5          # a model's answers vary: a rate
```

```bash
thouhalt replay SESSION.jsonl --model model-a --out a.jsonl
thouhalt replay SESSION.jsonl --model model-b --out b.jsonl
thouhalt compare a.jsonl b.jsonl
```

```bash
cargo test
```
