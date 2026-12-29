import { useState } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ArtifactDto, BusinessMcpDto, FlowGraph, JobCardDto, JobDetailDto } from "../api";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
  save: vi.fn().mockResolvedValue(null),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      readArtifactPreview: vi.fn(),
      listJobs: vi.fn(),
      listFlows: vi.fn(),
      listSwarmRuns: vi.fn(),
      getJobDetail: vi.fn(),
      listBusinessMcps: vi.fn(),
      listSkills: vi.fn(),
      listSkillProposals: vi.fn(),
      getSettings: vi.fn(),
    },
  };
});

import { api } from "../api";
import ArtifactPreviewPanel from "../components/ArtifactPreviewPanel";
import KbManualNoteModal from "../components/KbManualNoteModal";
import KbRestoreConfirmModal from "../components/KbRestoreConfirmModal";
import { useDialogA11y } from "../hooks/useDialogA11y";
import ControlBoard from "../pages/ControlBoard";
import FlowDesigner from "../pages/FlowDesigner";
import SettingsHub from "../pages/SettingsHub";
import {
  clearNonFatalErrors,
  getRecentNonFatalErrors,
  reportNonFatalError,
  subscribeNonFatalErrors,
} from "../utils/errorReport";

function DialogHarness({ canClose = true }: { canClose?: boolean }) {
  const [open, setOpen] = useState(false);
  const dialogRef = useDialogA11y<HTMLDivElement>({
    open,
    onClose: () => setOpen(false),
    canClose,
  });

  return (
    <div>
      <button type="button" onClick={() => setOpen(true)}>
        Open Test Dialog
      </button>
      {open && (
        <div role="dialog" aria-modal="true" aria-label="Test dialog">
          <div ref={dialogRef}>
            <button type="button">First</button>
            <button type="button">Last</button>
          </div>
        </div>
      )}
    </div>
  );
}

describe("useDialogA11y", () => {
  it("traps Tab/Shift+Tab focus, closes on Escape, and restores trigger focus", async () => {
    const user = userEvent.setup();
    render(<DialogHarness />);

    const trigger = screen.getByRole("button", { name: "Open Test Dialog" });
    await user.click(trigger);

    const first = screen.getByRole("button", { name: "First" });
    const last = screen.getByRole("button", { name: "Last" });
    expect(first).toHaveFocus();

    await user.tab();
    expect(last).toHaveFocus();

    await user.tab();
    expect(first).toHaveFocus();

    await user.tab({ shift: true });
    expect(last).toHaveFocus();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it("ignores Escape when canClose is false", async () => {
    const user = userEvent.setup();
    render(<DialogHarness canClose={false} />);

    await user.click(screen.getByRole("button", { name: "Open Test Dialog" }));
    expect(screen.getByRole("dialog")).toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });
});

describe("reportNonFatalError", () => {
  beforeEach(() => {
    clearNonFatalErrors();
  });

  afterEach(() => {
    clearNonFatalErrors();
  });

  it("records bounded structured entries and notifies subscribers without throwing", () => {
    const seen: string[] = [];
    const unsubscribe = subscribeNonFatalErrors((rec) => {
      seen.push(`${rec.scope}:${rec.message}`);
    });

    const first = reportNonFatalError("Sidebar.storage", new Error("quota exceeded"));
    expect(first.scope).toBe("Sidebar.storage");
    expect(first.message).toBe("quota exceeded");
    expect(getRecentNonFatalErrors()).toHaveLength(1);
    expect(seen).toEqual(["Sidebar.storage:quota exceeded"]);

    unsubscribe();
    for (let i = 0; i < 60; i += 1) {
      reportNonFatalError("Batch.test", `err-${i}`);
    }
    const all = getRecentNonFatalErrors();
    expect(all).toHaveLength(50);
    expect(all[all.length - 1].message).toBe("err-59");
    expect(seen).toHaveLength(1);
  });
});

describe("Modal A11y and Lazy Route Smoke", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    clearNonFatalErrors();
  });

  it("ArtifactPreviewPanel drawer exposes dialog semantics and closes on Escape", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    const artifact: ArtifactDto = {
      id: "art-1",
      name: "summary.md",
      filePath: "D:\\work\\summary.md",
      extension: "md",
      kind: "markdown",
      appLabel: "WordCraft",
      sizeBytes: 120,
      modifiedAt: "2026-12-29T00:00:00Z",
      exists: true,
      previewImageUrl: null,
      jobId: "job-1",
      producer: "agent",
    };

    vi.mocked(api.readArtifactPreview).mockResolvedValueOnce({
      artifact,
      previewKind: "markdown",
      textContent: "# Summary\nHello",
      tableRows: null,
      imageDataUrl: null,
      summaryNote: null,
      truncated: false,
    });

    render(
      <ArtifactPreviewPanel
        artifacts={[artifact]}
        selectedPath={artifact.filePath}
        onSelectPath={vi.fn()}
        onClose={onClose}
        mode="drawer"
      />,
    );

    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveAttribute("aria-modal", "true");

    await waitFor(() => {
      expect(screen.getByText(/Hello/)).toBeInTheDocument();
    });

    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("FlowDesigner import modal has dialog role, Escape close, and explicit label associations", async () => {
    const user = userEvent.setup();
    const flow: FlowGraph = {
      id: "flow-1",
      name: "Sample Flow",
      description: "Desc",
      tainted_input: false,
      nodes: [],
      edges: [],
      tool_tiers: {},
    };
    vi.mocked(api.listFlows).mockResolvedValueOnce([flow]);
    vi.mocked(api.listBusinessMcps).mockResolvedValueOnce([]);

    render(<FlowDesigner />);

    const nameInput = await screen.findByLabelText("Tên Flow");
    expect(nameInput).toHaveValue("Sample Flow");

    await user.click(screen.getByRole("button", { name: "Import" }));
    const dialog = screen.getByRole("dialog", { name: /Import Flow/ });
    expect(dialog).toHaveAttribute("aria-modal", "true");

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("ControlBoard opens detail drawer and lightbox with dialog role and closes via Escape", async () => {
    const user = userEvent.setup();
    const jobCard: JobCardDto = {
      job: {
        id: "job-1",
        title: "Verify Quarterly Report",
        source: "chat",
        flow_id: null,
        workspace: "D:\\work",
        input_path: null,
        status: "completed",
        tainted: false,
        messages_json: "[]",
        active_servers_json: "[]",
        step_count: 1,
        verify_attempts: 0,
        token_in: 100,
        token_out: 50,
        cost_usd: 0.01,
        last_error: null,
        created_at: "2026-12-29T00:00:00Z",
        updated_at: "2026-12-29T00:00:00Z",
      },
      taskCount: 0,
      assignedTaskCount: 0,
      pendingApprovalSummary: null,
      artifacts: [],
      totalTokens: 150,
      agentTokens: [],
    };
    const jobDetail: JobDetailDto = {
      job: jobCard.job,
      steps: [],
      approvals: [],
      tasks: [],
      snapshots: [],
      citations: [],
      previews: [
        {
          filePath: "D:\\work\\report.docx",
          pngPath: "D:\\work\\report.png",
          dataUrl: "data:image/png;base64,iVBORw0KGgo=",
        },
      ],
      artifacts: [],
      totalTokens: 150,
      agentTokens: [],
      compactionCount: 0,
    };

    vi.mocked(api.listJobs).mockResolvedValue([jobCard]);
    vi.mocked(api.listFlows).mockResolvedValue([]);
    vi.mocked(api.listSwarmRuns).mockResolvedValue([]);
    vi.mocked(api.getJobDetail).mockResolvedValue(jobDetail);

    render(<ControlBoard />);

    const card = await screen.findByText("Verify Quarterly Report");
    await user.click(card);

    const drawer = await screen.findByRole("dialog", { name: "Verify Quarterly Report" });
    expect(drawer).toHaveAttribute("aria-modal", "true");

    const previewImg = screen.getByAltText("D:\\work\\report.docx");
    fireEvent.click(previewImg);

    const lightbox = await screen.findByRole("dialog", { name: /Visual Verifier/ });
    expect(lightbox).toHaveAttribute("aria-modal", "true");

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: /Visual Verifier/ })).not.toBeInTheDocument();
    expect(screen.getByRole("dialog", { name: "Verify Quarterly Report" })).toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("SettingsHub lazily renders BusinessMcps and wires form labels", async () => {
    const user = userEvent.setup();
    vi.mocked(api.listBusinessMcps).mockResolvedValueOnce([] as BusinessMcpDto[]);

    render(
      <SettingsHub
        activeTab="business_mcps"
        onTabChange={vi.fn()}
        tabDirty={false}
        onDirtyChange={vi.fn()}
        onSettingsSaved={vi.fn()}
        onAppsChanged={vi.fn()}
        onFlowStarted={vi.fn()}
      />,
    );

    const addBtn = await screen.findByRole("button", { name: /\+ Thêm Business MCP/ });
    await user.click(addBtn);

    expect(screen.getByLabelText("Server ID (viết liền không dấu)")).toBeInTheDocument();
    expect(screen.getByLabelText("Tên hiển thị")).toBeInTheDocument();
    expect(screen.getByLabelText("Giao thức (Transport)")).toBeInTheDocument();
  });

  it("KbRestoreConfirmModal traps focus, closes on Escape, and guards confirm button", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onCancel = vi.fn();

    render(
      <div>
        <button type="button">Before</button>
        <KbRestoreConfirmModal
          open={true}
          bundlePath="D:\\backups\\kb.eaa-kb"
          busy={false}
          error={null}
          onConfirm={onConfirm}
          onCancel={onCancel}
        />
      </div>,
    );

    const dialog = screen.getByRole("dialog", { name: /Xác nhận Khôi phục Knowledge DB/ });
    expect(dialog).toHaveAttribute("aria-modal", "true");

    const confirmBtn = screen.getByRole("button", { name: "Xác nhận Khôi phục DB" });
    expect(confirmBtn).toBeDisabled();

    const checkbox = screen.getByRole("checkbox");
    expect(checkbox).toHaveFocus();

    await user.click(checkbox);
    expect(confirmBtn).toBeEnabled();

    await user.keyboard("{Escape}");
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("KbManualNoteModal exposes dialog role, traps focus, and closes on Escape", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();

    render(
      <KbManualNoteModal
        open={true}
        workspaces={[]}
        defaultWorkspaceId="default"
        onClose={onClose}
        onCreated={vi.fn()}
      />,
    );

    const dialog = screen.getByRole("dialog", { name: /Thêm tri thức thủ công/ });
    expect(dialog).toHaveAttribute("aria-modal", "true");

    const closeBtn = screen.getByRole("button", { name: "Đóng hộp thoại" });
    await user.tab({ shift: true });
    expect(document.activeElement).not.toBe(document.body);
    expect(dialog.contains(document.activeElement)).toBe(true);

    closeBtn.focus();
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
