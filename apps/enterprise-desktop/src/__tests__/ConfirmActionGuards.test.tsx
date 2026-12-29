import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AppStatusDto, BusinessMcpDto, FlowGraph, SetupStateDto } from "../api";

const eventHandlers = new Map<string, (event: { payload: unknown }) => void>();

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (eventName: string, handler: (event: { payload: unknown }) => void) => {
    eventHandlers.set(eventName, handler);
    return () => {
      eventHandlers.delete(eventName);
    };
  }),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
  save: vi.fn(),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      listBusinessMcps: vi.fn(),
      saveBusinessMcp: vi.fn(),
      deleteBusinessMcp: vi.fn(),
      listApps: vi.fn(),
      getSettings: vi.fn(),
      uninstallApp: vi.fn(),
      listFlows: vi.fn(),
      deleteFlow: vi.fn(),
      listConversations: vi.fn(),
      listTaskCheckpoints: vi.fn(),
      deleteConversation: vi.fn(),
      listSkills: vi.fn(),
      getAllWebProvidersStatus: vi.fn(),
      getLlmGatewayStatus: vi.fn(),
      getChatLogs: vi.fn(),
      getJobDetail: vi.fn(),
    },
  };
});

import { api } from "../api";
import AppManager from "../pages/AppManager";
import BusinessMcps from "../pages/BusinessMcps";
import CopilotChat from "../pages/CopilotChat";
import FlowDesigner from "../pages/FlowDesigner";
import { confirmAction } from "../utils/dialog";

describe("confirmAction helper & destructive guards", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    eventHandlers.clear();
  });

  it("awaits both synchronous boolean and Tauri v2 async Promise<boolean> window.confirm", async () => {
    const originalConfirm = window.confirm;
    try {
      window.confirm = vi.fn(() => false);
      expect(await confirmAction("Delete?")).toBe(false);

      window.confirm = vi.fn(() => true);
      expect(await confirmAction("Delete?")).toBe(true);

      window.confirm = vi.fn(
        () => Promise.resolve(false) as unknown as boolean,
      );
      expect(await confirmAction("Async cancel?")).toBe(false);

      window.confirm = vi.fn(
        () => Promise.resolve(true) as unknown as boolean,
      );
      expect(await confirmAction("Async confirm?")).toBe(true);
    } finally {
      window.confirm = originalConfirm;
    }
  });

  it("BusinessMcps validates & submits OAuth 2.0 PKCE fields and guards delete with confirmAction", async () => {
    const user = userEvent.setup();
    const mcp: BusinessMcpDto = {
      id: "jira",
      displayName: "Jira Cloud",
      transport: "streamable_http",
      url: "https://jira.company.vn/mcp",
      command: "",
      args: [],
      authKind: "o_auth2_pkce",
      authHeader: null,
      hasSecret: true,
      enabled: true,
      oauth: null,
    };
    vi.mocked(api.listBusinessMcps).mockResolvedValue([mcp]);
    vi.mocked(api.saveBusinessMcp).mockResolvedValue(mcp);
    vi.mocked(api.deleteBusinessMcp).mockResolvedValue(undefined as never);

    const originalConfirm = window.confirm;
    window.confirm = vi.fn(
      () => Promise.resolve(false) as unknown as boolean,
    );

    try {
      render(<BusinessMcps />);
      expect(await screen.findByText("Jira Cloud")).toBeInTheDocument();

      // Cancel delete -> must NOT invoke deleteBusinessMcp
      await user.click(screen.getByRole("button", { name: "Xóa" }));
      await waitFor(() => {
        expect(window.confirm).toHaveBeenCalledTimes(1);
      });
      expect(api.deleteBusinessMcp).not.toHaveBeenCalled();

      // Confirm delete -> invokes deleteBusinessMcp
      window.confirm = vi.fn(
        () => Promise.resolve(true) as unknown as boolean,
      );
      await user.click(screen.getByRole("button", { name: "Xóa" }));
      await waitFor(() => {
        expect(api.deleteBusinessMcp).toHaveBeenCalledWith("jira");
      });

      // Open form & test OAuth 2.0 PKCE inputs
      await user.click(screen.getByRole("button", { name: "+ Thêm Business MCP" }));
      await user.type(screen.getByPlaceholderText("vd: jira, erp, sap"), "erp");
      await user.selectOptions(
        screen.getByDisplayValue("Bearer Token"),
        "o_auth2_pkce",
      );

      // Required OAuth fields missing -> shows validation error
      await user.click(screen.getByRole("button", { name: "Lưu Business MCP" }));
      expect(
        await screen.findByText(/OAuth 2\.0 PKCE yêu cầu nhập đầy đủ/),
      ).toBeInTheDocument();
      expect(api.saveBusinessMcp).not.toHaveBeenCalled();

      await user.type(
        screen.getByLabelText("OAuth Authorization URL"),
        "https://auth.company.vn/oauth/authorize",
      );
      await user.type(
        screen.getByLabelText("OAuth Token URL"),
        "https://auth.company.vn/oauth/token",
      );
      await user.type(screen.getByLabelText("OAuth Client ID"), "eaa-client");
      await user.type(
        screen.getByLabelText(/OAuth Scopes/),
        "read:erp, write:po offline_access",
      );
      await user.type(
        screen.getByLabelText("OAuth Redirect URI (tùy chọn)"),
        "http://127.0.0.1:8787/cb",
      );

      await user.click(screen.getByRole("button", { name: "Lưu Business MCP" }));
      await waitFor(() => {
        expect(api.saveBusinessMcp).toHaveBeenCalledWith(
          expect.objectContaining({
            id: "erp",
            authKind: "o_auth2_pkce",
            oauth: {
              auth_url: "https://auth.company.vn/oauth/authorize",
              token_url: "https://auth.company.vn/oauth/token",
              client_id: "eaa-client",
              scopes: ["read:erp", "write:po", "offline_access"],
              redirect_uri: "http://127.0.0.1:8787/cb",
            },
          }),
        );
      });
    } finally {
      window.confirm = originalConfirm;
    }
  });

  it("AppManager subscribes to app-index-updated and guards uninstall with confirmAction", async () => {
    const user = userEvent.setup();
    const installedApp: AppStatusDto = {
      name: "pdf",
      displayName: "PdfCraft",
      inRoles: true,
      status: "Ready",
      source: "installed",
      version: "1.2.3",
      latestVersion: "1.2.3",
      updateAvailable: false,
      repo: null,
      upstreamRepo: null,
      releaseSource: null,
    };
    const settings: SetupStateDto = {
      completed: true,
      roles: ["office"],
      knowledgeDirs: [],
      providerMode: "ollama_cloud",
      baseUrl: "https://ollama.com",
      model: "gpt-oss:120b",
      visionModel: null,
      models: [],
      pollSecs: 60,
      hasApiKey: true,
      allowExternalRead: false,
      allowedReadDirs: [],
      manifestUrl: null,
      workspacesDir: "D:\\work",
      autoUpdateOnStartup: true,
    };
    vi.mocked(api.listApps).mockResolvedValue([installedApp]);
    vi.mocked(api.getSettings).mockResolvedValue(settings);
    vi.mocked(api.uninstallApp).mockResolvedValue(undefined as never);

    const onAppsChanged = vi.fn();
    const originalConfirm = window.confirm;
    window.confirm = vi.fn(
      () => Promise.resolve(false) as unknown as boolean,
    );

    try {
      render(<AppManager onAppsChanged={onAppsChanged} />);
      expect(await screen.findByText("PdfCraft")).toBeInTheDocument();

      // app-index-updated triggers live refresh
      const handler = eventHandlers.get("app-index-updated");
      expect(handler).toBeDefined();
      const callsBefore = vi.mocked(api.listApps).mock.calls.length;
      handler?.({ payload: { reason: "craft_cli_activated" } });
      await waitFor(() => {
        expect(vi.mocked(api.listApps).mock.calls.length).toBeGreaterThan(callsBefore);
        expect(onAppsChanged).toHaveBeenCalled();
      });

      // Cancel uninstall -> does NOT call uninstallApp
      await user.click(screen.getByRole("button", { name: "Gỡ" }));
      await waitFor(() => expect(window.confirm).toHaveBeenCalledTimes(1));
      expect(api.uninstallApp).not.toHaveBeenCalled();

      // Confirm uninstall -> calls uninstallApp
      window.confirm = vi.fn(
        () => Promise.resolve(true) as unknown as boolean,
      );
      await user.click(screen.getByRole("button", { name: "Gỡ" }));
      await waitFor(() => {
        expect(api.uninstallApp).toHaveBeenCalledWith("pdf");
      });
    } finally {
      window.confirm = originalConfirm;
    }
  });

  it("FlowDesigner guards custom flow deletion with confirmAction", async () => {
    const user = userEvent.setup();
    const customFlow: FlowGraph = {
      id: "custom-report-flow",
      name: "Báo cáo tùy chỉnh",
      description: "Test flow",
      tainted_input: false,
      nodes: [
        {
          id: "n1",
          kind: "trigger",
          label: "Bắt đầu",
          x: 40,
          y: 40,
          config: { trigger_type: "manual" },
        },
      ],
      edges: [],
      tool_tiers: {},
    };
    vi.mocked(api.listFlows).mockResolvedValue([customFlow]);
    vi.mocked(api.listBusinessMcps).mockResolvedValue([]);
    vi.mocked(api.deleteFlow).mockResolvedValue(undefined as never);

    const originalConfirm = window.confirm;
    window.confirm = vi.fn(
      () => Promise.resolve(false) as unknown as boolean,
    );

    try {
      render(<FlowDesigner />);
      expect(await screen.findByRole("button", { name: "Xóa flow" })).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Xóa flow" }));
      await waitFor(() => expect(window.confirm).toHaveBeenCalledTimes(1));
      expect(api.deleteFlow).not.toHaveBeenCalled();

      window.confirm = vi.fn(
        () => Promise.resolve(true) as unknown as boolean,
      );
      await user.click(screen.getByRole("button", { name: "Xóa flow" }));
      await waitFor(() => {
        expect(api.deleteFlow).toHaveBeenCalledWith("custom-report-flow");
      });
    } finally {
      window.confirm = originalConfirm;
    }
  });

  it("CopilotChat guards conversation deletion with confirmAction", async () => {
    const user = userEvent.setup();
    vi.mocked(api.getSettings).mockResolvedValue({
      completed: true,
      roles: ["office"],
      knowledgeDirs: [],
      providerMode: "ollama_cloud",
      baseUrl: "https://ollama.com",
      model: "gpt-oss:120b",
      visionModel: null,
      models: [],
      pollSecs: 60,
      hasApiKey: true,
      allowExternalRead: false,
      allowedReadDirs: [],
      manifestUrl: null,
      workspacesDir: "D:\\work",
      autoUpdateOnStartup: true,
    });
    vi.mocked(api.listConversations).mockResolvedValue([
      {
        id: "conv-1",
        title: "Hội thoại thử nghiệm",
        status: "completed",
        workspace: "D:\\work",
        inputPath: null,
        messageCount: 2,
        lastMessage: "Xin chào",
        createdAt: "2026-12-29T00:00:00Z",
        updatedAt: "2026-12-29T00:00:00Z",
      },
    ]);
    vi.mocked(api.listTaskCheckpoints).mockResolvedValue([]);
    vi.mocked(api.listSkills).mockResolvedValue([]);
    vi.mocked(api.getAllWebProvidersStatus).mockResolvedValue([]);
    vi.mocked(api.getLlmGatewayStatus).mockRejectedValue(new Error("n/a"));
    vi.mocked(api.deleteConversation).mockResolvedValue(undefined as never);

    const originalConfirm = window.confirm;
    window.confirm = vi.fn(
      () => Promise.resolve(false) as unknown as boolean,
    );

    try {
      render(
        <CopilotChat
          activeConversationId={null}
          onSelectConversation={vi.fn()}
        />,
      );

      await user.click(
        screen.getByTitle("Mở cột trái (Sessions & Checkpoints)"),
      );
      expect(await screen.findByText("Hội thoại thử nghiệm")).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Xóa" }));
      await waitFor(() => expect(window.confirm).toHaveBeenCalledTimes(1));
      expect(api.deleteConversation).not.toHaveBeenCalled();

      window.confirm = vi.fn(
        () => Promise.resolve(true) as unknown as boolean,
      );
      await user.click(screen.getByRole("button", { name: "Xóa" }));
      await waitFor(() => {
        expect(api.deleteConversation).toHaveBeenCalledWith("conv-1");
      });
    } finally {
      window.confirm = originalConfirm;
    }
  });
});
