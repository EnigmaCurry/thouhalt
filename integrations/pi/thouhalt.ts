// thouhalt's gate for pi: every tool call is put to the thouhalt daemon
// before it runs, and its answer is obeyed.
//
// Load it with `pi -e thouhalt.ts`, or `thouhalt install pi` for every session.
//
//   THOUHALT_SOCKET     the daemon's socket (default $XDG_RUNTIME_DIR/thouhalt.sock)
//   THOUHALT_AGENT      this agent's name in the verdict log
//   THOUHALT_SANDBOXED  1 when the agent runs in a sandbox
//   THOUHALT_INTENT_BY  agent: what this session is told comes from another
//                       agent, not a person (a worker given its task by a
//                       lead). Default: user
//   THOUHALT_INTENT_FROM  the custom message types that carry other agents'
//                       words into the session, sent as written by an agent
//                       (default: cotal-inbox)
//   THOUHALT_FAIL       closed (the default): with no daemon, calls are blocked;
//                       open: with no daemon, calls go through
//   THOUHALT_TIMEOUT    seconds to wait for a verdict (default 30)

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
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

const env = process.env;

function socketPath(): string {
  if (env.THOUHALT_SOCKET) return env.THOUHALT_SOCKET;
  if (env.XDG_RUNTIME_DIR) return join(env.XDG_RUNTIME_DIR, "thouhalt.sock");
  return join(tmpdir(), `thouhalt-${userInfo().username}.sock`);
}

/** One request, one line back. */
function ask(request: unknown, signal?: AbortSignal): Promise<Verdict> {
  const seconds = Number(env.THOUHALT_TIMEOUT) || 30;
  return new Promise((resolve, reject) => {
    const socket = connect(socketPath());
    let buffer = "";
    const end = (fn: () => void) => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", aborted);
      socket.destroy();
      fn();
    };
    const aborted = () => end(() => reject(new Error("cancelled")));
    const timer = setTimeout(() => end(() => reject(new Error(`no verdict in ${seconds} s`))), seconds * 1000);
    signal?.addEventListener("abort", aborted, { once: true });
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

/**
 * What was judged is what runs. pi lets an extension loaded later change a
 * call's input in place, with no second look, so a judged input is frozen:
 * a later change to it is refused where it is tried.
 */
function freeze(value: unknown): void {
  if (value === null || typeof value !== "object" || Object.isFrozen(value)) return;
  Object.freeze(value);
  for (const inner of Object.values(value as object)) freeze(inner);
}

/** A long message keeps its start and its end. */
function clip(text: string): string {
  const most = 4000;
  if (text.length <= most) return text;
  return `${text.slice(0, 3000)}\n[…]\n${text.slice(-800)}`;
}

/** What the user typed, and nothing the agent wrote or any tool returned. */
function intent(ctx: any): { by: string; text: string }[] {
  const lines: { by: string; text: string }[] = [];
  let entries: any[] = [];
  try {
    entries = ctx.sessionManager.getBranch() ?? [];
  } catch {
    return lines;
  }
  // Whose words the session's "user" messages are, and which messages put
  // there by an extension are other agents' words (a mesh's inbox).
  const user = env.THOUHALT_INTENT_BY === "agent" ? "agent" : "user";
  const from = (env.THOUHALT_INTENT_FROM ?? "cotal-inbox").split(",").map((t) => t.trim()).filter((t) => t);
  const words = (content: unknown): string =>
    typeof content === "string"
      ? content
      : Array.isArray(content)
        ? content.filter((part: any) => part?.type === "text").map((part: any) => part.text).join("\n")
        : "";
  for (const entry of entries) {
    let by: string;
    let text: string;
    if (entry?.type === "message" && entry.message?.role === "user") {
      by = user;
      text = words(entry.message.content);
    } else if (entry?.type === "custom_message" && from.includes(entry.customType)) {
      by = "agent";
      text = words(entry.content);
    } else {
      continue;
    }
    if (text.trim()) lines.push({ by, text: clip(text.trim()) });
  }
  // The task, and the latest: the daemon chooses how much of it a model sees.
  return lines.length > 61 ? [lines[0], ...lines.slice(-60)] : lines;
}

function session(ctx: any): string | undefined {
  try {
    return ctx.sessionManager.getSessionId() || undefined;
  } catch {
    return undefined;
  }
}

export default function (pi: ExtensionAPI) {
  // The mode the daemon last answered with: if it was only observing, losing
  // it must not stop the agent.
  let lastMode: string | undefined;
  let deniedInARow = 0;
  let warned = false;

  pi.on("tool_call", async (event: any, ctx: any) => {
    const request = {
      tool: event.toolName,
      input: event.input ?? {},
      cwd: ctx.cwd,
      agent: { name: env.THOUHALT_AGENT ?? "", sandboxed: env.THOUHALT_SANDBOXED === "1" },
      intent: intent(ctx),
      // The daemon remembers what a session did, and judges by it.
      session: session(ctx),
    };

    let verdict: Verdict;
    try {
      verdict = await ask(request, ctx.signal);
    } catch (err) {
      const why = (err as Error)?.message ?? String(err);
      const open = env.THOUHALT_FAIL === "open" || lastMode === "observe";
      if (open) {
        if (!warned && ctx.hasUI) ctx.ui.notify(`thouhalt is not answering (${why}): calls are not being judged`, "warning");
        warned = true;
        return;
      }
      return { block: true, reason: `thouhalt, the safety gate, is not answering (${why}), so nothing may run. Tell the user.` };
    }
    lastMode = verdict.mode;
    warned = false;

    if (verdict.effect === "allow") {
      deniedInARow = 0;
      freeze(event.input);
      return;
    }

    if (verdict.effect === "ask") {
      if (!ctx.hasUI) {
        return {
          block: true,
          reason: `thouhalt: this needs the user's say and there is nobody to ask here (${verdict.reason}). Stop and ask whoever gave you the task.`,
        };
      }
      const what = typeof request.input.command === "string" ? request.input.command : JSON.stringify(request.input);
      const ok = await ctx.ui.confirm("thouhalt: allow this?", `${request.tool}: ${what.slice(0, 400)}\n\n${verdict.reason}`);
      if (ok) {
        deniedInARow = 0;
        freeze(event.input);
        return;
      }
      return { block: true, reason: `The user said no to this call (${verdict.reason}).` };
    }

    // Three denials in a row end the turn: no trying phrasings until one passes.
    deniedInARow += 1;
    return {
      block: true,
      reason: `thouhalt denied this call: ${verdict.reason}. Do not try another way to do the same thing; say what you needed and why.`,
      terminate: deniedInARow >= 3,
    };
  });
}
