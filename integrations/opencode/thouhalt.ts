// thouhalt's gate for opencode: every tool call is put to the thouhalt
// daemon before it runs, and its answer is obeyed.
//
// Put it in ~/.config/opencode/plugins/ (every session; `thouhalt install
// opencode` does that) or in a project's .opencode/plugins/.
//
//   THOUHALT_SOCKET     the daemon's socket (default $XDG_RUNTIME_DIR/thouhalt.sock)
//   THOUHALT_AGENT      this agent's name in the verdict log (default: opencode)
//   THOUHALT_SANDBOXED  1 when the agent runs in a sandbox
//   THOUHALT_INTENT_BY  agent: what this session is told comes from another
//                       agent, not a person. Default: user
//   THOUHALT_FAIL       closed (the default): with no daemon, calls are refused;
//                       open: with no daemon, calls go through
//   THOUHALT_TIMEOUT    seconds to wait for a verdict (default 30)
//
// opencode gives a plugin no way to put a question to the person at the
// terminal. So an "ask" is a refusal that tells the agent to ask them: when
// they say yes, their words are intent, and the call is judged again with
// them.

import { connect } from "node:net";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";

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

/** The words of a message's parts that somebody wrote: not what opencode added. */
function words(parts: any[]): string {
  return (parts ?? [])
    .filter((part: any) => part?.type === "text" && !part.synthetic && typeof part.text === "string")
    .map((part: any) => part.text)
    .join("\n")
    .trim();
}

/**
 * What was judged is what runs: a plugin loaded later could change a call's
 * arguments in place, so they are frozen once judged.
 */
function freeze(value: unknown): void {
  if (value === null || typeof value !== "object" || Object.isFrozen(value)) return;
  Object.freeze(value);
  for (const inner of Object.values(value as object)) freeze(inner);
}

export const Thouhalt = async ({ client, directory }: any) => {
  // What each session has been told, and by whom.
  const said = new Map<string, Line[]>();
  // Whose a session's "user" messages are: a session started by another
  // agent (a subagent's) is told its task by that agent.
  const whose = new Map<string, string>();
  const denied = new Map<string, number>();

  async function by(sessionID: string): Promise<string> {
    const known = whose.get(sessionID);
    if (known) return known;
    let answer = env.THOUHALT_INTENT_BY === "agent" ? "agent" : "user";
    try {
      const session = await client.session.get({ path: { id: sessionID } });
      if (session?.data?.parentID) answer = "agent";
    } catch {
      // Not knowing is not a reason to call an agent's words the user's,
      // nor the user's an agent's: keep what the environment says.
    }
    whose.set(sessionID, answer);
    return answer;
  }

  /** What a session was told before this plugin saw it (a session resumed). */
  async function seed(sessionID: string): Promise<Line[]> {
    const lines: Line[] = [];
    try {
      const author = await by(sessionID);
      const messages = await client.session.messages({ path: { id: sessionID } });
      for (const message of messages?.data ?? []) {
        if (message?.info?.role !== "user") continue;
        const text = words(message.parts);
        if (text) lines.push({ by: author, text: clip(text) });
      }
    } catch {
      // Then there is only what is said from now on.
    }
    return lines;
  }

  async function intent(sessionID: string): Promise<Line[]> {
    let lines = said.get(sessionID);
    if (!lines) {
      lines = await seed(sessionID);
      said.set(sessionID, lines);
    }
    return lines.length > 61 ? [lines[0], ...lines.slice(-60)] : lines;
  }

  return {
    // What the user says, as they say it.
    "chat.message": async (input: any, output: any) => {
      if (output?.message?.role && output.message.role !== "user") return;
      const text = words(output?.parts);
      if (!text) return;
      const lines = said.get(input.sessionID) ?? (await seed(input.sessionID));
      const line = { by: await by(input.sessionID), text: clip(text) };
      if (lines[lines.length - 1]?.text !== line.text) lines.push(line);
      said.set(input.sessionID, lines);
    },

    "tool.execute.before": async (input: any, output: any) => {
      const request = {
        tool: input.tool,
        input: output?.args ?? {},
        cwd: directory,
        agent: { name: env.THOUHALT_AGENT ?? "opencode", sandboxed: env.THOUHALT_SANDBOXED === "1" },
        intent: await intent(input.sessionID),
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

      if (verdict.effect === "allow") {
        denied.set(input.sessionID, 0);
        freeze(output?.args);
        return;
      }
      if (verdict.effect === "ask") {
        throw new Error(
          `thouhalt: this needs the user's say (${verdict.reason}). Do not run it or anything like it. Tell the user what you want to do and why, and ask them; if they say yes, try again.`,
        );
      }
      // Three refusals in a row end the turn: no trying phrasings until one
      // passes.
      const count = (denied.get(input.sessionID) ?? 0) + 1;
      denied.set(input.sessionID, count);
      if (count >= 3) {
        denied.set(input.sessionID, 0);
        try {
          await client.session.abort({ path: { id: input.sessionID } });
        } catch {
          // The refusal below still stands.
        }
      }
      throw new Error(
        `thouhalt denied this call: ${verdict.reason}. Do not try another way to do the same thing; say what you needed and why.`,
      );
    },
  };
};
