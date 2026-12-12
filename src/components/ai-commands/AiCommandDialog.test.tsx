import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { AiCommandDialog } from "./AiCommandDialog";
import type { PendingAiCommand } from "./types";

const req = (over: Partial<PendingAiCommand> = {}): PendingAiCommand => ({
  id: "r1",
  host_id: "h1",
  host_label: "VPS talktoall",
  target: "root@177.71.20.14:22",
  cwd: "/var/www/site",
  command: "systemctl restart nginx",
  client: "claude-ai",
  production: false,
  requested_at: "2026-12-11T20:00:00Z",
  ...over,
});

function pendingIs(list: PendingAiCommand[]) {
  invoke.mockImplementation(async (cmd: string) => (cmd === "ai_command_pending" ? list : undefined));
}

describe("AiCommandDialog", () => {
  beforeEach(() => invoke.mockReset());

  it("shows server, folder and the full command, with the three choices", async () => {
    pendingIs([req()]);
    render(<AiCommandDialog />);
    expect(await screen.findByText("Claude quer rodar um comando")).toBeTruthy();
    expect(screen.getByTestId("ai-command-text").textContent).toBe("systemctl restart nginx");
    expect(screen.getByText("/var/www/site")).toBeTruthy();
    expect(screen.getByText("VPS talktoall")).toBeTruthy();
    expect(screen.getByTestId("ai-command-allow-once")).toBeTruthy();
    expect(screen.getByTestId("ai-command-allow-session")).toBeTruthy();
    expect(screen.getByTestId("ai-command-deny")).toBeTruthy();
  });

  it("production servers never offer allowing for the session", async () => {
    pendingIs([req({ production: true, client: "codex" })]);
    render(<AiCommandDialog />);
    expect(await screen.findByText("Codex quer rodar um comando")).toBeTruthy();
    expect(screen.queryByTestId("ai-command-allow-session")).toBeNull();
    expect(screen.getByText(/Servidor de produção/)).toBeTruthy();
  });

  it("sends the decision and moves on to the next request", async () => {
    pendingIs([req(), req({ id: "r2", command: "df -h" })]);
    render(<AiCommandDialog />);
    await screen.findByTestId("ai-command-dialog");
    fireEvent.click(screen.getByTestId("ai-command-allow-once"));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("ai_command_decide", { id: "r1", decision: "once" }),
    );
    await waitFor(() => expect(screen.getByTestId("ai-command-text").textContent).toBe("df -h"));
    fireEvent.click(screen.getByTestId("ai-command-deny"));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("ai_command_decide", { id: "r2", decision: "deny" }),
    );
    await waitFor(() => expect(screen.queryByTestId("ai-command-dialog")).toBeNull());
  });
});
