import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { existsSync, writeFileSync } from "node:fs";

interface AgentOscPayload {
  event: "session" | "settled";
  command: string;
  sessionId?: string;
  sessionFile?: string;
  sessionExists?: boolean;
  cwd?: string;
  aborted?: boolean;
  prompt?: string;
  answer?: string;
}

function summarizeText(raw: string | undefined, maxChars = 160): string {
  if (!raw) return "";
  const compact = raw.replace(/\s+/g, " ").trim();
  if (compact.length <= maxChars) return compact;
  return `${compact.slice(0, Math.max(0, maxChars - 1))}…`;
}

function extractMessageText(message: unknown): string {
  if (!message || typeof message !== "object") return "";
  const content = (message as { content?: unknown }).content;
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const block of content) {
    if (block && typeof block === "object") {
      const typed = block as { type?: string; text?: string };
      if (typed.type === "text" && typeof typed.text === "string") {
        parts.push(typed.text);
      }
    }
  }
  return parts.join("\n");
}

function emitOsc777(provider: string, payload: AgentOscPayload): void {
  const safeProvider = provider.replace(/[;\x00-\x1f\x7f]/g, "") || "pi";
  const json = JSON.stringify(payload);
  const seq = `\x1b]777;nui-agent;${safeProvider};${json}\x07`;
  try {
    writeFileSync("/dev/tty", seq, { encoding: "utf8" });
    return;
  } catch {
    // Fallback to stdout when /dev/tty is unavailable (e.g., headless PTY harness).
  }
  try {
    process.stdout.write(seq);
  } catch {
    // Best-effort terminal notification only.
  }
}

export default function nuiCarbonAgentExtension(pi: ExtensionAPI): void {
  const command = process.env.NUI_CARBON_PI_COMMAND || "pi";
  let lastPrompt = "";
  let lastAnswer = "";

  const emitSessionSnapshot = (ctx: {
    cwd?: string;
    sessionManager?: {
      getSessionId?: () => string | undefined;
      getSessionFile?: () => string | undefined;
    };
  }) => {
    const sessionId = ctx.sessionManager?.getSessionId?.();
    const sessionFile = ctx.sessionManager?.getSessionFile?.();
    const sessionExists = sessionFile ? existsSync(sessionFile) : false;
    emitOsc777(command, {
      event: "session",
      command,
      sessionId,
      sessionFile,
      sessionExists,
      cwd: ctx.cwd,
    });
  };

  pi.on("session_start", async (_event, ctx) => {
    lastPrompt = "";
    lastAnswer = "";
    emitSessionSnapshot(ctx);
  });

  pi.on("before_agent_start", async (event, ctx) => {
    const typed = event as { prompt?: string; message?: unknown };
    if (typeof typed.prompt === "string" && typed.prompt.trim().length > 0) {
      lastPrompt = summarizeText(typed.prompt, 160);
    } else if (typed.message) {
      const extracted = extractMessageText(typed.message);
      if (extracted) lastPrompt = summarizeText(extracted, 160);
    }
    lastAnswer = "";
    emitSessionSnapshot(ctx);
  });

  pi.on("message_end", async (event, _ctx) => {
    const msg = (event as { message?: { role?: string } }).message;
    if (!msg || msg.role !== "assistant") return;
    const text = extractMessageText(msg);
    if (text.trim().length > 0) {
      lastAnswer = summarizeText(text, 200);
    }
  });

  pi.on("agent_settled", async (event, ctx) => {
    const aborted = Boolean((event as { aborted?: boolean }).aborted);
    const sessionId = ctx.sessionManager?.getSessionId?.();
    const sessionFile = ctx.sessionManager?.getSessionFile?.();
    const sessionExists = sessionFile ? existsSync(sessionFile) : false;
    emitOsc777(command, {
      event: "settled",
      command,
      sessionId,
      sessionFile,
      sessionExists,
      cwd: ctx.cwd,
      aborted,
      prompt: lastPrompt,
      answer: lastAnswer,
    });
  });
}
