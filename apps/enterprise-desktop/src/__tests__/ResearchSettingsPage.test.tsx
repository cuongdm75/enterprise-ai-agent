import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ResearchConnectivityDiagnosticDto, ResearchProviderDto } from "../api";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      researchListProviders: vi.fn(),
      researchSaveProvider: vi.fn(),
      researchWebSearch: vi.fn(),
      researchDiagnoseConnectivity: vi.fn(),
    },
  };
});

import { api } from "../api";
import ResearchSettingsPage from "../pages/ResearchSettingsPage";

const INITIAL_PROVIDERS: ResearchProviderDto[] = [
  {
    providerId: "tavily",
    enabled: true,
    endpointUrl: "https://api.tavily.com/search",
    priority: 10,
    defaultTtlHours: 24,
    hasApiKey: true,
    updatedAt: "2026-12-29T00:00:00Z",
  },
  {
    providerId: "duckduckgo",
    enabled: true,
    endpointUrl: null,
    priority: 50,
    defaultTtlHours: 12,
    hasApiKey: false,
    updatedAt: "2026-12-29T00:00:00Z",
  },
];

describe("ResearchSettingsPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.researchListProviders).mockResolvedValue(INITIAL_PROVIDERS);
  });

  it("loads providers and runs connectivity diagnostic IPC research_diagnose_connectivity", async () => {
    const user = userEvent.setup();
    const diag: ResearchConnectivityDiagnosticDto = {
      routeOrder: ["tavily", "duckduckgo"],
      providers: [
        {
          providerId: "tavily",
          kind: "tavily",
          enabled: true,
          activeInRouter: true,
          hasApiKey: true,
          endpointUrl: "https://api.tavily.com/search",
          priority: 10,
          coolingDown: false,
          source: "db",
        },
        {
          providerId: "duckduckgo",
          kind: "duckduckgo",
          enabled: true,
          activeInRouter: true,
          hasApiKey: false,
          endpointUrl: null,
          priority: 50,
          coolingDown: true,
          source: "default",
        },
      ],
      ollamaApiKeyPresent: true,
      proxyConfigured: true,
      proxyEnvVars: ["HTTPS_PROXY"],
      noProxyConfigured: false,
      hiddenBrowserAttached: true,
      probeStatus: "ok",
      probeProvider: "tavily",
      probeLatencyMs: 245,
      probeResultCount: 3,
      probeError: null,
      warnings: ["duckduckgo rate-limited"],
    };
    vi.mocked(api.researchDiagnoseConnectivity).mockResolvedValueOnce(diag);

    render(<ResearchSettingsPage />);
    expect(await screen.findByText("Tavily Search API")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Kiểm tra kết nối" }));

    await waitFor(() => {
      expect(api.researchDiagnoseConnectivity).toHaveBeenCalledWith(true);
    });

    expect(
      await screen.findByText(/Chẩn đoán kết nối thành công qua tavily \(245 ms, 3 kết quả\)\./),
    ).toBeInTheDocument();
    expect(screen.getByText("tavily → duckduckgo")).toBeInTheDocument();
    expect(screen.getByText("OLLAMA_API_KEY: Đã cấu hình")).toBeInTheDocument();
    expect(screen.getByText("Proxy: HTTPS_PROXY")).toBeInTheDocument();
    expect(screen.getByText("Hidden Browser: Sẵn sàng")).toBeInTheDocument();
    expect(screen.getByText("DuckDuckGo #50 (cooldown)")).toBeInTheDocument();
    expect(screen.getByText("duckduckgo rate-limited")).toBeInTheDocument();
  });

  it("shows error banner when connectivity diagnostic fails", async () => {
    const user = userEvent.setup();
    vi.mocked(api.researchDiagnoseConnectivity).mockRejectedValueOnce(
      new Error("network unreachable"),
    );

    render(<ResearchSettingsPage />);
    expect(await screen.findByText("Tavily Search API")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Kiểm tra kết nối" }));
    expect(
      await screen.findByText(/Chẩn đoán kết nối thất bại:.*network unreachable/),
    ).toBeInTheDocument();
  });

  it("saves updated provider configuration", async () => {
    const user = userEvent.setup();
    vi.mocked(api.researchSaveProvider).mockResolvedValueOnce({
      ...INITIAL_PROVIDERS[0],
      priority: 5,
    });

    render(<ResearchSettingsPage />);
    expect(await screen.findByText("Tavily Search API")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Lưu Tavily" }));
    await waitFor(() => {
      expect(api.researchSaveProvider).toHaveBeenCalledWith(
        expect.objectContaining({
          providerId: "tavily",
          enabled: true,
          priority: 10,
          defaultTtlHours: 24,
        }),
      );
    });
  });
});
