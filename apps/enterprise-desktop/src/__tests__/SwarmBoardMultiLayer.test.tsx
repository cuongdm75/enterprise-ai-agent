import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { SwarmAgentNode, SwarmDetailDto, SwarmMessage, SwarmRun } from "../api";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      listJobs: vi.fn().mockResolvedValue([]),
      listFlows: vi.fn().mockResolvedValue([]),
      listSwarmRuns: vi.fn(),
      getSwarmDetail: vi.fn(),
      listSwarmBoardMessages: vi.fn(),
      listSkills: vi.fn().mockResolvedValue([]),
      listJobArtifacts: vi.fn().mockResolvedValue([]),
    },
  };
});

import { api } from "../api";
import SwarmChatInlinePanel from "../components/SwarmChatInlinePanel";
import { SwarmTopologyView } from "../components/SwarmTopologyView";
import ControlBoard from "../pages/ControlBoard";

class MockResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeAll(() => {
  if (typeof globalThis.ResizeObserver === "undefined") {
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;
  }
});

function makeRun(overrides: Partial<SwarmRun> = {}): SwarmRun {
  return {
    id: "swarm-1",
    jobId: "job-chain-1",
    userPrompt: "Phân tích và xuất báo cáo",
    goal: "Hoàn thành báo cáo đa phiên",
    status: "completed",
    plan: null,
    selectedSkills: [],
    reworkRound: 1,
    maxReworkRounds: 3,
    evaluationScore: 78,
    evaluationSummary: "Cần tinh chỉnh thêm",
    finalOutput: "Kết quả phiên 1",
    tokenIn: 12000,
    tokenOut: 3400,
    createdAt: "2026-12-31T08:00:00Z",
    updatedAt: "2026-12-31T08:05:00Z",
    ...overrides,
  };
}

function makeAgents(swarmId: string): SwarmAgentNode[] {
  return [
    {
      id: `${swarmId}-orch`,
      swarmId,
      agentKey: "orchestrator",
      name: "Orchestrator",
      role: "orchestrator",
      status: "completed",
      assignedSkills: [],
      servers: [],
      dependsOn: [],
      objective: "Điều phối wave",
      attempt: 1,
      outputSummary: "Đã điều phối",
      artifacts: [],
      error: null,
      tokenIn: 2000,
      tokenOut: 800,
      startedAt: "2026-12-31T08:00:00Z",
      finishedAt: "2026-12-31T08:05:00Z",
    },
    {
      id: `${swarmId}-worker`,
      swarmId,
      agentKey: "writer_agent",
      name: "Writer Worker",
      role: "subagent",
      status: "completed",
      assignedSkills: [],
      servers: [],
      dependsOn: [],
      objective: "Viết báo cáo",
      attempt: 1,
      outputSummary: "Đã viết xong",
      artifacts: [],
      error: null,
      tokenIn: 6000,
      tokenOut: 1600,
      startedAt: "2026-12-31T08:01:00Z",
      finishedAt: "2026-12-31T08:03:00Z",
    },
    {
      id: `${swarmId}-eval`,
      swarmId,
      agentKey: "evaluator",
      name: "Evaluator",
      role: "evaluator",
      status: "completed",
      assignedSkills: [],
      servers: [],
      dependsOn: ["writer_agent"],
      objective: "Đánh giá đầu ra",
      attempt: 1,
      outputSummary: "Đạt yêu cầu",
      artifacts: [],
      error: null,
      tokenIn: 4000,
      tokenOut: 1000,
      startedAt: "2026-12-31T08:03:00Z",
      finishedAt: "2026-12-31T08:05:00Z",
    },
  ];
}

function makeMessages(swarmId: string): SwarmMessage[] {
  return [
    {
      id: 1,
      swarmId,
      fromAgent: "session-1",
      toAgent: "session-2",
      kind: "handoff",
      content: "Bàn giao ngữ cảnh sang phiên 2",
      metadata: {
        layer: "session",
        sessionTurn: 2,
        round: 1,
        artifactCount: 3,
        completedSubtasks: ["writer_agent", "data_agent"],
        unresolvedFindings: ["Thiếu biểu đồ"],
        nextAction: "Hoàn thiện biểu đồ",
      },
      createdAt: "2026-12-31T08:01:00Z",
    },
    {
      id: 2,
      swarmId,
      fromAgent: "orchestrator",
      toAgent: "orchestrator",
      kind: "compact",
      content: "Đã nén ngữ cảnh bộ nhớ",
      metadata: {
        layer: "orchestrator",
        round: 0,
        beforeTokens: 14200,
        afterTokens: 6800,
        stageReached: 2,
        savedTokens: 7400,
      },
      createdAt: "2026-12-31T08:02:00Z",
    },
    {
      id: 3,
      swarmId,
      fromAgent: "wave-2",
      toAgent: "orchestrator",
      kind: "checkpoint",
      content: "Lưu checkpoint sau Wave 2",
      metadata: {
        layer: "wave",
        round: 1,
        waveIndex: 2,
        artifactCount: 2,
        checkpointRef: "ckpt-w2-01",
      },
      createdAt: "2026-12-31T08:03:00Z",
    },
    {
      id: 4,
      swarmId,
      fromAgent: "writer_agent",
      toAgent: "evaluator",
      kind: "result",
      content: "Thông điệp legacy của worker không có metadata",
      metadata: null,
      createdAt: "2026-12-31T08:03:30Z",
    },
    {
      id: 5,
      swarmId,
      fromAgent: "evaluator",
      toAgent: "writer_agent",
      kind: "rework",
      content: "Yêu cầu sửa lại định dạng bảng",
      metadata: {
        reworkRound: 1,
      },
      createdAt: "2026-12-31T08:04:00Z",
    },
    {
      id: 6,
      swarmId,
      fromAgent: "writer_agent",
      toAgent: "orchestrator",
      kind: "error",
      content: "Lỗi timeout tạm thời khi gọi công cụ",
      metadata: null,
      createdAt: "2026-12-31T08:04:30Z",
    },
  ];
}

function makeDetail(run: SwarmRun, messages?: SwarmMessage[]): SwarmDetailDto {
  return {
    run,
    agents: makeAgents(run.id),
    messages: messages ?? makeMessages(run.id),
    proposals: [],
  };
}

describe("SwarmBoardMultiLayer", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listSkills).mockResolvedValue([]);
    vi.mocked(api.listJobArtifacts).mockResolvedValue([]);
  });

  it("renders HANDOFF, COMPACT, and CHECKPOINT badges with structured metadata pills and handles null metadata", async () => {
    const run = makeRun();
    vi.mocked(api.listSwarmRuns).mockResolvedValue([run]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(run));

    render(<SwarmTopologyView initialSwarmId={run.id} />);

    await screen.findByText("Bàn giao ngữ cảnh sang phiên 2");

    expect(screen.getByText("HANDOFF")).toBeInTheDocument();
    expect(screen.getByText("COMPACT")).toBeInTheDocument();
    expect(screen.getByText("CHECKPOINT")).toBeInTheDocument();

    expect(screen.getByText("Phiên 2")).toBeInTheDocument();
    expect(screen.getAllByText("Round 1").length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText("Wave 2")).toBeInTheDocument();
    expect(screen.getByText("14.2K → 6.8K tokens (Stage 2)")).toBeInTheDocument();
    expect(screen.getByText("Tiết kiệm 7.4K tokens")).toBeInTheDocument();
    expect(screen.getByText("3 artifacts")).toBeInTheDocument();
    expect(screen.getByText("2 artifacts")).toBeInTheDocument();
    expect(screen.getByText("Ref: ckpt-w2-01")).toBeInTheDocument();
    expect(screen.getByText("2 đã xong")).toBeInTheDocument();
    expect(screen.getByText("1 cần xử lý")).toBeInTheDocument();
    expect(screen.getByText("Tiếp: Hoàn thiện biểu đồ")).toBeInTheDocument();

    // Legacy null-metadata messages render cleanly without crashing
    expect(screen.getByText("Thông điệp legacy của worker không có metadata")).toBeInTheDocument();
  });

  it("filters board messages by Layer, Protocol, and Round including legacy fallback inference", async () => {
    const user = userEvent.setup();
    const run = makeRun();
    vi.mocked(api.listSwarmRuns).mockResolvedValue([run]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(run));

    render(<SwarmTopologyView initialSwarmId={run.id} />);
    await screen.findByText("Bàn giao ngữ cảnh sang phiên 2");

    const filterBar = screen.getByRole("region", { name: "Bộ lọc bảng tin Swarm" });

    // Layer: Worker (inferred for legacy null-metadata messages from writer_agent)
    await user.click(within(filterBar).getByRole("button", { name: "Worker" }));
    expect(screen.getByText("Thông điệp legacy của worker không có metadata")).toBeInTheDocument();
    expect(screen.getByText("Lỗi timeout tạm thời khi gọi công cụ")).toBeInTheDocument();
    expect(screen.queryByText("Bàn giao ngữ cảnh sang phiên 2")).not.toBeInTheDocument();
    expect(screen.queryByText("Đã nén ngữ cảnh bộ nhớ")).not.toBeInTheDocument();

    // Layer: Evaluator (inferred for rework message from evaluator)
    await user.click(within(filterBar).getByRole("button", { name: "Evaluator" }));
    expect(screen.getByText("Yêu cầu sửa lại định dạng bảng")).toBeInTheDocument();
    expect(screen.queryByText("Thông điệp legacy của worker không có metadata")).not.toBeInTheDocument();

    // Layer: Wave
    await user.click(within(filterBar).getByRole("button", { name: "Wave" }));
    expect(screen.getByText("Lưu checkpoint sau Wave 2")).toBeInTheDocument();
    expect(screen.queryByText("Yêu cầu sửa lại định dạng bảng")).not.toBeInTheDocument();

    // Reset back to all layers and test Protocol filters
    await user.click(within(filterBar).getByRole("button", { name: "Tất cả tầng" }));
    await user.click(within(filterBar).getByRole("button", { name: "Compact" }));
    expect(screen.getByText("Đã nén ngữ cảnh bộ nhớ")).toBeInTheDocument();
    expect(screen.queryByText("Bàn giao ngữ cảnh sang phiên 2")).not.toBeInTheDocument();

    await user.click(within(filterBar).getByRole("button", { name: "Error" }));
    expect(screen.getByText("Lỗi timeout tạm thời khi gọi công cụ")).toBeInTheDocument();
    expect(screen.queryByText("Đã nén ngữ cảnh bộ nhớ")).not.toBeInTheDocument();

    // Reset protocol and filter by Round selector (derived from metadata.round / reworkRound)
    await user.click(within(filterBar).getByRole("button", { name: "Tất cả" }));
    const roundSelect = within(filterBar).getByRole("combobox", { name: "Lọc theo vòng" });
    await user.selectOptions(roundSelect, "0");
    expect(screen.getByText("Đã nén ngữ cảnh bộ nhớ")).toBeInTheDocument();
    expect(screen.queryByText("Lưu checkpoint sau Wave 2")).not.toBeInTheDocument();

    await user.selectOptions(roundSelect, "1");
    expect(screen.getByText("Bàn giao ngữ cảnh sang phiên 2")).toBeInTheDocument();
    expect(screen.getByText("Lưu checkpoint sau Wave 2")).toBeInTheDocument();
    expect(screen.getByText("Yêu cầu sửa lại định dạng bảng")).toBeInTheDocument();
    expect(screen.queryByText("Đã nén ngữ cảnh bộ nhớ")).not.toBeInTheDocument();

    // Clear all filters
    await user.click(within(filterBar).getByRole("button", { name: "Xóa lọc" }));
    expect(screen.getByText("Thông điệp legacy của worker không có metadata")).toBeInTheDocument();
  });

  it("renders Multi-Session Chain bar chronologically when >= 2 runs share a jobId and switches active run", async () => {
    const user = userEvent.setup();
    const run2 = makeRun({
      id: "swarm-2",
      jobId: "job-chain-1",
      goal: "Báo cáo phiên 2 (hoàn thiện)",
      status: "completed",
      evaluationScore: 94,
      createdAt: "2026-12-31T09:00:00Z",
      updatedAt: "2026-12-31T09:10:00Z",
    });
    const run1 = makeRun({
      id: "swarm-1",
      jobId: "job-chain-1",
      goal: "Báo cáo phiên 1 (bản nháp)",
      status: "failed",
      evaluationScore: 62,
      createdAt: "2026-12-31T08:00:00Z",
      updatedAt: "2026-12-31T08:05:00Z",
    });
    const unrelatedRun = makeRun({
      id: "swarm-other",
      jobId: "job-other",
      goal: "Công việc khác",
      evaluationScore: 88,
      createdAt: "2026-12-31T07:00:00Z",
    });

    // Deliberately return out of chronological order
    vi.mocked(api.listSwarmRuns).mockResolvedValue([run2, unrelatedRun, run1]);
    vi.mocked(api.getSwarmDetail).mockImplementation(async (id: string) => {
      if (id === "swarm-1") {
        return makeDetail(run1, [
          {
            id: 101,
            swarmId: "swarm-1",
            fromAgent: "orchestrator",
            toAgent: "session-2",
            kind: "handoff",
            content: "Nội dung riêng của Phiên 1",
            metadata: { layer: "session", sessionTurn: 1, round: 0 },
            createdAt: "2026-12-31T08:04:00Z",
          },
        ]);
      }
      return makeDetail(run2, [
        {
          id: 201,
          swarmId: "swarm-2",
          fromAgent: "session-2",
          toAgent: "orchestrator",
          kind: "checkpoint",
          content: "Nội dung riêng của Phiên 2",
          metadata: { layer: "session", sessionTurn: 2, round: 1 },
          createdAt: "2026-12-31T09:05:00Z",
        },
      ]);
    });

    render(<SwarmTopologyView initialSwarmId="swarm-2" />);
    await screen.findByText("Nội dung riêng của Phiên 2");

    const chainNav = screen.getByRole("navigation", { name: "Chuỗi phiên Swarm" });
    expect(within(chainNav).getByText("Chuỗi phiên (2)")).toBeInTheDocument();

    const sessionButtons = within(chainNav).getAllByRole("button");
    expect(sessionButtons).toHaveLength(2);
    expect(sessionButtons[0]).toHaveTextContent("Phiên 1");
    expect(sessionButtons[0]).toHaveTextContent("Thất bại");
    expect(sessionButtons[0]).toHaveTextContent("★ 62");
    expect(sessionButtons[1]).toHaveTextContent("Phiên 2");
    expect(sessionButtons[1]).toHaveTextContent("Hoàn tất");
    expect(sessionButtons[1]).toHaveTextContent("★ 94");
    expect(sessionButtons[1]).toHaveAttribute("aria-current", "true");

    // Click Phiên 1 to switch active run
    await user.click(sessionButtons[0]);
    await waitFor(() => {
      expect(api.getSwarmDetail).toHaveBeenCalledWith("swarm-1");
    });
    expect(await screen.findByText("Nội dung riêng của Phiên 1")).toBeInTheDocument();
    expect(sessionButtons[0]).toHaveAttribute("aria-current", "true");
  });

  it("does not render Multi-Session Chain bar when only one run shares a jobId", async () => {
    const soloRun = makeRun({ id: "swarm-solo", jobId: "job-solo" });
    vi.mocked(api.listSwarmRuns).mockResolvedValue([soloRun]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(soloRun));

    render(<SwarmTopologyView initialSwarmId="swarm-solo" />);
    await screen.findByText("Bàn giao ngữ cảnh sang phiên 2");

    expect(screen.queryByRole("navigation", { name: "Chuỗi phiên Swarm" })).not.toBeInTheDocument();
  });

  it("renders clean Vietnamese badges for handoff, compact, and checkpoint in SwarmChatInlinePanel", async () => {
    const user = userEvent.setup();
    const run = makeRun({ status: "completed" });
    const detail = makeDetail(run, [
      {
        id: 1,
        swarmId: run.id,
        fromAgent: "session-1",
        toAgent: "session-2",
        kind: "handoff",
        content: "Chuyển tiếp kết quả",
        metadata: null,
        createdAt: "2026-12-31T08:01:00Z",
      },
      {
        id: 2,
        swarmId: run.id,
        fromAgent: "orchestrator",
        toAgent: "orchestrator",
        kind: "compact",
        content: "Thu gọn lịch sử",
        metadata: null,
        createdAt: "2026-12-31T08:02:00Z",
      },
      {
        id: 3,
        swarmId: run.id,
        fromAgent: "wave-1",
        toAgent: "orchestrator",
        kind: "checkpoint",
        content: "Đã lưu trạng thái",
        metadata: null,
        createdAt: "2026-12-31T08:03:00Z",
      },
    ]);

    render(<SwarmChatInlinePanel detail={detail} hasFinalMessageInChat={true} />);

    // Steps timeline defaults collapsed when run is completed
    await user.click(screen.getByRole("button", { name: /Các bước thực thi \(3\)/i }));

    expect(screen.getByText("Bàn giao")).toBeInTheDocument();
    expect(screen.getByText("Nén ngữ cảnh")).toBeInTheDocument();
    expect(screen.getByText("Điểm lưu")).toBeInTheDocument();
  });

  it("renders Multi-Layer Progress Hierarchy stepper and filters board on tier/event pill click", async () => {
    const user = userEvent.setup();
    const run = makeRun({ reworkRound: 1, maxReworkRounds: 3 });
    vi.mocked(api.listSwarmRuns).mockResolvedValue([run]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(run));
    vi.mocked(api.listSwarmBoardMessages).mockResolvedValue(undefined as unknown as SwarmMessage[]);

    render(<SwarmTopologyView initialSwarmId={run.id} />);
    await screen.findByText("Bàn giao ngữ cảnh sang phiên 2");

    const hierarchy = screen.getByRole("region", { name: "Tiến độ đa tầng Swarm" });
    expect(within(hierarchy).getByText("1 phiên • 1 tin")).toBeInTheDocument();
    expect(within(hierarchy).getByText("R1/3 (2 vòng)")).toBeInTheDocument();
    expect(within(hierarchy).getByText("W2 • 1 tin")).toBeInTheDocument();
    expect(within(hierarchy).getByText("1 worker • 2 tin")).toBeInTheDocument();
    expect(within(hierarchy).getByRole("button", { name: "Checkpoint: 1" })).toBeInTheDocument();
    expect(within(hierarchy).getByRole("button", { name: "Rework: 1" })).toBeInTheDocument();
    expect(within(hierarchy).getByRole("button", { name: "Compact: 1" })).toBeInTheDocument();
    expect(within(hierarchy).getByRole("button", { name: "Handoff: 1" })).toBeInTheDocument();

    // Switch away from messages tab first to verify clicking tier pill navigates back to messages
    await user.click(screen.getByRole("button", { name: /Kết quả & Artifacts/i }));

    // Click Session tier pill -> filters to session layer
    const sessionPill = within(hierarchy).getByRole("button", { name: /Session/i });
    await user.click(sessionPill);
    expect(sessionPill).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Bàn giao ngữ cảnh sang phiên 2")).toBeInTheDocument();
    expect(screen.queryByText("Đã nén ngữ cảnh bộ nhớ")).not.toBeInTheDocument();

    // Toggle Session pill off, then click Wave tier pill
    await user.click(sessionPill);
    const wavePill = within(hierarchy).getByRole("button", { name: /Wave/i });
    await user.click(wavePill);
    expect(wavePill).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Lưu checkpoint sau Wave 2")).toBeInTheDocument();
    expect(screen.queryByText("Bàn giao ngữ cảnh sang phiên 2")).not.toBeInTheDocument();

    // Toggle Wave off, click Round pill -> selects latest round (1)
    await user.click(wavePill);
    const roundPill = within(hierarchy).getByRole("button", { name: /Round/i });
    await user.click(roundPill);
    expect(roundPill).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Yêu cầu sửa lại định dạng bảng")).toBeInTheDocument();
    expect(screen.queryByText("Đã nén ngữ cảnh bộ nhớ")).not.toBeInTheDocument();

    // Toggle Round off, click Compact event chip
    await user.click(roundPill);
    const compactChip = within(hierarchy).getByRole("button", { name: "Compact: 1" });
    await user.click(compactChip);
    expect(compactChip).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Đã nén ngữ cảnh bộ nhớ")).toBeInTheDocument();
    expect(screen.queryByText("Yêu cầu sửa lại định dạng bảng")).not.toBeInTheDocument();
  });

  it("queries api.listSwarmBoardMessages with layer, kind, and round filters and falls back on error", async () => {
    const user = userEvent.setup();
    const run = makeRun();
    const serverOnlyMessage: SwarmMessage = {
      id: 999,
      swarmId: run.id,
      fromAgent: "wave-3",
      toAgent: "orchestrator",
      kind: "checkpoint",
      content: "Thông điệp lọc từ backend (Round 1)",
      metadata: { layer: "wave", round: 1, waveIndex: 3 },
      createdAt: "2026-12-31T08:10:00Z",
    };

    vi.mocked(api.listSwarmRuns).mockResolvedValue([run]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(run));
    vi.mocked(api.listSwarmBoardMessages).mockResolvedValue([serverOnlyMessage]);

    render(<SwarmTopologyView initialSwarmId={run.id} />);
    await screen.findByText("Bàn giao ngữ cảnh sang phiên 2");
    expect(api.listSwarmBoardMessages).not.toHaveBeenCalled();

    const filterBar = screen.getByRole("region", { name: "Bộ lọc bảng tin Swarm" });
    await user.click(within(filterBar).getByRole("button", { name: "Wave" }));
    await waitFor(() => {
      expect(api.listSwarmBoardMessages).toHaveBeenCalledWith(run.id, { layer: "wave" });
    });
    expect(await screen.findByText("Thông điệp lọc từ backend (Round 1)")).toBeInTheDocument();

    await user.click(within(filterBar).getByRole("button", { name: "Checkpoint" }));
    await waitFor(() => {
      expect(api.listSwarmBoardMessages).toHaveBeenCalledWith(run.id, {
        layer: "wave",
        kind: "checkpoint",
      });
    });

    const roundSelect = within(filterBar).getByRole("combobox", { name: "Lọc theo vòng" });
    await user.selectOptions(roundSelect, "1");
    await waitFor(() => {
      expect(api.listSwarmBoardMessages).toHaveBeenCalledWith(run.id, {
        layer: "wave",
        kind: "checkpoint",
        round: 1,
      });
    });

    // If backend call throws/rejects, fall back cleanly to client-side filtering on detail.messages
    vi.mocked(api.listSwarmBoardMessages).mockRejectedValueOnce(new Error("backend unavailable"));
    await user.selectOptions(roundSelect, "0");
    await waitFor(() => {
      expect(api.listSwarmBoardMessages).toHaveBeenCalledWith(run.id, {
        layer: "wave",
        kind: "checkpoint",
        round: 0,
      });
    });
    expect(
      await screen.findByText("Không có thông điệp nào khớp bộ lọc hiện tại."),
    ).toBeInTheDocument();
  });

  it("surfaces multi-layer Swarm progress summary in ControlBoard Kanban view", async () => {
    const user = userEvent.setup();
    const run1 = makeRun({
      id: "cb-swarm-1",
      jobId: "job-multi",
      status: "completed",
      reworkRound: 1,
      maxReworkRounds: 3,
      plan: {
        goal: "Goal 1",
        analysis: "Analysis",
        selectedSkills: [],
        tasks: [
          {
            agentKey: "researcher",
            name: "Researcher",
            objective: "Collect data",
            assignedSkills: [],
            servers: [],
            dependsOn: [],
            expectedOutputs: [],
          },
          {
            agentKey: "writer",
            name: "Writer",
            objective: "Draft report",
            assignedSkills: [],
            servers: [],
            dependsOn: ["researcher"],
            expectedOutputs: [],
          },
        ],
      },
    });
    const run2 = makeRun({
      id: "cb-swarm-2",
      jobId: "job-multi",
      status: "reworking",
      reworkRound: 2,
      maxReworkRounds: 3,
      plan: {
        goal: "Goal 2",
        analysis: "Analysis",
        selectedSkills: [],
        tasks: [
          {
            agentKey: "reviewer",
            name: "Reviewer",
            objective: "Verify draft",
            assignedSkills: [],
            servers: [],
            dependsOn: [],
            expectedOutputs: [],
          },
        ],
      },
    });

    vi.mocked(api.listJobs).mockResolvedValue([]);
    vi.mocked(api.listFlows).mockResolvedValue([]);
    vi.mocked(api.listSwarmRuns).mockResolvedValue([run2, run1]);
    vi.mocked(api.getSwarmDetail).mockResolvedValue(makeDetail(run2));

    render(<ControlBoard initialViewMode="kanban" />);

    const summary = await screen.findByRole("region", {
      name: "Tổng quan tiến độ Swarm đa tầng",
    });
    expect(within(summary).getByText("2 (1 chạy)")).toBeInTheDocument();
    expect(within(summary).getByText("R2/3")).toBeInTheDocument();
    expect(within(summary).getByText("3 (max 2)")).toBeInTheDocument();
    expect(within(summary).getByText("3 (1 chạy)")).toBeInTheDocument();
    expect(within(summary).getByText("1 chuỗi đa phiên")).toBeInTheDocument();
    expect(within(summary).getByText("1 đang sửa lại")).toBeInTheDocument();

    // Clicking CTA switches to Swarm Topology view
    await user.click(within(summary).getByRole("button", { name: "Xem sơ đồ Swarm →" }));
    await waitFor(() => {
      expect(api.getSwarmDetail).toHaveBeenCalledWith("cb-swarm-2");
    });
  });
});
