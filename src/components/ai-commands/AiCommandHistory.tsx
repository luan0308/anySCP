import { useCallback, useEffect, useState } from "react";
import { Loader2, TerminalSquare, Trash2 } from "lucide-react";
import { ConfirmDangerDialog } from "../shared/ConfirmDangerDialog";
import { toast } from "../../stores/toast-store";
import { DECISION_LABELS, clientName, formatDuration, type AiCommandEntry } from "./types";

function formatWhen(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("pt-BR", { day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

const TONE: Record<string, string> = {
  ok: "bg-accent/15 text-accent",
  warn: "bg-brand-amber/15 text-brand-amber",
  bad: "bg-brand-red/15 text-brand-red",
};

/** Every command Claude/Codex asked to run: allowed, denied or refused. */
export function AiCommandHistory({ query }: { query: string }) {
  const [rows, setRows] = useState<AiCommandEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearing, setClearing] = useState(false);

  const load = useCallback(async () => {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      setRows(await invoke<AiCommandEntry[]>("ai_command_history", { limit: 500, offset: 0 }));
    } catch {
      /* best effort */
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
    let unlisten: (() => void) | undefined;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        unlisten = await listen("ai-command-history-changed", () => void load());
      } catch {
        /* not in the app */
      }
    })();
    return () => unlisten?.();
  }, [load]);

  const clear = async () => {
    setClearing(true);
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("ai_command_history_clear");
      setRows([]);
      setConfirmClear(false);
    } catch {
      toast.error("Não foi possível limpar o histórico de comandos.");
    } finally {
      setClearing(false);
    }
  };

  const q = query.trim().toLowerCase();
  const filtered = q
    ? rows.filter(
        (r) =>
          r.command.toLowerCase().includes(q) ||
          r.host_label.toLowerCase().includes(q) ||
          (r.cwd ?? "").toLowerCase().includes(q),
      )
    : rows;

  if (loading) {
    return (
      <div className="flex items-center justify-center py-16">
        <Loader2 size={22} strokeWidth={2} className="text-text-muted motion-safe:animate-spin" />
      </div>
    );
  }

  if (rows.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center py-16 gap-3" data-testid="ai-history-empty">
        <TerminalSquare size={30} strokeWidth={1.2} className="text-text-muted/30" />
        <p className="text-[length:var(--text-sm)] text-text-muted">Nenhum comando do Claude ou do Codex ainda</p>
        <p className="text-[length:var(--text-xs)] text-text-muted/60 text-center max-w-sm">
          Cada pedido para rodar um comando aparece aqui, com o que você respondeu, o código de saída e quanto tempo levou.
        </p>
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-3" data-testid="ai-history">
      <div className="flex items-center justify-between">
        <span className="text-[length:var(--text-2xs)] text-text-muted tabular-nums">
          {filtered.length} {filtered.length === 1 ? "comando" : "comandos"}
        </span>
        <button
          type="button"
          onClick={() => setConfirmClear(true)}
          className="flex items-center gap-1.5 h-8 px-3 rounded-full text-[length:var(--text-xs)] font-semibold text-text-secondary hover:text-status-error hover:bg-status-error/10 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <Trash2 size={13} aria-hidden="true" /> Limpar histórico
        </button>
      </div>

      {filtered.length === 0 ? (
        <p className="text-[length:var(--text-sm)] text-text-muted py-8 text-center">
          Nenhum comando encontrado para &ldquo;{query}&rdquo;
        </p>
      ) : (
        <div className="rounded-[17px] bg-white/[0.05] divide-y divide-border/30 overflow-hidden">
          {filtered.map((r) => {
            const d = DECISION_LABELS[r.decision] ?? { label: r.decision, tone: "warn" as const };
            const ran = r.decision.startsWith("allowed") || r.decision === "auto_session";
            return (
              <div key={r.id} className="px-5 py-4 flex flex-col gap-2" data-testid="ai-history-row">
                <div className="flex items-center gap-2 flex-wrap text-[length:var(--text-xs)]">
                  <span className="font-semibold text-text-primary text-[length:var(--text-sm)]">{r.host_label}</span>
                  <span className={`inline-flex items-center h-[22px] px-[9px] rounded-full text-[11px] font-bold ${TONE[d.tone]}`}>
                    {d.label}
                  </span>
                  <span className="text-text-muted">{clientName(r.client)}</span>
                  <span className="ml-auto text-text-muted tabular-nums">{formatWhen(r.requested_at)}</span>
                </div>
                <pre className="whitespace-pre-wrap break-all font-mono text-[length:var(--text-xs)] text-text-primary select-text">
                  {r.command}
                </pre>
                <div className="flex items-center gap-4 flex-wrap text-[length:var(--text-xs)] text-text-muted">
                  {r.cwd && <span className="font-mono break-all">{r.cwd}</span>}
                  {ran && (
                    <>
                      <span>
                        Código de saída:{" "}
                        <span className={r.exit_code === 0 ? "text-accent" : r.exit_code === null ? "" : "text-brand-red"}>
                          {r.exit_code ?? "–"}
                        </span>
                      </span>
                      <span>Duração: {formatDuration(r.duration_ms)}</span>
                    </>
                  )}
                  {r.note && <span>{r.note}</span>}
                </div>
              </div>
            );
          })}
        </div>
      )}

      <ConfirmDangerDialog
        open={confirmClear}
        title="Limpar o histórico de comandos?"
        message="Todos os registros de comandos do Claude e do Codex serão apagados."
        busy={clearing}
        onCancel={() => setConfirmClear(false)}
        onConfirm={() => void clear()}
      />
    </div>
  );
}
