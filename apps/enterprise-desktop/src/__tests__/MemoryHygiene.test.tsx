import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ArtifactDto, JobCardDto, JobDetailDto, SessionHistoryDto } from "../api";

type ListenerFn = (event: { payload: unknown }) => void;

const listeners = new Map<string, ListenerFn>();
const unlistenSpies = new Map<string, ReturnType<typeof vi.fn>>();

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((eventName: string, cb: ListenerFn) => {
    listeners.set(eventName, cb);
    const spy = vi.fn();
    unlistenSpies.set(eventName, spy);
    return Promise.resolve(spy);
  }),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
  save: vi.fn().mockResolvedValue(null),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({
  openPath: vi.fn().mockResolvedValue(undefined),
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      listConversations: vi.fn().mockResolvedValue([]),
      getSettings: vi.fn().mockResolvedValue({
        completed: true,
        roles: ["office"],
        knowledgeDirs: [],
        providerMode: "scripted",
        baseUrl: "https://ollama.com",
        model: "gpt-oss:120b",
        visionModel: null,
        models: [],
        pollSecs: 60,
        hasApiKey: true,
        allowExternalRead: false,
        allowedReadDirs: [],
        manifestUrl: null,
        workspacesDir: "C:\\ws",
        autoUpdateOnStartup: false,
      }),
      listTaskCheckpoints: vi.fn().mockResolvedValue([]),
      kbListWorkspaces: vi.fn().mockResolvedValue([]),
      getLlmGatewayStatus: vi.fn().mockResolvedValue({
        activeProvider: "scripted",
        activeModel: "gpt-oss:120b",
        activeRouteId: "scripted",
        gatewayEnabled: false,
        routes: [],
        fallbackRoutes: [],
        totalInputTokens: 0,
        totalOutputTokens: 0,
        totalCostUsd: 0,
        ledgerCalls: 0,
      }),
      getAllWebProvidersStatus: vi.fn().mockResolvedValue([]),
      listImprovementProposals: vi.fn().mockResolvedValue({
        proposals: [],
        historyCount: 0,
        canUndo: false,
      }),
      listSyncedTools: vi.fn().mockResolvedValue({
        indexPath: "tools_index.bin",
        indexSizeBytes: 0,
        routingCachePath: "routing_cache.bin",
        routingCacheExists: false,
        embedderId: "test",
        totalTools: 0,
        domains: {},
        tools: [],
      }),
      inspectMcpProcesses: vi.fn().mockResolvedValue([]),
      probeLocalReadiness: vi.fn().mockRejectedValue(new Error("skip")),
      getSessionHistory: vi.fn(),
      getJobDetail: vi.fn(),
      getSwarmByJob: vi.fn().mockResolvedValue(null),
      listDesignProjects: vi.fn().mockResolvedValue([]),
      readArtifactPreview: vi.fn().mockResolvedValue({
        artifact: {
          id: "art-1",
          name: "report.md",
          filePath: "C:\\ws\\report.md",
          extension: "md",
          kind: "markdown",
          appLabel: "WordCraft",
          sizeBytes: 12,
          modifiedAt: "2026-12-30T00:00:00Z",
          exists: true,
          previewImageUrl: null,
          jobId: "job-1",
          producer: null,
        },
        previewKind: "markdown",
        textContent: "hello",
        tableRows: null,
        imageDataUrl: null,
        summaryNote: null,
        truncated: false,
      }),
      listJobs: vi.fn(),
      listFlows: vi.fn().mockResolvedValue([]),
      listSwarmRuns: vi.fn().mockResolvedValue([]),
    },
  };
});

import { api } from "../api";
import type { LiveToolCallItem } from "../components/ExecutionPlanTracker";
import CopilotChat, {
  appendCappedLiveToolCall,
  MAX_LIVE_TOOL_CALLS,
  MAX_TOOL_RESULT_SUMMARY_CHARS,
  truncateToolResultSummary,
} from "../pages/CopilotChat";
import ControlBoard from "../pages/ControlBoard";

function makeSessionHistory(jobId: string, title: string, fallback = false): SessionHistoryDto {
  const detail: JobDetailDto = {
    job: {
      id: jobId,
      title,
      source: "chat",
      flow_id: null,
      workspace: "C:\\ws",
      input_path: null,
      status: "completed",
      tainted: false,
      messages_json: "[]",
      active_servers_json: "[]",
      step_count: 1,
      verify_attempts: 0,
      token_in: 10,
      token_out: 20,
      cost_usd: 0,
      last_error: null,
      created_at: "2026-12-30T00:00:00Z",
      updated_at: "2026-12-30T00:00:00Z",
    },
    steps: [],
    approvals: [],
    tasks: [],
    snapshots: [],
    citations: [],
    previews: [],
    artifacts: [],
    totalTokens: 30,
    agentTokens: [],
    compactionCount: 0,
  };
  return {
    sessionId: jobId,
    job: detail.job,
    detail,
    chatLogs: [
      {
        id: 1,
        session_id: jobId,
        turn_no: 1,
        role: "assistant",
        content: fallback ? "done with fallback" : `reply for ${jobId}`,
        tool_name: null,
        tool_args_json: null,
        tool_result_summary: null,
        is_error: false,
        latency_ms: 0,
        created_at: "2026-12-30T00:00:00Z",
      },
    ],
    latestCheckpoint: null,
    pendingApproval: null,
  };
}

describe("Memory hygiene guards", () => {
  beforeEach(() => {
    listeners.clear();
    unlistenSpies.clear();
    vi.clearAllMocks();
  });

  it("caps liveToolCalls to MAX_LIVE_TOOL_CALLS and truncates resultSummary", () => {
    const longSummary = "x".repeat(MAX_TOOL_RESULT_SUMMARY_CHARS + 200);
    expect(truncateToolResultSummary(longSummary)?.length).toBe(
      MAX_TOOL_RESULT_SUMMARY_CHARS + 1,
    );
    expect(truncateToolResultSummary("short")).toBe("short");

    let list: LiveToolCallItem[] = [];
    for (let i = 0; i < MAX_LIVE_TOOL_CALLS + 25; i += 1) {
      list = appendCappedLiveToolCall(list, {
        id: `step-${i}`,
        stepNo: i,
        toolName: "word__write",
        phase: "exec",
        status: "ok",
        latencyMs: 5,
        resultSummary: longSummary,
        timestamp: "2026-12-30T00:00:00Z",
      });
    }
    expect(list).toHaveLength(MAX_LIVE_TOOL_CALLS);
    expect(list[0].id).toBe("step-25");
    expect(list[list.length - 1].id).toBe(`step-${MAX_LIVE_TOOL_CALLS + 24}`);
    expect(list[list.length - 1].resultSummary?.length).toBe(
      MAX_TOOL_RESULT_SUMMARY_CHARS + 1,
    );

    // Updating an existing id stays within the cap without duplicating.
    const updated = appendCappedLiveToolCall(list, {
      id: "step-25",
      stepNo: 25,
      toolName: "word__write",
      phase: "exec",
      status: "completed",
      latencyMs: 9,
      resultSummary: "updated",
    });
    expect(updated).toHaveLength(MAX_LIVE_TOOL_CALLS);
    expect(updated[0].status).toBe("completed");
    expect(updated[0].resultSummary).toBe("updated");
  });

  it("resets lastTokenEvent fallback badge and ignores late stream events after unmount", async () => {
    vi.mocked(api.getSessionHistory).mockImplementation(async (id: string) =>
      makeSessionHistory(id, `Session ${id}`),
    );

    const { rerender, unmount } = render(
      <CopilotChat
        activeConversationId="job-a"
        onSelectConversation={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("Session job-a")).toBeInTheDocument();
    });
    expect(listeners.has("agent://stream")).toBe(true);

    act(() => {
      listeners.get("agent://stream")?.({
        payload: {
          kind: "tokenUsage",
          jobId: "job-a",
          tokenIn: 10,
          tokenOut: 20,
          totalTokens: 30,
          costUsd: 0.01,
          provider: "ollama-fallback",
          model: "fallback-model",
          routeId: "ollama-fallback",
          effectiveProvider: "ollama-fallback",
          effectiveModel: "fallback-model",
          requestedRoute: "openai-primary",
          fallbackUsed: true,
          fallbackReason: "429",
          timestamp: "2026-12-30T00:00:01Z",
        },
      });
    });

    await waitFor(() => {
      expect(
        screen.getAllByText(/Fallback: openai-primary → fallback-model/).length,
      ).toBeGreaterThan(0);
    });

    rerender(
      <CopilotChat
        activeConversationId="job-b"
        onSelectConversation={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("Session job-b")).toBeInTheDocument();
    });
    expect(
      screen.queryAllByText(/Fallback: openai-primary → fallback-model/),
    ).toHaveLength(0);

    // Unmount and confirm stale event callback is gated by `active` flag without throwing.
    const streamCb = listeners.get("agent://stream");
    unmount();
    expect(() => {
      streamCb?.({
        payload: {
          kind: "statusChanged",
          jobId: "job-b",
          status: "failed",
          error: "late event",
          timestamp: "2026-12-30T00:00:02Z",
        },
      });
    }).not.toThrow();
    await waitFor(() => {
      expect(unlistenSpies.get("agent://stream")).toHaveBeenCalledTimes(1);
    });
  });

  it("clears ControlBoard artifact preview drawer when switching viewMode to swarm", async () => {
    const art: ArtifactDto = {
      id: "art-1",
      name: "report.md",
      filePath: "C:\\ws\\report.md",
      extension: "md",
      kind: "markdown",
      appLabel: "WordCraft",
      sizeBytes: 12,
      modifiedAt: "2026-12-30T00:00:00Z",
      exists: true,
      previewImageUrl: null,
      jobId: "job-1",
      producer: null,
    };
    const card: JobCardDto = {
      job: {
        id: "job-1",
        title: "Card Job",
        source: "chat",
        flow_id: null,
        workspace: "C:\\ws",
        input_path: null,
        status: "completed",
        tainted: false,
        messages_json: "[]",
        active_servers_json: "[]",
        step_count: 1,
        verify_attempts: 0,
        token_in: 1,
        token_out: 1,
        cost_usd: 0,
        last_error: null,
        created_at: "2026-12-30T00:00:00Z",
        updated_at: "2026-12-30T00:00:00Z",
      },
      taskCount: 0,
      assignedTaskCount: 0,
      pendingApprovalSummary: null,
      artifacts: [art],
      totalTokens: 2,
      agentTokens: [],
    };
    vi.mocked(api.listJobs).mockResolvedValue([card]);

    render(<ControlBoard />);

    const artPill = await screen.findByRole("button", { name: /report\.md/i });
    fireEvent.click(artPill);

    await waitFor(() => {
      expect(
        screen.getByRole("dialog", { name: /Xem nhanh tài liệu report\.md/i }),
      ).toBeInTheDocument();
    });

    const swarmTab = screen.getByRole("tab", { name: /Sơ đồ Swarm Multi-Agent/i });
    fireEvent.click(swarmTab);

    await waitFor(() => {
      expect(
        screen.queryByRole("dialog", { name: /Xem nhanh tài liệu report\.md/i }),
      ).not.toBeInTheDocument();
    });
  });
});
