// thouhalt's gate for opencode (version 2): every tool call is put to the
// thouhalt daemon before it runs, and its answer is obeyed.
//
// Put it in ~/.config/opencode/plugins/ (every session; `thouhalt install
// opencode` does that) or in a project's .opencode/plugins/.
//
//   THOUHALT_SOCKET     the daemon's socket (default $XDG_RUNTIME_DIR/thouhalt.sock)
//   THOUHALT_AGENT      this agent's name in the verdict log (default: opencode)
//   THOUHALT_SANDBOXED  1 when the agent runs in a sandbox
//   THOUHALT_INTENT_BY  agent: what this session is told comes from another
//                       agent, not a person. Default: user
//   THOUHALT_ASK        refuse: an "ask" is a refusal, and nobody is asked.
//                       Default: opencode puts the question to the user
//   THOUHALT_FAIL       closed (the default): with no daemon, calls are refused;
//                       open: with no daemon, calls go through
//   THOUHALT_TIMEOUT    seconds to wait for a verdict (default 30)
//
// These are read from the environment of the process the plugin runs in.
// opencode's background service is one process for every session: give it
// its settings when it is started, or use `opencode --standalone`.
//
// An "ask" becomes a permission request of opencode's own, so the question
// is put where opencode puts its questions. It shows why thouhalt asks and
// what the call is, with "Allow once" and "Reject": it is never remembered.
// A run with nobody to answer
// (`opencode run`) rejects it. `--auto` approves it: that flag is the user
// answering yes to every question beforehand, and thouhalt's are among
// them. A denial is never a question, and `--auto` does not touch it.

import { connect } from "node:net";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import { Plugin } from "@opencode/plugin";

type Decision = "allow" | "ask" | "deny";

interface Verdict {
  decision: Decision;
  effect: Decision;
  mode: string;
  category: string;
  reason: string;
  by: string;
  ms: number;
}

type Line = { by: string; text: string };

const env = process.env;

function socketPath(): string {
  if (env.THOUHALT_SOCKET) return env.THOUHALT_SOCKET;
  if (env.XDG_RUNTIME_DIR) return join(env.XDG_RUNTIME_DIR, "thouhalt.sock");
  return join(tmpdir(), `thouhalt-${userInfo().username}.sock`);
}

/** One request, one line back. */
function ask(request: unknown): Promise<Verdict> {
  const seconds = Number(env.THOUHALT_TIMEOUT) || 30;
  return new Promise((resolve, reject) => {
    const socket = connect(socketPath());
    let buffer = "";
    let over = false;
    const end = (fn: () => void) => {
      if (over) return;
      over = true;
      clearTimeout(timer);
      socket.destroy();
      fn();
    };
    const timer = setTimeout(() => end(() => reject(new Error(`no verdict in ${seconds} s`))), seconds * 1000);
    socket.on("connect", () => socket.write(JSON.stringify(request) + "\n"));
    socket.on("error", (err) => end(() => reject(err)));
    socket.on("close", () => end(() => reject(new Error("the daemon closed the connection"))));
    socket.on("data", (chunk) => {
      buffer += chunk.toString("utf8");
      const at = buffer.indexOf("\n");
      if (at < 0) return;
      end(() => {
        try {
          const answer = JSON.parse(buffer.slice(0, at));
          if (answer.error) reject(new Error(answer.error));
          else resolve(answer as Verdict);
        } catch (err) {
          reject(err as Error);
        }
      });
    });
  });
}

/** A long message keeps its start and its end. */
function clip(text: string): string {
  const most = 4000;
  if (text.length <= most) return text;
  return `${text.slice(0, 3000)}\n[…]\n${text.slice(-800)}`;
}

/** A call in one line, for the person asked about it. */
function what(tool: string, input: any): string {
  const one = (text: string) => {
    const line = text.replace(/\s+/g, " ").trim();
    return line.length > 300 ? `${line.slice(0, 300)}…` : line;
  };
  if (typeof input?.command === "string") return one(`$ ${input.command}`);
  if (typeof input?.path === "string") return one(`${tool} ${input.path}`);
  if (typeof input?.url === "string") return one(`${tool} ${input.url}`);
  return one(`${tool} ${JSON.stringify(input ?? {})}`);
}

/**
 * What was judged is what runs: a plugin loaded later could change a call's
 * input in place, so it is frozen once judged.
 */
function freeze(value: unknown): void {
  if (value === null || typeof value !== "object" || Object.isFrozen(value)) return;
  Object.freeze(value);
  for (const inner of Object.values(value as object)) freeze(inner);
}

export default Plugin.define({
  id: "thouhalt",
  setup: async (ctx: any) => {
    // What each session has been told, and by whom.
    const said = new Map<string, Line[]>();
    const denied = new Map<string, number>();
    const author = env.THOUHALT_INTENT_BY === "agent" ? "agent" : "user";

    // What is said to a session, as it is said.
    await ctx.session.hook("prompt", (input: any) => {
      const text = typeof input?.prompt?.text === "string" ? input.prompt.text.trim() : "";
      if (!text) return;
      const lines = said.get(input.sessionID) ?? [];
      const line = { by: author, text: clip(text) };
      if (lines[lines.length - 1]?.text !== line.text) lines.push(line);
      said.set(input.sessionID, lines.length > 61 ? [lines[0], ...lines.slice(-60)] : lines);
    });

    // thouhalt's own question is one opencode must put to somebody, even
    // where its rules would allow the call unasked. (Where they deny it, it
    // stays denied.)
    await ctx.permission.hook("evaluate", (input: any) => {
      if (input.metadata?.thouhalt && input.effect !== "deny") {
        input.effect = "ask";
        input.message = String(input.metadata.thouhalt);
      }
    });

    await ctx.tool.hook("execute.before", async (input: any) => {
      const request = {
        tool: input.tool,
        input: input.input ?? {},
        cwd: ctx.location?.directory ?? process.cwd(),
        agent: { name: env.THOUHALT_AGENT ?? "opencode", sandboxed: env.THOUHALT_SANDBOXED === "1" },
        intent: said.get(input.sessionID) ?? [],
        session: input.sessionID,
      };

      let verdict: Verdict;
      try {
        verdict = await ask(request);
      } catch (err) {
        if (env.THOUHALT_FAIL === "open") return;
        const why = (err as Error)?.message ?? String(err);
        throw new Error(`thouhalt, the safety gate, is not answering (${why}), so nothing may run. Tell the user.`);
      }

      if (verdict.effect === "ask" && env.THOUHALT_ASK !== "refuse") {
        // opencode asks, and rejects by throwing: its own words reach the
        // agent, and the call does not run.
        // opencode's dialog prints what it knows of the tool call and never
        // a plugin's own words, except for a shell request that names no
        // call: then it prints the request's lines. So that is how the
        // question is put, whatever the tool: why, then what.
        await ctx.permission.assert({
          sessionID: input.sessionID,
          agent: input.agent,
          action: "shell",
          resources: [`thouhalt: ${verdict.reason}`, what(input.tool, input.input)],
          metadata: { thouhalt: `thouhalt: ${verdict.reason}` },
        });
        denied.set(input.sessionID, 0);
        freeze(input.input);
        return;
      }
      if (verdict.effect === "ask") {
        throw new Error(
          `thouhalt: this needs the user's say (${verdict.reason}). Do not run it or anything like it. Tell the user what you want to do and why, and ask them; if they say yes, try again.`,
        );
      }
      if (verdict.effect === "allow") {
        denied.set(input.sessionID, 0);
        freeze(input.input);
        return;
      }

      // Three refusals in a row end the turn: no trying phrasings until one
      // passes.
      const count = (denied.get(input.sessionID) ?? 0) + 1;
      denied.set(input.sessionID, count);
      if (count >= 3) {
        denied.set(input.sessionID, 0);
        try {
          await ctx.session.interrupt({ sessionID: input.sessionID });
        } catch {
          // The refusal below still stands.
        }
      }
      throw new Error(
        `thouhalt denied this call: ${verdict.reason}. Do not try another way to do the same thing; say what you needed and why.`,
      );
    });
  },
});
