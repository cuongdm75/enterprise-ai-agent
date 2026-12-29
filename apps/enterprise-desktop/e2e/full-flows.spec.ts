import { expect, test, type Page } from "@playwright/test";
import path from "node:path";

const ARTIFACT_DIR =
  "C:\\Users\\cuong\\.gemini\\antigravity\\brain\\95903ec7-73f1-48ba-a2d6-93e4bcfa1e28";

const VIEWPORT = { width: 1280, height: 800 };

interface TelemetryTracker {
  pageErrors: string[];
  consoleErrors: string[];
  failedRequests: string[];
  assertClean: () => void;
}

function attachStrictMonitors(page: Page): TelemetryTracker {
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const failedRequests: string[] = [];

  page.on("pageerror", (err) => {
    pageErrors.push(err.message);
  });
  page.on("console", (msg) => {
    if (msg.type() === "error") {
      consoleErrors.push(msg.text());
    }
  });
  page.on("requestfailed", (req) => {
    failedRequests.push(`${req.method()} ${req.url()} (${req.failure()?.errorText ?? "failed"})`);
  });
  page.on("response", (res) => {
    if (res.status() >= 400) {
      failedRequests.push(`${res.status()} ${res.url()}`);
    }
  });

  return {
    pageErrors,
    consoleErrors,
    failedRequests,
    assertClean: () => {
      expect(pageErrors, `Uncaught page errors: ${pageErrors.join("; ")}`).toEqual([]);
      expect(consoleErrors, `Console errors: ${consoleErrors.join("; ")}`).toEqual([]);
      expect(failedRequests, `Failed HTTP requests: ${failedRequests.join("; ")}`).toEqual([]);
    },
  };
}

interface MockBridgeOptions {
  completed?: boolean;
  dialogOpenResult?: string | null;
  pendingApprovalOnLoad?: boolean;
  withTelemetry?: boolean;
}

async function installTauriMockBridge(page: Page, options: MockBridgeOptions = {}) {
  const initData = {
    completed: options.completed ?? true,
    dialogOpenResult: options.dialogOpenResult ?? null,
    pendingApprovalOnLoad: options.pendingApprovalOnLoad ?? false,
    withTelemetry: options.withTelemetry ?? true,
  };

  await page.addInitScript((opts) => {
    const callbacks = new Map<number, (event: unknown) => void>();
    const listeners = new Map<string, Array<{ eventId: number; handlerId: number }>>();
    const invokeLog: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    let nextId = 1;

    let setupState = {
      completed: opts.completed,
      roles: ["office"],
      knowledgeDirs: ["D:\\enterprise\\kb"],
      providerMode: "ollama_cloud",
      baseUrl: "https://ollama.com",
      model: "gpt-oss:120b",
      visionModel: "gemma4:31b",
      models: [
        {
          id: "model-1",
          label: "Model chính",
          model: "gpt-oss:120b",
          provider: "ollama_cloud",
          baseUrl: "https://ollama.com",
          role: "reasoning",
          strengths: "Suy luận sâu & điều phối",
          supportsVision: false,
        },
        {
          id: "model-2",
          label: "Vision / Đọc ảnh",
          model: "gemma4:31b",
          provider: "ollama_cloud",
          baseUrl: "https://ollama.com",
          role: "vision",
          strengths: "Đọc ảnh PDF/CAD",
          supportsVision: true,
        },
      ],
      pollSecs: 0,
      hasApiKey: true,
      allowExternalRead: false,
      allowedReadDirs: [],
      manifestUrl: null,
      workspacesDir: "D:\\enterprise\\workspaces",
      autoUpdateOnStartup: false,
      hitlLevel: "balanced",
      fallbackRoutes: ["ollama_local"],
    };

    const gatewayStatus = opts.withTelemetry
      ? {
          activeProvider: "ollama_cloud",
          activeModel: "gpt-oss:120b",
          activeRouteId: "ollama_cloud",
          gatewayEnabled: true,
          routes: [
            {
              id: "ollama_cloud",
              provider: "ollama_cloud",
              model: "gpt-oss:120b",
              baseUrl: "https://ollama.com",
              isPrimary: true,
              isFallback: false,
              hasApiKey: true,
              circuitOpen: false,
            },
            {
              id: "ollama_local",
              provider: "ollama_local",
              model: "llama3.2",
              baseUrl: "http://localhost:11434",
              isPrimary: false,
              isFallback: true,
              hasApiKey: false,
              circuitOpen: false,
            },
          ],
          fallbackRoutes: ["ollama_local"],
          totalInputTokens: 14200,
          totalOutputTokens: 3850,
          totalCostUsd: 0.0425,
          ledgerCalls: 12,
          costPerTaskUsd: 0.0085,
          passK: 0.917,
          passKTrials: 3,
        }
      : {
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

    const sampleArtifact = {
      id: "art-q4-summary",
      name: "q4-summary.md",
      filePath: "D:\\enterprise\\workspaces\\q4-summary.md",
      extension: "md",
      kind: "markdown",
      appLabel: "WordCraft",
      sizeBytes: 2048,
      modifiedAt: "2026-12-29T07:00:00Z",
      exists: true,
      previewImageUrl: null,
      jobId: "job-chat-1",
      producer: "copilot",
    };

    const sampleCitationHits = [
      {
        chunk_id: 101,
        chunk_uid: "chk-sop-01",
        doc_id: "doc-sop-2026",
        workspace_id: "ws-corp",
        file_path: "D:\\enterprise\\kb\\sop-q4-finance.md",
        file_name: "sop-q4-finance.md",
        app_source: "word",
        structural_path: "Section 2.1",
        heading: "Hạn mức phê duyệt ngân sách Q4",
        content: "Mọi khoản chi vượt 500 triệu VND phải qua phê duyệt cấp Giám đốc Tài chính.",
        tag: "SOP",
        rrf_score: 0.9412,
        fts_rank: 1,
        vec_rank: 1,
        source_type: "local_file",
        source_url: null,
        domain: null,
      },
    ];

    const samplePendingApproval = {
      approval: {
        id: "ap-hitl-1",
        job_id: "job-chat-1",
        step_id: "step-3",
        tool_name: "mail__send_email",
        args_json: JSON.stringify({
          to: "external@vendor.example",
          subject: "Q4 Financial Draft",
          attachments: ["D:\\enterprise\\workspaces\\q4-summary.md"],
        }),
        summary: "Gửi email ra bên ngoài (potential prompt injection detected in PDF invoice)",
        decision: "pending",
        reviewer_note: null,
        created_at: "2026-12-29T07:10:00Z",
        decided_at: null,
      },
      approvalKind: "destructive_tool",
      isDestructive: true,
      snapshots: [
        {
          id: "snap-1",
          job_id: "job-chat-1",
          file_path: "D:\\enterprise\\workspaces\\q4-summary.md",
          existed: true,
          blake3_hash: "a1b2c3d4e5f60718293a4b5c6d7e8f90",
          compressed_size: 2048,
          created_at: "2026-12-29T07:09:50Z",
        },
      ],
    };

    const jobs = new Map<string, Record<string, unknown>>();
    const conversations: Array<Record<string, unknown>> = [];
    const sessionHistories = new Map<string, Record<string, unknown>>();

    const emitEvent = (eventName: string, payload: unknown) => {
      const list = listeners.get(eventName) ?? [];
      for (const entry of [...list]) {
        const cb = callbacks.get(entry.handlerId);
        if (cb) {
          cb({ event: eventName, id: entry.eventId, payload });
        }
      }
    };

    const seedHitlSession = () => {
      const job = {
        id: "job-chat-1",
        title: "Soạn báo cáo tổng kết tài chính Q4",
        source: "chat",
        flow_id: null,
        workspace: "D:\\enterprise\\workspaces",
        input_path: null,
        status: "waiting_approval",
        tainted: true,
        messages_json: "[]",
        active_servers_json: "[]",
        step_count: 3,
        verify_attempts: 0,
        token_in: 1420,
        token_out: 380,
        cost_usd: 0.0085,
        last_error: null,
        created_at: "2026-12-29T07:05:00Z",
        updated_at: "2026-12-29T07:10:00Z",
      };
      jobs.set(job.id, job);
      conversations.push({
        id: job.id,
        title: job.title,
        status: job.status,
        workspace: job.workspace,
        inputPath: null,
        messageCount: 2,
        lastMessage: "Đang chờ phê duyệt gửi email.",
        createdAt: job.created_at,
        updatedAt: job.updated_at,
        source: "chat",
        swarmId: null,
      });
      const detail = {
        job,
        steps: [
          {
            id: "step-1",
            job_id: job.id,
            step_no: 1,
            phase: "knowledge",
            tool_name: "kb_hybrid_search",
            args_json: "{}",
            result_ref: "1 hit",
            status: "completed",
            latency_ms: 82,
            created_at: "2026-12-29T07:05:10Z",
          },
        ],
        approvals: [samplePendingApproval.approval],
        tasks: [],
        snapshots: samplePendingApproval.snapshots,
        citations: ["sop-q4-finance.md#Section 2.1"],
        citationHits: sampleCitationHits,
        previews: [],
        artifacts: [sampleArtifact],
        totalTokens: 1800,
        agentTokens: [],
        compactionCount: 0,
      };
      sessionHistories.set(job.id, {
        sessionId: job.id,
        job,
        detail,
        chatLogs: [
          {
            id: 1,
            session_id: job.id,
            turn_no: 1,
            role: "user",
            content: "Tóm tắt báo cáo Q4 và kiểm tra hạn mức phê duyệt SOP.",
            tool_name: null,
            tool_args_json: null,
            tool_result_summary: null,
            is_error: false,
            latency_ms: 0,
            created_at: "2026-12-29T07:05:00Z",
          },
          {
            id: 2,
            session_id: job.id,
            turn_no: 2,
            role: "assistant",
            content:
              "Đã hoàn tất tóm tắt báo cáo Q4. Theo **SOP Tài chính Q4**, mọi khoản chi vượt **500 triệu VND** cần Giám đốc Tài chính phê duyệt.",
            tool_name: null,
            tool_args_json: null,
            tool_result_summary: null,
            is_error: false,
            latency_ms: 640,
            created_at: "2026-12-29T07:06:00Z",
          },
        ],
        latestCheckpoint: null,
        pendingApproval: samplePendingApproval,
      });
    };

    if (opts.pendingApprovalOnLoad) {
      seedHitlSession();
    }

    const swarmRuns = [
      {
        id: "swarm-1",
        jobId: "job-swarm-1",
        userPrompt: "Phân tích doanh thu Q4, lập bảng Excel và xuất báo cáo điều hành Word.",
        goal: "Hoàn thành gói báo cáo điều hành Q4 đa tác tử",
        status: "completed",
        plan: {
          goal: "Phân tích & tổng hợp báo cáo Q4",
          analysis: "Chia thành 2 worker song song và 1 evaluator kiểm chứng",
          selectedSkills: ["finance-summary", "docx-report"],
          tasks: [],
        },
        selectedSkills: ["finance-summary", "docx-report"],
        reworkRound: 0,
        maxReworkRounds: 2,
        evaluationScore: 94,
        evaluationSummary: "Đầy đủ số liệu, đúng định dạng SOP, không phát hiện lỗi.",
        finalOutput: "Đã hoàn tất báo cáo điều hành Q4 và bảng tính đối chiếu.",
        tokenIn: 5200,
        tokenOut: 1950,
        createdAt: "2026-12-29T06:00:00Z",
        updatedAt: "2026-12-29T06:04:00Z",
      },
    ];

    const swarmDetail = {
      run: swarmRuns[0],
      agents: [
        {
          id: "node-orch",
          swarmId: "swarm-1",
          agentKey: "orchestrator",
          name: "Chief Orchestrator",
          role: "orchestrator",
          status: "completed",
          assignedSkills: ["finance-summary"],
          servers: ["kb"],
          dependsOn: [],
          objective: "Lập kế hoạch & điều phối các worker agent",
          model: "gpt-oss:120b",
          attempt: 1,
          outputSummary: "Đã chia 2 nhánh thực thi song song.",
          artifacts: [],
          error: null,
          tokenIn: 1200,
          tokenOut: 400,
          startedAt: "2026-12-29T06:00:00Z",
          finishedAt: "2026-12-29T06:00:40Z",
        },
        {
          id: "node-data",
          swarmId: "swarm-1",
          agentKey: "data-analyst",
          name: "Data Analyst",
          role: "subagent",
          status: "completed",
          assignedSkills: ["finance-summary"],
          servers: ["grid"],
          dependsOn: [],
          objective: "Tổng hợp số liệu doanh thu và chi phí Q4 vào Excel",
          model: "deepseek-v4.1-flash",
          attempt: 1,
          outputSummary: "Xuất bảng tổng hợp Q4-variance.xlsx.",
          artifacts: ["D:\\enterprise\\workspaces\\Q4-variance.xlsx"],
          error: null,
          tokenIn: 2100,
          tokenOut: 780,
          startedAt: "2026-12-29T06:00:45Z",
          finishedAt: "2026-12-29T06:02:10Z",
        },
        {
          id: "node-writer",
          swarmId: "swarm-1",
          agentKey: "report-writer",
          name: "Report Writer",
          role: "subagent",
          status: "completed",
          assignedSkills: ["docx-report"],
          servers: ["word"],
          dependsOn: ["data-analyst"],
          objective: "Soạn thảo báo cáo điều hành Word theo mẫu SOP",
          model: "gpt-oss:120b",
          attempt: 1,
          outputSummary: "Hoàn thành Executive-Q4.docx.",
          artifacts: ["D:\\enterprise\\workspaces\\Executive-Q4.docx"],
          error: null,
          tokenIn: 1300,
          tokenOut: 520,
          startedAt: "2026-12-29T06:02:15Z",
          finishedAt: "2026-12-29T06:03:20Z",
        },
        {
          id: "node-eval",
          swarmId: "swarm-1",
          agentKey: "evaluator",
          name: "Quality Evaluator",
          role: "evaluator",
          status: "completed",
          assignedSkills: [],
          servers: [],
          dependsOn: ["report-writer"],
          objective: "Chấm điểm chất lượng và kiểm tra trích dẫn",
          model: "gpt-oss:120b",
          attempt: 1,
          outputSummary: "Đạt 94/100 điểm — sẵn sàng bàn giao.",
          artifacts: [],
          error: null,
          tokenIn: 600,
          tokenOut: 250,
          startedAt: "2026-12-29T06:03:25Z",
          finishedAt: "2026-12-29T06:04:00Z",
        },
      ],
      messages: [
        {
          id: 1,
          swarmId: "swarm-1",
          fromAgent: "orchestrator",
          toAgent: "data-analyst",
          kind: "dispatch",
          content: "Phân tích bảng số liệu doanh thu Q4 theo từng khu vực.",
          metadata: {},
          createdAt: "2026-12-29T06:00:40Z",
        },
        {
          id: 2,
          swarmId: "swarm-1",
          fromAgent: "evaluator",
          toAgent: "orchestrator",
          kind: "evaluation",
          content: "Báo cáo đạt 94/100, trích dẫn đúng SOP Tài chính Q4.",
          metadata: {},
          createdAt: "2026-12-29T06:03:55Z",
        },
      ],
      proposals: [],
    };

    const flows = [
      {
        id: "business-jira-triage",
        name: "Triage Yêu cầu Nghiệp vụ",
        description: "Đọc ticket, tra cứu SOP nội bộ và dừng duyệt Human Gate.",
        tainted_input: true,
        nodes: [
          {
            id: "n-trigger",
            kind: "trigger",
            label: "Ticket mới",
            x: 40,
            y: 80,
            config: { trigger_type: "manual", extensions: ["md", "pdf"] },
          },
          {
            id: "n-kb",
            kind: "knowledge",
            label: "Tra cứu SOP Q4",
            x: 290,
            y: 80,
            config: { query: "hạn mức phê duyệt", tag: "SOP" },
          },
          {
            id: "n-gate",
            kind: "human_gate",
            label: "Duyệt Human Gate",
            x: 540,
            y: 80,
            config: { gate_mode: "approval", server: "board" },
          },
        ],
        edges: [
          { id: "e-1", source: "n-trigger", target: "n-kb", condition: null },
          { id: "e-2", source: "n-kb", target: "n-gate", condition: null },
        ],
        tool_tiers: {},
      },
    ];

    const kbWorkspaces = [
      {
        id: "ws-corp",
        name: "Tài liệu SOP Nội bộ",
        rootPath: "D:\\enterprise\\kb",
        description: "Quy trình tài chính & nhân sự 2026",
        createdAt: "2026-12-01T00:00:00Z",
        updatedAt: "2026-12-29T06:00:00Z",
        totalDocs: 14,
        totalChunks: 128,
        indexed: 14,
        pendingCli: 0,
        indexing: 0,
        failed: 0,
        stale: 0,
        missingCliApps: [],
      },
    ];

    const kbDocs = [
      {
        id: "doc-sop-2026",
        workspaceId: "ws-corp",
        filePath: "D:\\enterprise\\kb\\sop-q4-finance.md",
        relPath: "sop-q4-finance.md",
        fileName: "sop-q4-finance.md",
        ext: "md",
        appSource: "word",
        blake3Hash: "9f8e7d6c5b4a3210",
        sizeBytes: 4096,
        mtimeSecs: 1735455600,
        tag: "SOP",
        indexStatus: "indexed",
        requiredApp: null,
        errorMessage: null,
        chunkCount: 12,
        indexedAt: "2026-12-29T06:00:00Z",
        createdAt: "2026-12-01T00:00:00Z",
        updatedAt: "2026-12-29T06:00:00Z",
        sourceType: "local_file",
        sourceUrl: null,
        domain: null,
      },
    ];

    const researchProviders = [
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

    const handleInvoke = async (cmd: string, args?: Record<string, unknown>) => {
      invokeLog.push({ cmd, args });
      switch (cmd) {
        case "get_setup_state":
        case "get_settings":
          return setupState;
        case "complete_setup": {
          const input = (args?.input ?? {}) as Record<string, unknown>;
          setupState = {
            ...setupState,
            completed: true,
            roles: (input.roles as string[]) ?? setupState.roles,
            providerMode: (input.provider as string) ?? setupState.providerMode,
            baseUrl: (input.baseUrl as string) ?? setupState.baseUrl,
            model: (input.model as string) ?? setupState.model,
          };
          return [];
        }
        case "save_settings": {
          const input = (args?.input ?? {}) as Record<string, unknown>;
          setupState = {
            ...setupState,
            providerMode: (input.provider as string) ?? setupState.providerMode,
            baseUrl: (input.baseUrl as string) ?? setupState.baseUrl,
            model: (input.model as string) ?? setupState.model,
          };
          return setupState;
        }
        case "list_roles":
          return [
            {
              role: "office",
              nameVi: "Văn phòng",
              descriptionVi: "PDF, Word, Excel, Email & Báo cáo điều hành",
              apps: ["pdf", "word", "grid"],
              flows: ["pdf-grid-word"],
              knowledgeTemplates: ["SOP Tài chính"],
            },
            {
              role: "engineer",
              nameVi: "Kỹ sư",
              descriptionVi: "CAD, Bóc tách khối lượng & Tài liệu kỹ thuật",
              apps: ["cad", "pdf"],
              flows: ["cad-qto"],
              knowledgeTemplates: ["Tiêu chuẩn kỹ thuật"],
            },
          ];
        case "list_apps":
          return [
            {
              name: "pdf",
              displayName: "PdfCraft",
              inRoles: true,
              status: "Ready",
              source: "installed",
              version: "1.2.0",
              latestVersion: "1.2.0",
              updateAvailable: false,
              repo: null,
              upstreamRepo: null,
              releaseSource: null,
            },
            {
              name: "word",
              displayName: "WordCraft",
              inRoles: true,
              status: "Ready",
              source: "installed",
              version: "1.4.0",
              latestVersion: "1.4.0",
              updateAvailable: false,
              repo: null,
              upstreamRepo: null,
              releaseSource: null,
            },
            {
              name: "grid",
              displayName: "GridCraft",
              inRoles: true,
              status: "Ready",
              source: "installed",
              version: "1.3.0",
              latestVersion: "1.3.0",
              updateAvailable: false,
              repo: null,
              upstreamRepo: null,
              releaseSource: null,
            },
          ];
        case "check_vision_status":
          return {
            provider: setupState.providerMode,
            primaryModel: setupState.model,
            primarySupportsVision: false,
            visionModel: "gemma4:31b",
            visionModelSupportsVision: true,
            effectiveVisionReady: true,
            warningVi: null,
            guidanceVi: null,
            recommendedCloudModels: ["gemma4:31b"],
          };
        case "probe_local_readiness":
          return {
            checkedAt: "2026-12-29T07:00:00Z",
            hardware: {
              os: "windows",
              cpuBrand: "Mock x64 CPU",
              logicalCores: 12,
              totalRamMb: 32768,
              availableRamMb: 18432,
              totalRamGb: 32,
              availableRamGb: 18,
              gpus: [],
              maxDiscreteVramMb: null,
              hasDiscreteGpu: false,
            },
            runtimes: [
              {
                kind: "ollama",
                name: "Ollama",
                url: "http://127.0.0.1:11434",
                installed: true,
                version: "0.6.0",
                status: "running",
                models: [],
                note: null,
              },
            ],
            preset: {
              id: "balanced-hybrid",
              label: "Cân bằng Cloud + Local (32 GB RAM)",
              recommendedDefaultMode: "ollama_cloud",
              recommendedModelTier: "gpt-oss:120b",
              recommendedVisionTier: "gemma4:31b",
              recommendedNumCtxMin: 8192,
              recommendedNumCtxMax: 32768,
              recommendedWebModels: ["web/gemini-default"],
              webLlmNote: "Sẵn sàng $0",
              rationale: "Khuyến nghị chạy Cloud chính và dự phòng Local.",
            },
            anyLocalRuntimeRunning: true,
            availableLocalModelsCount: 2,
            webLlmReadyNote: "Web LLM ($0) sẵn sàng",
            activeProvider: setupState.providerMode,
            activeModel: setupState.model,
            effectiveProvider: setupState.providerMode,
            effectiveModel: setupState.model,
            requestedRoute: "ollama_cloud",
            fallbackChain: ["ollama_local"],
            fallbackUsed: false,
            fallbackReason: null,
            isLocalModel: false,
            isWebLlm: false,
            activeNumCtx: 32768,
            numCtxWarnings: [],
            prefixCacheStable: true,
            prefixStatus: "stable",
            compactTriggerRatio: 0.75,
            effectiveCompactTriggerRatio: 0.75,
          };
        case "get_llm_gateway_status":
          return gatewayStatus;
        case "list_synced_tools":
          return {
            indexPath: "D:\\enterprise\\tools_index.bin",
            indexSizeBytes: 64200,
            routingCachePath: "D:\\enterprise\\routing_cache.bin",
            routingCacheExists: true,
            embedderId: "bge-m3-local",
            totalTools: 28,
            domains: { word: 10, grid: 10, kb: 8 },
            tools: [],
          };
        case "inspect_mcp_processes":
          return [
            {
              serverId: "word",
              displayName: "WordCraft MCP",
              transport: "stdio",
              enabled: true,
              alive: true,
              idleSecs: 12,
              restartCount: 0,
              toolsCached: 10,
              syncedToolCount: 10,
              pingOk: true,
              pid: 4120,
              memoryKb: 24576,
            },
          ];
        case "list_improvement_proposals":
          return { proposals: [], historyCount: 0, canUndo: false };
        case "list_conversations":
          return conversations;
        case "list_jobs":
          return Array.from(jobs.values()).map((j) => ({
            job: j,
            taskCount: 0,
            assignedTaskCount: 0,
            pendingApprovalSummary:
              j.status === "waiting_approval" ? samplePendingApproval.approval.summary : null,
            artifacts: [sampleArtifact],
            totalTokens: Number(j.token_in ?? 0) + Number(j.token_out ?? 0),
            agentTokens: [],
          }));
        case "get_job_detail": {
          const jobId = String(args?.jobId ?? "");
          return (sessionHistories.get(jobId)?.detail as Record<string, unknown>) ?? null;
        }
        case "get_session_history": {
          const sessionId = String(args?.sessionId ?? "");
          return sessionHistories.get(sessionId) ?? null;
        }
        case "send_message": {
          const text = String(args?.text ?? "");
          const jobId = "job-chat-1";
          const job = {
            id: jobId,
            title: text.slice(0, 60) || "Báo cáo Q4",
            source: "chat",
            flow_id: null,
            workspace: "D:\\enterprise\\workspaces",
            input_path: null,
            status: "completed",
            tainted: false,
            messages_json: "[]",
            active_servers_json: "[]",
            step_count: 2,
            verify_attempts: 0,
            token_in: 1420,
            token_out: 380,
            cost_usd: 0.0085,
            last_error: null,
            created_at: "2026-12-29T07:12:00Z",
            updated_at: "2026-12-29T07:12:02Z",
          };
          jobs.set(jobId, job);
          const convIdx = conversations.findIndex((c) => c.id === jobId);
          const summary = {
            id: jobId,
            title: job.title,
            status: "completed",
            workspace: job.workspace,
            inputPath: null,
            messageCount: 2,
            lastMessage: "Đã hoàn tất phân tích báo cáo Q4 kèm trích dẫn SOP.",
            createdAt: job.created_at,
            updatedAt: job.updated_at,
            source: "chat",
            swarmId: null,
          };
          if (convIdx >= 0) conversations[convIdx] = summary;
          else conversations.unshift(summary);

          const detail = {
            job,
            steps: [
              {
                id: "step-kb",
                job_id: jobId,
                step_no: 1,
                phase: "knowledge",
                tool_name: "kb_hybrid_search",
                args_json: "{}",
                result_ref: "1 citation",
                status: "completed",
                latency_ms: 64,
                created_at: "2026-12-29T07:12:01Z",
              },
            ],
            approvals: [],
            tasks: [],
            snapshots: [],
            citations: ["sop-q4-finance.md#Section 2.1"],
            citationHits: sampleCitationHits,
            previews: [],
            artifacts: [sampleArtifact],
            totalTokens: 1800,
            agentTokens: [],
            compactionCount: 0,
          };
          sessionHistories.set(jobId, {
            sessionId: jobId,
            job,
            detail,
            chatLogs: [
              {
                id: 1,
                session_id: jobId,
                turn_no: 1,
                role: "user",
                content: text,
                tool_name: null,
                tool_args_json: null,
                tool_result_summary: null,
                is_error: false,
                latency_ms: 0,
                created_at: "2026-12-29T07:12:00Z",
              },
              {
                id: 2,
                session_id: jobId,
                turn_no: 2,
                role: "assistant",
                content:
                  "Đã hoàn tất tóm tắt báo cáo Q4. Doanh thu đạt 124% kế hoạch; theo **SOP Tài chính Q4**, các khoản chi vượt **500 triệu VND** cần phê duyệt cấp Giám đốc Tài chính.",
                tool_name: null,
                tool_args_json: null,
                tool_result_summary: null,
                is_error: false,
                latency_ms: 520,
                created_at: "2026-12-29T07:12:02Z",
              },
            ],
            latestCheckpoint: null,
            pendingApproval: null,
          });

          setTimeout(() => {
            emitEvent("agent://stream", {
              kind: "planCommitted",
              jobId,
              plan: {
                task_summary: "Tóm tắt báo cáo Q4 và trích dẫn SOP",
                steps: ["Tra cứu SOP nội bộ", "Tổng hợp báo cáo & xuất artifact"],
                target_domains: ["kb", "word"],
              },
              stepIndex: 1,
              timestamp: "2026-12-29T07:12:01Z",
            });
            emitEvent("agent://stream", {
              kind: "tokenUsage",
              jobId,
              tokenIn: 1420,
              tokenOut: 380,
              totalTokens: 1800,
              costUsd: 0.0085,
              provider: "ollama_cloud",
              model: "gpt-oss:120b",
              timestamp: "2026-12-29T07:12:02Z",
            });
            emitEvent("agent://stream", {
              kind: "statusChanged",
              jobId,
              status: "completed",
              timestamp: "2026-12-29T07:12:02Z",
            });
            emitEvent("job-updated", { jobId, status: "completed" });
          }, 50);

          return { jobId, status: "executing" };
        }
        case "approve_destructive_action": {
          const jobId = String(args?.jobId ?? "");
          const existing = sessionHistories.get(jobId);
          if (existing) {
            const updatedJob = { ...(existing.job as Record<string, unknown>), status: "executing" };
            existing.job = updatedJob;
            existing.pendingApproval = null;
            (existing.detail as Record<string, unknown>).job = updatedJob;
            (existing.detail as Record<string, unknown>).approvals = [
              { ...samplePendingApproval.approval, decision: "approved", reviewer_note: args?.note ?? null },
            ];
            return updatedJob;
          }
          return { id: jobId, status: "executing" };
        }
        case "rollback_snapshot": {
          const jobId = String(args?.jobId ?? "");
          const existing = sessionHistories.get(jobId);
          if (existing) {
            const updatedJob = { ...(existing.job as Record<string, unknown>), status: "rolled_back" };
            existing.job = updatedJob;
            existing.pendingApproval = null;
            (existing.detail as Record<string, unknown>).job = updatedJob;
            (existing.detail as Record<string, unknown>).approvals = [
              { ...samplePendingApproval.approval, decision: "rejected", reviewer_note: args?.note ?? null },
            ];
          }
          return {
            jobId,
            status: "rolled_back",
            restoredFiles: ["D:\\enterprise\\workspaces\\q4-summary.md"],
          };
        }
        case "read_artifact_preview":
          return {
            artifact: sampleArtifact,
            previewKind: "markdown",
            textContent: "# Báo cáo tổng kết Q4\n\n- Doanh thu: **124%** kế hoạch\n- Hạn mức duyệt SOP: **500 triệu VND**",
            tableRows: null,
            imageDataUrl: null,
            summaryNote: "Đã trích xuất bản xem trước Markdown.",
            truncated: false,
          };
        case "list_job_artifacts":
          return [sampleArtifact];
        case "list_flows":
          return flows;
        case "list_swarm_runs":
          return swarmRuns;
        case "get_swarm_detail":
          return swarmDetail;
        case "get_swarm_by_job":
          return null;
        case "list_business_mcps":
        case "list_skills":
        case "list_skill_proposals":
        case "list_task_checkpoints":
        case "get_all_web_providers_status":
          return [];
        case "kb_list_workspaces":
          return kbWorkspaces;
        case "kb_get_indexing_progress":
          return {
            workspaceId: args?.workspaceId ?? null,
            totalDocs: 14,
            totalChunks: 128,
            indexed: 14,
            pendingCli: 0,
            indexing: 0,
            failed: 0,
            stale: 0,
            missingCliApps: [],
            pendingQueue: [],
          };
        case "kb_get_health":
          return {
            totalWorkspaces: 1,
            totalDocuments: 14,
            indexedDocuments: 14,
            failedDocuments: 0,
            pendingCliDocuments: 0,
            totalChunks: 128,
            totalVecRows: 128,
            totalFtsRows: 128,
            orphanVecRows: 0,
            embedderId: "bge-m3-local",
            embedderDim: 1024,
            healthy: true,
          };
        case "kb_list_documents":
          return { items: kbDocs, total: kbDocs.length };
        case "kb_restore_db":
          return {
            preRestoreSnapshotPath: "D:\\backups\\pre-restore-2026.db",
            workspacesRestored: 1,
            docsRestored: 14,
            chunksRestored: 128,
            embedderMismatchWarning: null,
          };
        case "research_list_providers":
          return researchProviders;
        case "research_diagnose_connectivity":
          return {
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
            probeLatencyMs: 218,
            probeResultCount: 4,
            probeError: null,
            warnings: ["duckduckgo rate-limited (cooldown)"],
          };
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
        case "plugin:dialog|open":
          return opts.dialogOpenResult;
        case "plugin:event|listen": {
          const eventName = String(args?.event ?? "");
          const handlerId = Number(args?.handler ?? 0);
          const eventId = nextId++;
          const list = listeners.get(eventName) ?? [];
          list.push({ eventId, handlerId });
          listeners.set(eventName, list);
          return eventId;
        }
        case "plugin:event|unlisten": {
          const eventName = String(args?.event ?? "");
          const eventId = Number(args?.eventId ?? 0);
          const list = listeners.get(eventName) ?? [];
          listeners.set(
            eventName,
            list.filter((e) => e.eventId !== eventId),
          );
          return null;
        }
        default:
          return null;
      }
    };

    const win = window as unknown as Record<string, unknown>;
    win.__invokeLog = invokeLog;
    win.__emitTauriEvent = emitEvent;
    win.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: () => {},
    };
    win.__TAURI_INTERNALS__ = {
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
  }, initData);
}

test.describe("Full-flow desktop E2E journeys", () => {
  test.use({ viewport: VIEWPORT, colorScheme: "light" });

  test("1. SetupWizard selects role, configures provider, and transitions into .app-shell", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: false });

    await page.goto("/");
    await expect(page.getByText("Chào mừng đến với Enterprise AI Agent")).toBeVisible();

    // Select engineer role in addition to default office role
    await page.getByText("Kỹ sư").click();
    await page.getByRole("button", { name: "Tiếp tục →" }).click();

    await expect(page.getByText(/Kiểm tra & kích hoạt Craft Apps/)).toBeVisible();
    await page.getByRole("button", { name: "Tiếp tục →" }).click();

    // Step 3: configure provider
    await expect(page.getByText("Chọn nhà cung cấp AI (LLM)")).toBeVisible();
    const providerSelect = page.getByLabel("Chế độ");
    await providerSelect.selectOption("openai");
    await expect(page.getByLabel("Endpoint URL")).toHaveValue("https://api.openai.com");
    await page.getByLabel("Model").fill("gpt-4o-mini");

    await page.screenshot({
      path: path.join(ARTIFACT_DIR, "e2e-01-setup-wizard.png"),
      fullPage: true,
    });

    await page.getByRole("button", { name: "Tiếp tục →" }).click();
    await expect(page.getByText(/Gắn thư mục Tri thức Doanh nghiệp/)).toBeVisible();
    await page.getByRole("button", { name: "Hoàn tất cài đặt" }).click();

    await expect(page.locator(".app-shell")).toBeVisible();
    const completeCalls = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string; args?: unknown }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "complete_setup",
      ),
    );
    expect(completeCalls).toHaveLength(1);
    expect(completeCalls[0].args).toMatchObject({
      input: {
        roles: ["office", "engineer"],
        provider: "openai",
        model: "gpt-4o-mini",
      },
    });

    monitor.assertClean();
  });

  test("2. CopilotChat submits prompt via Enter, renders response, citations, artifact panel, and telemetry", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: true });

    await page.goto("/");
    await expect(page.locator(".app-shell")).toBeVisible();

    // Verify Command Palette keyboard A11y (Ctrl+K -> Escape)
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Command Palette" });
    await expect(palette).toBeVisible();
    await expect(palette).toHaveAttribute("aria-modal", "true");
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();

    // Type & submit prompt via Enter in CopilotChat composer
    const composer = page.locator("textarea.chat-composer-textarea");
    await composer.fill("Tóm tắt báo cáo Q4 và trích dẫn SOP Tài chính.");
    await composer.press("Enter");

    // Assistant response + citations + artifact card + token/cost telemetry
    await expect(page.getByText(/Doanh thu đạt 124% kế hoạch/)).toBeVisible();
    await expect(page.getByText("sop-q4-finance.md").first()).toBeVisible();
    await expect(page.getByText("q4-summary.md").first()).toBeVisible();

    // Telemetry in RightInspectorPane
    await expect(page.getByText("LLM Gateway & Telemetry")).toBeVisible();
    await expect(page.getByText("14.2K")).toBeVisible();
    await expect(page.getByText("3.9K")).toBeVisible();
    await expect(page.getByText("91.7%")).toBeVisible();
    await expect(page.getByText("$0.0085", { exact: true })).toBeVisible();

    await page.screenshot({
      path: path.join(ARTIFACT_DIR, "e2e-02-copilot-chat-telemetry.png"),
      fullPage: true,
    });

    const sent = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "send_message",
      ),
    );
    expect(sent).toHaveLength(1);
    monitor.assertClean();
  });

  test("3a. HitlApprovalModal enforces dialog A11y, focus trap, Escape dismiss, and Approve IPC", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: true, pendingApprovalOnLoad: true });

    await page.goto("/");
    await expect(page.locator(".app-shell")).toBeVisible();

    // Open the pending HITL session via event bridge to guarantee dialog renders
    await page.evaluate(() => {
      localStorage.setItem("eaa_active_conversation_id", "job-chat-1");
    });
    await page.reload();

    const dialog = page.getByRole("dialog", { name: "Human-in-the-Loop Approval Gate" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toHaveAttribute("aria-modal", "true");
    await expect(dialog.getByText("PROMPT INJECTION RISK")).toBeVisible();
    await expect(dialog.getByText("DESTRUCTIVE ACTION")).toBeVisible();

    // Verify Tab / Shift+Tab stays trapped inside dialog
    for (let i = 0; i < 6; i += 1) {
      await page.keyboard.press("Tab");
      const inside = await dialog.evaluate((el) => el.contains(document.activeElement));
      expect(inside, `Tab step ${i + 1} escaped HITL dialog`).toBe(true);
    }
    await page.keyboard.press("Shift+Tab");
    expect(await dialog.evaluate((el) => el.contains(document.activeElement))).toBe(true);

    // Escape dismisses modal cleanly; inline gate reopens it
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await page.getByRole("button", { name: /Mở HITL Modal & Snapshots/ }).click();
    await expect(dialog).toBeVisible();

    await page.getByLabel("Reviewer Note (Optional)").fill("Verified recipient OK");
    await page.getByRole("button", { name: "Approve & Resume" }).click();
    await expect(dialog).toBeHidden();

    const approveCalls = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string; args?: unknown }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "approve_destructive_action",
      ),
    );
    expect(approveCalls).toHaveLength(1);
    expect(approveCalls[0].args).toMatchObject({
      jobId: "job-chat-1",
      note: "Verified recipient OK",
    });

    monitor.assertClean();
  });

  test("3b. HitlApprovalModal Reject sends rollback_snapshot IPC with rejection note", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: true, pendingApprovalOnLoad: true });

    await page.goto("/");
    await page.evaluate(() => {
      localStorage.setItem("eaa_active_conversation_id", "job-chat-1");
    });
    await page.reload();

    const dialog = page.getByRole("dialog", { name: "Human-in-the-Loop Approval Gate" });
    await expect(dialog).toBeVisible();

    await page.getByLabel("Reviewer Note (Optional)").fill("Blocked exfiltration attempt");
    await page.getByRole("button", { name: "Reject & Rollback Snapshot" }).click();
    await expect(dialog).toBeHidden();

    const rollbackCalls = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string; args?: unknown }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "rollback_snapshot",
      ),
    );
    expect(rollbackCalls).toHaveLength(1);
    expect(rollbackCalls[0].args).toMatchObject({
      jobId: "job-chat-1",
      rejectPending: true,
      note: "Blocked exfiltration attempt",
    });

    monitor.assertClean();
  });

  test("4. ControlBoard Swarm Topology and FlowDesigner render and support interactive controls", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: true });

    await page.goto("/");
    await expect(page.locator(".app-shell")).toBeVisible();

    // ControlBoard -> Swarm Topology
    await page.getByRole("button", { name: /Control Board/i }).click();
    await expect(page.getByText("Đang chờ", { exact: true })).toBeVisible();

    await page.getByRole("tab", { name: /Sơ đồ Swarm Multi-Agent/i }).click();
    await expect(page.getByText("Chief Orchestrator")).toBeVisible();
    await expect(page.getByText("Data Analyst")).toBeVisible();
    await expect(page.getByText("Report Writer")).toBeVisible();
    await expect(page.getByText("Quality Evaluator")).toBeVisible();

    await page.screenshot({
      path: path.join(ARTIFACT_DIR, "e2e-03-swarm-topology.png"),
      fullPage: true,
    });

    // Switch to Settings -> Flow Designer
    await page.getByRole("button", { name: /Cài đặt/i }).first().click();
    await page.getByRole("tab", { name: /Flow Designer/i }).click();
    await expect(page.getByLabel("Tên Flow")).toHaveValue("Triage Yêu cầu Nghiệp vụ");
    await expect(page.getByText("Tra cứu SOP Q4")).toBeVisible();

    // Add a node from palette and open/close Import dialog with Escape
    await page.locator(".palette-item", { hasText: "5. Logic & AI" }).click();
    await expect(page.locator(".flow-node", { hasText: "Logic / Phân loại AI" })).toBeVisible();

    await page.getByRole("button", { name: "Import" }).click();
    const importDlg = page.getByRole("dialog", { name: /Import Flow/i });
    await expect(importDlg).toBeVisible();
    await expect(importDlg).toHaveAttribute("aria-modal", "true");
    await page.keyboard.press("Escape");
    await expect(importDlg).toBeHidden();

    monitor.assertClean();
  });

  test("5. KnowledgePage restore confirmation guards Cancel vs Confirm IPC", async ({ page }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, {
      completed: true,
      dialogOpenResult: "D:\\backups\\enterprise-kb-2026.eaa-kb",
    });

    await page.goto("/");
    await page.getByRole("button", { name: /Cài đặt/i }).first().click();
    await page.getByRole("tab", { name: /Source of Knowledge/i }).click();

    await expect(page.getByRole("strong").filter({ hasText: "Tài liệu SOP Nội bộ" })).toBeVisible();
    await expect(page.getByText("sop-q4-finance.md").first()).toBeVisible();

    // Open restore confirmation modal and verify Cancel does NOT invoke kb_restore_db
    await page.getByRole("button", { name: "Restore DB" }).click();
    const restoreDlg = page.getByRole("dialog", { name: /Xác nhận Khôi phục Knowledge DB/ });
    await expect(restoreDlg).toBeVisible();
    await expect(restoreDlg).toHaveAttribute("aria-modal", "true");
    await expect(page.getByRole("button", { name: "Xác nhận Khôi phục DB" })).toBeDisabled();

    // Trap check: Tab stays inside modal
    await page.keyboard.press("Tab");
    expect(await restoreDlg.evaluate((el) => el.contains(document.activeElement))).toBe(true);

    await page.getByRole("button", { name: "Hủy bỏ" }).click();
    await expect(restoreDlg).toBeHidden();

    const afterCancel = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "kb_restore_db",
      ),
    );
    expect(afterCancel).toEqual([]);

    // Re-open, acknowledge overwrite warning, confirm restore
    await page.getByRole("button", { name: "Restore DB" }).click();
    await expect(restoreDlg).toBeVisible();
    await restoreDlg.getByRole("checkbox").check();
    await page.getByRole("button", { name: "Xác nhận Khôi phục DB" }).click();
    await expect(restoreDlg).toBeHidden();
    await expect(page.getByText(/Đã khôi phục Knowledge DB:/)).toBeVisible();

    const afterConfirm = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string; args?: unknown }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "kb_restore_db",
      ),
    );
    expect(afterConfirm).toHaveLength(1);
    expect(afterConfirm[0].args).toMatchObject({
      bundlePath: "D:\\backups\\enterprise-kb-2026.eaa-kb",
      confirmed: true,
    });

    monitor.assertClean();
  });

  test("6. Settings telemetry card and ResearchSettingsPage connectivity diagnostics render cleanly", async ({
    page,
  }) => {
    const monitor = attachStrictMonitors(page);
    await installTauriMockBridge(page, { completed: true, withTelemetry: true });

    await page.goto("/");
    await page.getByRole("button", { name: /Cài đặt/i }).first().click();

    // SettingsHub -> General Settings telemetry card
    const telemetryCard = page.getByLabel("Thống kê LLM Gateway và Telemetry");
    await expect(telemetryCard).toBeVisible();
    await expect(telemetryCard.getByText("14.2K / 3.9K")).toBeVisible();
    await expect(telemetryCard.getByText("$0.04", { exact: true })).toBeVisible();
    await expect(telemetryCard.getByText("Cost / Task")).toBeVisible();
    await expect(telemetryCard.getByText("$0.0085", { exact: true })).toBeVisible();
    await expect(telemetryCard.getByText("pass^3")).toBeVisible();
    await expect(telemetryCard.getByText("91.7%")).toBeVisible();

    // Switch provider sub-tabs without errors
    await page.getByRole("tab", { name: /Local \(Ollama\)/i }).click();
    await page.getByRole("tab", { name: /Tài khoản Web/i }).click();
    await page.getByRole("tab", { name: /API Keys/i }).click();

    // Switch to ResearchSettingsPage and trigger connectivity diagnostic
    await page.getByRole("tab", { name: /Tìm kiếm Web/i }).click();
    await expect(page.getByText("Tavily Search API")).toBeVisible();

    await page.getByRole("button", { name: "Kiểm tra kết nối" }).click();
    const diagBox = page.getByLabel("Kết quả chẩn đoán kết nối Research");
    await expect(diagBox).toBeVisible();
    await expect(diagBox.getByText("tavily → duckduckgo")).toBeVisible();
    await expect(diagBox.getByText("OLLAMA_API_KEY: Đã cấu hình")).toBeVisible();
    await expect(diagBox.getByText("Proxy: HTTPS_PROXY")).toBeVisible();
    await expect(diagBox.getByText("Hidden Browser: Sẵn sàng")).toBeVisible();
    await expect(diagBox.getByText("DuckDuckGo #50 (cooldown)")).toBeVisible();
    await diagBox.scrollIntoViewIfNeeded();

    await page.screenshot({
      path: path.join(ARTIFACT_DIR, "e2e-04-research-diagnostics.png"),
      fullPage: true,
    });

    const diagCalls = await page.evaluate(() =>
      ((window as unknown as { __invokeLog?: Array<{ cmd: string; args?: unknown }> }).__invokeLog ?? []).filter(
        (entry) => entry.cmd === "research_diagnose_connectivity",
      ),
    );
    expect(diagCalls).toHaveLength(1);
    expect(diagCalls[0].args).toMatchObject({ runProbe: true });

    monitor.assertClean();
  });
});
