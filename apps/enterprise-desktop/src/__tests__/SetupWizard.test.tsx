import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      listRoles: vi.fn(),
      listApps: vi.fn(),
      installApp: vi.fn(),
      probeLocalReadiness: vi.fn(),
      saveSettings: vi.fn(),
      llmPing: vi.fn(),
      completeSetup: vi.fn(),
    },
  };
});

import { api } from "../api";
import SetupWizard from "../pages/SetupWizard";

async function advanceToStep3(user: ReturnType<typeof userEvent.setup>) {
  await screen.findByText(/Văn phòng/);
  await user.click(screen.getByRole("button", { name: "Tiếp tục →" }));
  await screen.findByText(/Kiểm tra & kích hoạt Craft Apps/);
  await user.click(screen.getByRole("button", { name: "Tiếp tục →" }));
  await screen.findByText("Chọn nhà cung cấp AI (LLM)");
}

describe("SetupWizard Step 3", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listRoles).mockResolvedValue([
      {
        role: "office",
        nameVi: "Văn phòng",
        descriptionVi: "PDF, Word, Excel",
        apps: ["pdf"],
        flows: ["flow-1"],
        knowledgeTemplates: ["SOP"],
      },
    ]);
    vi.mocked(api.listApps).mockResolvedValue([
      {
        name: "pdf",
        displayName: "PdfCraft",
        inRoles: true,
        status: "Ready",
        source: "installed",
        version: "1.0.0",
        latestVersion: "1.0.0",
        updateAvailable: false,
        repo: null,
        upstreamRepo: null,
        releaseSource: null,
      },
    ]);
    vi.mocked(api.probeLocalReadiness).mockRejectedValue(new Error("offline test"));
    vi.mocked(api.completeSetup).mockResolvedValue([]);
  });

  it("exposes Web LLM, OpenAI, Anthropic, Gemini alongside Ollama and Scripted options", async () => {
    const user = userEvent.setup();
    render(<SetupWizard onComplete={vi.fn()} />);
    await advanceToStep3(user);

    const select = screen.getByLabelText("Chế độ") as HTMLSelectElement;
    const optionValues = Array.from(select.options).map((o) => o.value);
    expect(optionValues).toEqual(
      expect.arrayContaining([
        "ollama_cloud",
        "ollama_local",
        "chatgpt_web",
        "claude_web",
        "gemini_web",
        "openai",
        "anthropic",
        "gemini",
        "scripted",
      ]),
    );
  });

  it("switches defaults for OpenAI/Anthropic/Gemini and completes Web LLM setup without apiKey", async () => {
    const user = userEvent.setup();
    const onComplete = vi.fn();
    render(<SetupWizard onComplete={onComplete} />);
    await advanceToStep3(user);

    const select = screen.getByLabelText("Chế độ");

    await user.selectOptions(select, "openai");
    expect(screen.getByLabelText("Endpoint URL")).toHaveValue("https://api.openai.com");
    expect(screen.getByLabelText("Model")).toHaveValue("gpt-4o-mini");

    await user.selectOptions(select, "anthropic");
    expect(screen.getByLabelText("Endpoint URL")).toHaveValue("https://api.anthropic.com");

    await user.selectOptions(select, "gemini");
    expect(screen.getByLabelText("Endpoint URL")).toHaveValue(
      "https://generativelanguage.googleapis.com",
    );

    await user.selectOptions(select, "chatgpt_web");
    expect(screen.queryByLabelText("Endpoint URL")).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/API Key/i)).not.toBeInTheDocument();
    expect(
      screen.getByText(/không yêu cầu API Key hay cài Ollama/i),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Tiếp tục →" }));
    await user.click(screen.getByRole("button", { name: "Hoàn tất cài đặt" }));

    await waitFor(() => {
      expect(api.completeSetup).toHaveBeenCalledWith({
        roles: ["office"],
        provider: "chatgpt_web",
        baseUrl: "",
        model: "web/chatgpt-default",
        apiKey: undefined,
        knowledgeDir: undefined,
      });
      expect(onComplete).toHaveBeenCalledTimes(1);
    });
  });
});
