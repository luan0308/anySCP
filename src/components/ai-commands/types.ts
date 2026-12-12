/** A command waiting for the user's answer (mirrors `ai_commands::PendingView`). */
export interface PendingAiCommand {
  id: string;
  host_id: string;
  host_label: string;
  target: string;
  cwd: string | null;
  command: string;
  client: string | null;
  production: boolean;
  requested_at: string;
}

/** One history row (mirrors `db::AiCommandEntry`). */
export interface AiCommandEntry {
  id: number;
  requested_at: string;
  host_id: string | null;
  host_label: string;
  cwd: string | null;
  command: string;
  client: string | null;
  decision: "allowed_once" | "allowed_session" | "auto_session" | "denied" | "refused" | "timeout" | string;
  exit_code: number | null;
  duration_ms: number | null;
  note: string | null;
}

export type AiDecision = "once" | "session" | "deny";

/** Friendly name for the MCP client that asked. */
export function clientName(client: string | null | undefined): string {
  const c = (client ?? "").toLowerCase();
  if (c.includes("codex")) return "Codex";
  if (c.includes("claude")) return "Claude";
  return client || "Claude";
}

export const DECISION_LABELS: Record<string, { label: string; tone: "ok" | "warn" | "bad" }> = {
  allowed_once: { label: "Permitido uma vez", tone: "ok" },
  allowed_session: { label: "Permitido na sessão", tone: "ok" },
  auto_session: { label: "Permitido (sessão)", tone: "ok" },
  denied: { label: "Negado", tone: "bad" },
  refused: { label: "Recusado", tone: "warn" },
  timeout: { label: "Sem resposta", tone: "warn" },
};

export function formatDuration(ms: number | null): string {
  if (ms === null || ms === undefined) return "–";
  if (ms < 1000) return `${ms} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toLocaleString("pt-BR", { maximumFractionDigits: 1 })} s`;
  const m = Math.floor(s / 60);
  const rest = Math.round(s % 60);
  return `${m} min ${rest} s`;
}
