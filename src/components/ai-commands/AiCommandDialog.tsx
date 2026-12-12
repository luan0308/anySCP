import { useCallback, useEffect, useState } from "react";
import { ShieldAlert, TerminalSquare, Server, Folder } from "lucide-react";
import { ModalShell, BTN_GHOST, BTN_SECONDARY, BTN_PRIMARY } from "../shared/ModalShell";
import { toast } from "../../stores/toast-store";
import { clientName, type AiDecision, type PendingAiCommand } from "./types";

/**
 * Confirmation for commands Claude/Codex want to run on a server. Requests
 * arrive from the MCP server through the backend (`ai-command-request`); they
 * are answered one at a time, oldest first. Closing the dialog denies.
 */
export function AiCommandDialog() {
  const [queue, setQueue] = useState<PendingAiCommand[]>([]);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let disposed = false;
    const unlisten: Array<() => void> = [];
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const { listen } = await import("@tauri-apps/api/event");
        const add = (req: PendingAiCommand) =>
          setQueue((q) => (q.some((r) => r.id === req.id) ? q : [...q, req]));
        const drop = (id: string) => setQueue((q) => q.filter((r) => r.id !== id));
        unlisten.push(await listen<PendingAiCommand>("ai-command-request", (e) => add(e.payload)));
        unlisten.push(await listen<string>("ai-command-resolved", (e) => drop(e.payload)));
        // Requests that arrived before this window was ready (the app may have
        // been opened by the request itself).
        const pending = await invoke<PendingAiCommand[]>("ai_command_pending");
        if (!disposed) pending.forEach(add);
      } catch {
        /* not running inside the app */
      }
    })();
    return () => {
      disposed = true;
      unlisten.forEach((u) => u());
    };
  }, []);

  const current = queue[0];

  const decide = useCallback(
    async (decision: AiDecision) => {
      if (!current || busy) return;
      setBusy(true);
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("ai_command_decide", { id: current.id, decision });
      } catch (err) {
        toast.error(typeof err === "string" ? err : "Não foi possível responder ao pedido.");
      } finally {
        setQueue((q) => q.filter((r) => r.id !== current.id));
        setBusy(false);
      }
    },
    [current, busy],
  );

  if (!current) return null;
  const who = clientName(current.client);

  return (
    <ModalShell
      open
      onClose={() => void decide("deny")}
      title={`${who} quer rodar um comando`}
      icon={current.production ? ShieldAlert : TerminalSquare}
      iconVariant={current.production ? "danger" : "accent"}
      maxWidth="xl"
      footer={
        <>
          <button
            type="button"
            data-testid="ai-command-deny"
            className={BTN_GHOST}
            disabled={busy}
            onClick={() => void decide("deny")}
          >
            Negar
          </button>
          {!current.production && (
            <button
              type="button"
              data-testid="ai-command-allow-session"
              className={BTN_SECONDARY}
              disabled={busy}
              onClick={() => void decide("session")}
            >
              Permitir nesta sessão
            </button>
          )}
          <button
            type="button"
            data-testid="ai-command-allow-once"
            className={BTN_PRIMARY}
            disabled={busy}
            onClick={() => void decide("once")}
          >
            Permitir uma vez
          </button>
        </>
      }
    >
      <div className="flex flex-col gap-4" data-testid="ai-command-dialog">
        {current.production && (
          <p className="px-4 py-3 rounded-[14px] bg-brand-red/10 text-brand-red text-[length:var(--text-sm)]">
            Servidor de produção. Confira o comando com atenção: aqui cada comando pede confirmação.
          </p>
        )}
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-2 text-[length:var(--text-sm)]">
          <dt className="flex items-center gap-1.5 text-text-muted">
            <Server size={14} aria-hidden="true" /> Servidor
          </dt>
          <dd className="text-text-primary min-w-0">
            <span className="font-semibold">{current.host_label}</span>{" "}
            <span className="text-text-muted font-mono text-[length:var(--text-xs)] break-all">{current.target}</span>
          </dd>
          <dt className="flex items-center gap-1.5 text-text-muted">
            <Folder size={14} aria-hidden="true" /> Pasta
          </dt>
          <dd className="text-text-primary font-mono text-[length:var(--text-xs)] break-all self-center">
            {current.cwd ?? "pasta inicial do usuário"}
          </dd>
        </dl>
        <div>
          <p className="text-[length:var(--text-xs)] font-semibold uppercase tracking-[0.08em] text-text-muted mb-2">
            Comando
          </p>
          <pre
            data-testid="ai-command-text"
            className="max-h-64 overflow-auto whitespace-pre-wrap break-all px-4 py-3 rounded-[14px] bg-bg-base border border-border/60 font-mono text-[length:var(--text-sm)] text-text-primary select-text"
          >
            {current.command}
          </pre>
        </div>
        {queue.length > 1 && (
          <p className="text-[length:var(--text-xs)] text-text-muted">
            Mais {queue.length - 1} {queue.length - 1 === 1 ? "pedido aguardando" : "pedidos aguardando"} depois deste.
          </p>
        )}
      </div>
    </ModalShell>
  );
}
