import { expect, test } from "@playwright/test";

const MOCK_SETUP_STATE = {
  completed: true,
  roles: ["office"],
  knowledgeDirs: [],
  providerMode: "ollama_local",
  baseUrl: "http://localhost:11434",
  model: "llama3.2",
  visionModel: null,
  models: [],
  pollSecs: 0,
  hasApiKey: false,
  allowExternalRead: false,
  allowedReadDirs: [],
  manifestUrl: null,
  workspacesDir: "",
  autoUpdateOnStartup: false,
  hitlLevel: "balanced",
  fallbackRoutes: [],
};

test.beforeEach(async ({ page }) => {
  await page.addInitScript((setupState) => {
    const callbacks = new Map<number, (event: unknown) => void>();
    const invokedCmds: string[] = [];
    let mcps = [
      {
        id: "crm-mock",
        displayName: "CRM Demo Server",
        transport: "streamable_http",
        url: "https://example.com/mcp",
        command: "",
        args: [],
        authKind: "none",
        authHeader: null,
        hasSecret: false,
        enabled: true,
        oauth: null,
      },
    ];
    let nextId = 1;

    const handleInvoke = async (cmd: string, args?: Record<string, unknown>) => {
      invokedCmds.push(cmd);
      switch (cmd) {
        case "get_setup_state":
        case "get_settings":
          return setupState;
        case "list_business_mcps":
          return mcps;
        case "delete_business_mcp": {
          const id = String(args?.id ?? "");
          mcps = mcps.filter((m) => m.id !== id);
          return null;
        }
        case "list_apps":
        case "list_jobs":
        case "list_flows":
        case "list_swarm_runs":
        case "list_conversations":
        case "list_skills":
        case "list_skill_proposals":
        case "list_task_checkpoints":
        case "inspect_mcp_processes":
        case "get_all_web_providers_status":
        case "kb_list_workspaces":
          return [];
        case "list_roles":
          return [
            {
              role: "office",
              nameVi: "Văn phòng",
              descriptionVi: "Office role",
              apps: [],
              flows: [],
              knowledgeTemplates: [],
            },
          ];
        case "check_vision_status":
          return {
            provider: "ollama_local",
            primaryModel: "llama3.2",
            primarySupportsVision: false,
            visionModel: null,
            visionModelSupportsVision: false,
            effectiveVisionReady: true,
            warningVi: null,
            guidanceVi: null,
            recommendedCloudModels: [],
          };
        case "get_llm_gateway_status":
          return {
            activeProvider: "ollama_local",
            activeModel: "llama3.2",
            activeRouteId: "ollama_local",
            gatewayEnabled: true,
            routes: [],
            fallbackRoutes: [],
            totalInputTokens: 0,
            totalOutputTokens: 0,
            totalCostUsd: 0,
            ledgerCalls: 0,
          };
        case "list_synced_tools":
          return {
            indexPath: "",
            indexSizeBytes: 0,
            routingCachePath: "",
            routingCacheExists: false,
            embedderId: "mock",
            totalTools: 0,
            domains: {},
            tools: [],
          };
        case "list_improvement_proposals":
          return { proposals: [], historyCount: 0, canUndo: false };
        case "eaa_get_update_status":
          return { phase: "idle", info: null, downloadedBytes: 0, totalBytes: null, error: null };
        case "eaa_get_update_settings":
          return {
            enabled: false,
            autoDownload: false,
            checkIntervalMins: 60,
            githubRepo: "local/mock",
            dismissedVersion: null,
            currentVersion: "0.4.14",
          };
        case "plugin:event|listen":
          return nextId++;
        case "plugin:event|unlisten":
          return null;
        default:
          return null;
      }
    };

    const tauriWindow = window as unknown as Record<string, unknown>;
    tauriWindow.__invokedCmds = invokedCmds;
    tauriWindow.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: () => {},
    };
    tauriWindow.__TAURI_INTERNALS__ = {
      invoke: (cmd: string, args?: Record<string, unknown>) => handleInvoke(cmd, args),
      transformCallback: (callback: (event: unknown) => void) => {
        const id = nextId++;
        callbacks.set(id, callback);
        return id;
      },
      unregisterCallback: (id: number) => {
        callbacks.delete(id);
      },
      convertFileSrc: (filePath: string) => filePath,
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { label: "main" },
      },
    };
  }, MOCK_SETUP_STATE);
});

test("desktop shell renders, Command Palette dialog closes on Escape, and lazy tabs load", async ({
  page,
}) => {
  const pageErrors: string[] = [];
  page.on("pageerror", (err) => pageErrors.push(err.message));

  await page.goto("/");
  await expect(page.locator(".app-shell")).toBeVisible();

  await page.keyboard.press("Control+k");
  const dialog = page.getByRole("dialog", { name: "Command Palette" });
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveAttribute("aria-modal", "true");

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();

  await page.getByRole("button", { name: /Control Board/i }).click();
  await expect(page.getByText("Đang chờ", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: /Cài đặt/i }).first().click();
  await page.getByRole("tab", { name: /Business MCPs/i }).click();
  await expect(page.getByText("CRM Demo Server")).toBeVisible();

  // Delete confirmation guard: dismissing confirm must NOT invoke delete_business_mcp.
  page.once("dialog", async (dlg) => {
    expect(dlg.type()).toBe("confirm");
    await dlg.dismiss();
  });
  await page.getByRole("button", { name: "Xóa" }).first().click();
  await expect(page.getByText("CRM Demo Server")).toBeVisible();
  const afterCancel = await page.evaluate(() =>
    ((window as unknown as { __invokedCmds?: string[] }).__invokedCmds ?? []).filter(
      (c) => c === "delete_business_mcp",
    ),
  );
  expect(afterCancel).toEqual([]);

  // Accepting confirm MUST invoke delete_business_mcp and remove the item.
  page.once("dialog", async (dlg) => {
    expect(dlg.type()).toBe("confirm");
    await dlg.accept();
  });
  await page.getByRole("button", { name: "Xóa" }).first().click();
  await expect(page.getByText("CRM Demo Server")).toBeHidden();
  const afterAccept = await page.evaluate(() =>
    ((window as unknown as { __invokedCmds?: string[] }).__invokedCmds ?? []).filter(
      (c) => c === "delete_business_mcp",
    ),
  );
  expect(afterAccept).toEqual(["delete_business_mcp"]);

  expect(pageErrors).toEqual([]);
});
