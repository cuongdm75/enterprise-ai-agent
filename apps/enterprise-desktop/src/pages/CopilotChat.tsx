import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  ArtifactDto,
  ChatMessageItem,
  ConversationSummaryDto,
  formatCostUsd,
  formatTokens,
  JobDetailDto,
  JobUpdatedEvent,
  SetupStateDto,
} from "../api";
import {
  badgeClassForKind,
  fallbackArtifactsFromSnapshots,
  openArtifactExternal,
} from "../utils/artifacts";
import ArtifactPreviewPanel from "../components/ArtifactPreviewPanel";

interface Props {
  activeConversationId: string | null;
  onSelectConversation: (id: string | null) => void;
  onOpenFlow?: (flowId: string) => void;
  onOpenSwarm?: (swarmId: string) => void;
  focusedArtifactPath?: string | null;
  onClearFocusedArtifact?: () => void;
}

const RUNNING_STATUSES = new Set(["queued", "planning", "executing", "verifying"]);

export default function CopilotChat({
  activeConversationId,
  onSelectConversation,
  onOpenFlow,
  onOpenSwarm,
  focusedArtifactPath,
  onClearFocusedArtifact,
}: Props) {
  const [conversations, setConversations] = useState<ConversationSummaryDto[]>([]);
  const [settings, setSettings] = useState<SetupStateDto | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [input, setInput] = useState("");
  const [attachedInputPath, setAttachedInputPath] = useState<string | null>(null);
  const [swarmMode, setSwarmMode] = useState(false);
  const [lastSwarmId, setLastSwarmId] = useState<string | null>(null);
  const [detail, setDetail] = useState<JobDetailDto | null>(null);
  const [sending, setSending] = useState(false);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameText, setRenameText] = useState("");
  const [infoMsg, setInfoMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [bubbleOpen, setBubbleOpen] = useState(false);
  const [selectedArtifactPath, setSelectedArtifactPath] = useState<string | null>(null);
  const [manuallyClosedSig, setManuallyClosedSig] = useState<string | null>(null);
  const [lastAutoOpenedSig, setLastAutoOpenedSig] = useState<string | null>(null);
  const [stepsExpanded, setStepsExpanded] = useState(false);
  const [gateNote, setGateNote] = useState("");
  const [gateBusy, setGateBusy] = useState(false);

  const messagesBoxRef = useRef<HTMLDivElement | null>(null);
  const messagesEndRef = useRef<HTMLDivElement | null>(null);
  const activeConvRef = useRef<string | null>(activeConversationId);
  const prevMsgCountRef = useRef<number>(0);

  useEffect(() => {
    activeConvRef.current = activeConversationId;
  }, [activeConversationId]);

  const loadConversations = useCallback(async () => {
    try {
      const [list, cfg] = await Promise.all([api.listConversations(), api.getSettings()]);
      setConversations(list);
      setSettings(cfg);
      const curId = activeConvRef.current;
      if (curId && !list.some((c) => c.id === curId)) {
        onSelectConversation(list[0]?.id ?? null);
      }
    } catch (e) {
      setError(String(e));
    }
  }, [onSelectConversation]);

  // Register job-updated listener once on mount; filter by active conversation
  useEffect(() => {
    loadConversations();
    const unlistenPromise = listen<JobUpdatedEvent>("job-updated", (ev) => {
      loadConversations();
      const curId = activeConvRef.current;
      if (curId && (!ev.payload?.jobId || ev.payload.jobId === curId)) {
        if (ev.payload?.status === "failed" && ev.payload?.error) {
          setError(`Lỗi thực thi: ${ev.payload.error}`);
        }
        api.getJobDetail(curId).then(setDetail).catch(() => {});
      }
    });
    return () => {
      unlistenPromise.then((u) => u());
    };
  }, [loadConversations]);

  const isRunning = Boolean(
    detail && detail.job.id === activeConversationId && RUNNING_STATUSES.has(detail.job.status),
  );

  // Fetch job detail when activeConversationId changes
  useEffect(() => {
    if (!activeConversationId) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    api
      .getJobDetail(activeConversationId)
      .then((d) => {
        if (!cancelled) {
          setDetail(d);
        }
      })
      .catch((e) => {
        if (!cancelled) {
          setError(String(e));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [activeConversationId]);

  // Poll every 900ms ONLY while the active job is actively running
  useEffect(() => {
    if (!activeConversationId || !isRunning) return;
    let cancelled = false;
    const timer = setInterval(() => {
      api
        .getJobDetail(activeConversationId)
        .then((d) => {
          if (!cancelled) setDetail(d);
        })
        .catch(() => {});
    }, 900);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [activeConversationId, isRunning]);

  // Only auto-scroll if user is already near bottom or message count grew
  useEffect(() => {
    let msgCount = 0;
    if (detail?.job.messages_json) {
      try {
        msgCount = (JSON.parse(detail.job.messages_json) as ChatMessageItem[]).length;
      } catch {
        msgCount = 0;
      }
    }
    const box = messagesBoxRef.current;
    const nearBottom = box
      ? box.scrollHeight - box.scrollTop - box.clientHeight < 140
      : true;
    if (msgCount !== prevMsgCountRef.current || nearBottom) {
      messagesEndRef.current?.scrollIntoView({ behavior: "smooth" });
    }
    prevMsgCountRef.current = msgCount;
  }, [detail?.job.messages_json, detail?.job.status]);

  const handleNewConversation = () => {
    onSelectConversation(null);
    setDetail(null);
    setAttachedInputPath(null);
    setInfoMsg(null);
    setError(null);
  };

  const handleAttachFile = async () => {
    const selected = await open({ multiple: false });
    if (typeof selected === "string") {
      setAttachedInputPath(selected);
    }
  };

  const handleChangeWorkspaceDir = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected !== "string") return;
    setError(null);
    setInfoMsg(null);
    try {
      const cur = settings ?? (await api.getSettings());
      const updated = await api.saveSettings({
        provider: cur.providerMode,
        baseUrl: cur.baseUrl,
        model: cur.model,
        pollSecs: cur.pollSecs,
        workspacesDir: selected,
      });
      setSettings(updated);
      setInfoMsg(`Đã đổi thư mục Workspace mặc định sang: ${updated.workspacesDir}`);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleSend = async () => {
    const text = input.trim();
    if (!text || isWaitingApproval) return;
    setSending(true);
    setError(null);
    setInfoMsg(null);
    try {
      if (swarmMode) {
        const run = await api.startSwarm({
          prompt: text,
          inputPath: attachedInputPath ?? undefined,
          maxReworkRounds: 2,
        });
        setInput("");
        setAttachedInputPath(null);
        setLastSwarmId(run.id);
        await loadConversations();
        setInfoMsg(`Đã khởi chạy Swarm "${run.goal || text}" (${run.id}).`);
        onOpenSwarm?.(run.id);
        return;
      }

      const jobId = await api.chatSend(
        text,
        activeConversationId ?? undefined,
        attachedInputPath ?? undefined,
      );
      setInput("");
      setAttachedInputPath(null);
      onSelectConversation(jobId);
      const d = await api.getJobDetail(jobId);
      setDetail(d);
      await loadConversations();
    } catch (e) {
      setError(String(e));
    } finally {
      setSending(false);
    }
  };

  const handleApproveGate = async () => {
    if (!detail || gateBusy) return;
    setGateBusy(true);
    setError(null);
    setInfoMsg(null);
    try {
      await api.approveJob(detail.job.id, gateNote.trim() ? gateNote.trim() : undefined);
      setGateNote("");
      const d = await api.getJobDetail(detail.job.id);
      setDetail(d);
      await loadConversations();
    } catch (e) {
      setError(String(e));
    } finally {
      setGateBusy(false);
    }
  };

  const handleRejectGate = async () => {
    if (!detail || gateBusy) return;
    setGateBusy(true);
    setError(null);
    setInfoMsg(null);
    try {
      await api.rejectJob(detail.job.id, gateNote.trim() ? gateNote.trim() : undefined);
      setGateNote("");
      const d = await api.getJobDetail(detail.job.id);
      setDetail(d);
      await loadConversations();
      setInfoMsg("Đã từ chối thao tác và hoàn tác trạng thái trước Gate.");
    } catch (e) {
      setError(String(e));
    } finally {
      setGateBusy(false);
    }
  };

  const handleSaveAsFlow = async () => {
    if (!detail) return;
    setError(null);
    try {
      const flow = await api.convertJobToFlow(detail.job.id);
      if (onOpenFlow) {
        onOpenFlow(flow.id);
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const handleStartRename = (conv: ConversationSummaryDto, e: React.MouseEvent) => {
    e.stopPropagation();
    setRenamingId(conv.id);
    setRenameText(conv.title);
  };

  const handleSubmitRename = async (jobId: string) => {
    const trimmed = renameText.trim();
    if (!trimmed) {
      setRenamingId(null);
      return;
    }
    try {
      await api.renameConversation(jobId, trimmed);
      setRenamingId(null);
      await loadConversations();
      if (activeConversationId === jobId) {
        setDetail(await api.getJobDetail(jobId));
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const handleDeleteConversation = async (jobId: string, e: React.MouseEvent) => {
    e.stopPropagation();
    setError(null);
    try {
      await api.deleteConversation(jobId);
      if (activeConversationId === jobId) {
        onSelectConversation(null);
        setDetail(null);
      }
      await loadConversations();
    } catch (e) {
      setError(String(e));
    }
  };

  let messages: ChatMessageItem[] = [];
  if (detail?.job.messages_json) {
    try {
      const parsed = JSON.parse(detail.job.messages_json) as ChatMessageItem[];
      messages = parsed.filter(
        (m) => (m.role === "user" || m.role === "assistant") && m.content.trim().length > 0,
      );
    } catch {
      messages = [];
    }
  }

  const calledTools = Array.from(
    new Set((detail?.steps ?? []).map((s) => s.tool_name).filter((t): t is string => Boolean(t))),
  );

  const artifacts: ArtifactDto[] = useMemo(() => {
    if (detail?.artifacts && detail.artifacts.length > 0) {
      return detail.artifacts;
    }
    return fallbackArtifactsFromSnapshots(detail?.snapshots, detail?.job.id ?? null);
  }, [detail]);

  const artifactsSig = useMemo(
    () =>
      `${detail?.job.id ?? ""}:${artifacts.map((a) => `${a.filePath}@${a.modifiedAt}`).join("|")}`,
    [detail?.job.id, artifacts],
  );

  useEffect(() => {
    if (focusedArtifactPath) {
      setSelectedArtifactPath(focusedArtifactPath);
      setBubbleOpen(true);
      onClearFocusedArtifact?.();
    }
  }, [focusedArtifactPath, onClearFocusedArtifact]);

  useEffect(() => {
    if (artifacts.length === 0) {
      setBubbleOpen(false);
      setSelectedArtifactPath(null);
      return;
    }
    if (!selectedArtifactPath || !artifacts.some((a) => a.filePath === selectedArtifactPath)) {
      setSelectedArtifactPath(artifacts[0].filePath);
    }
    if (artifactsSig !== lastAutoOpenedSig && artifactsSig !== manuallyClosedSig) {
      setBubbleOpen(true);
      setLastAutoOpenedSig(artifactsSig);
    }
  }, [artifacts, artifactsSig, selectedArtifactPath, lastAutoOpenedSig, manuallyClosedSig]);

  const handleOpenArtifactBubble = (filePath?: string) => {
    if (filePath) {
      setSelectedArtifactPath(filePath);
    } else if (!selectedArtifactPath && artifacts[0]) {
      setSelectedArtifactPath(artifacts[0].filePath);
    }
    setManuallyClosedSig(null);
    setBubbleOpen(true);
  };

  const handleCloseArtifactBubble = () => {
    setManuallyClosedSig(artifactsSig);
    setBubbleOpen(false);
  };

  const handleEditArtifactFromBubble = async (artifact: ArtifactDto, instruction: string) => {
    setError(null);
    setInfoMsg(null);
    const jobId = await api.editArtifactWithEaa(
      artifact.filePath,
      instruction,
      activeConversationId ?? undefined,
    );
    onSelectConversation(jobId);
    setSelectedArtifactPath(artifact.filePath);
    setManuallyClosedSig(null);
    setBubbleOpen(true);
    const d = await api.getJobDetail(jobId);
    setDetail(d);
    await loadConversations();
  };

  const filteredConversations = conversations.filter((c) => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return true;
    return c.title.toLowerCase().includes(q) || c.lastMessage.toLowerCase().includes(q);
  });

  const isWaitingApproval = detail?.job.status === "waiting_approval";
  const pendingApprovals = useMemo(
    () => (detail?.approvals ?? []).filter((a) => a.decision === "pending"),
    [detail?.approvals],
  );
  const detailTotalTokens = detail
    ? (detail.totalTokens ?? detail.job.token_in + detail.job.token_out)
    : 0;
  const activeWorkspace = detail?.job.workspace ?? settings?.workspacesDir ?? "";
  const showBubble = bubbleOpen && artifacts.length > 0;

  return (
    <div className={`chat-layout ${showBubble ? "with-artifact" : ""}`}>
      <aside className="chat-sidebar card">
        <button className="primary" style={{ width: "100%" }} onClick={handleNewConversation}>
          + Hội thoại mới
        </button>

        <input
          type="text"
          placeholder="Tìm cuộc hội thoại..."
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />

        <div className="chat-conv-list">
          {filteredConversations.length === 0 ? (
            <div style={{ fontSize: 12, color: "var(--muted)", padding: 8 }}>
              Chưa có cuộc hội thoại nào.
            </div>
          ) : (
            filteredConversations.map((c) => {
              const isActive = c.id === activeConversationId;
              return (
                <div
                  key={c.id}
                  className={`chat-conv-item ${isActive ? "active" : ""}`}
                  onClick={() => {
                    setError(null);
                    setInfoMsg(null);
                    onSelectConversation(c.id);
                  }}
                >
                  {renamingId === c.id ? (
                    <div
                      style={{ display: "flex", gap: 4 }}
                      onClick={(e) => e.stopPropagation()}
                    >
                      <input
                        type="text"
                        autoFocus
                        value={renameText}
                        onChange={(e) => setRenameText(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") handleSubmitRename(c.id);
                          if (e.key === "Escape") setRenamingId(null);
                        }}
                      />
                      <button className="primary" onClick={() => handleSubmitRename(c.id)}>
                        Lưu
                      </button>
                    </div>
                  ) : (
                    <>
                      <div className="chat-conv-title">{c.title}</div>
                      <div className="chat-conv-meta">
                        <span className="badge">{c.status}</span>
                        <span>{c.messageCount} tin nhắn</span>
                      </div>
                      {c.lastMessage && (
                        <div className="chat-conv-preview">{c.lastMessage}</div>
                      )}
                      <div className="chat-conv-actions">
                        <button onClick={(e) => handleStartRename(c, e)}>Đổi tên</button>
                        <button className="danger" onClick={(e) => handleDeleteConversation(c.id, e)}>
                          Xóa
                        </button>
                      </div>
                    </>
                  )}
                </div>
              );
            })
          )}
        </div>
      </aside>

      <section className="chat-main">
        <div className="page-header" style={{ marginBottom: 4 }}>
          <h1>{detail ? detail.job.title : "Copilot Chat — Hội thoại mới"}</h1>
          <div className="toolbar">
            {detail && (
              <>
                <span className={`badge ${isWaitingApproval ? "warn" : "primary"}`}>
                  Trạng thái: {detail.job.status}
                </span>
                <span
                  className="token-pill"
                  title={`Input: ${detail.job.token_in.toLocaleString()} / Output: ${detail.job.token_out.toLocaleString()} • Nén ngữ cảnh: ${detail.compactionCount} lần`}
                >
                  🪙 {formatTokens(detailTotalTokens)}
                  {detail.job.cost_usd > 0 ? ` • ${formatCostUsd(detail.job.cost_usd)}` : ""}
                </span>
              </>
            )}
            {artifacts.length > 0 && (
              <button
                className={showBubble ? "primary" : ""}
                onClick={() =>
                  showBubble ? handleCloseArtifactBubble() : handleOpenArtifactBubble()
                }
              >
                Artifacts ({artifacts.length})
              </button>
            )}
            <button onClick={handleChangeWorkspaceDir}>Đổi thư mục lưu...</button>
            <button onClick={handleAttachFile}>Đính kèm tệp...</button>
            {detail && detail.job.status === "completed" && (
              <button onClick={handleSaveAsFlow}>Lưu thành Flow mẫu</button>
            )}
          </div>
        </div>

        {activeWorkspace && (
          <div style={{ fontSize: 12, color: "var(--muted)" }}>
            Thư mục lưu: <code>{activeWorkspace}</code>
          </div>
        )}

        {(attachedInputPath || detail?.job.input_path) && (
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {attachedInputPath && (
              <span className="chat-attachment-chip" title={attachedInputPath}>
                📎 Tệp đính kèm mới: <strong>{attachedInputPath.split(/[\\/]/).pop()}</strong>
                <button type="button" onClick={() => setAttachedInputPath(null)}>
                  ×
                </button>
              </span>
            )}
            {!attachedInputPath && detail?.job.input_path && (
              <span className="chat-attachment-chip" title={detail.job.input_path}>
                📎 Tệp đầu vào: <strong>{detail.job.input_path.split(/[\\/]/).pop()}</strong>
              </span>
            )}
          </div>
        )}

        {(detail?.steps.length ?? 0) > 0 && (
          <div className="chat-tool-timeline">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 8,
                flexWrap: "wrap",
              }}
            >
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
                <span style={{ fontSize: 12, color: "var(--muted)", fontWeight: 600 }}>
                  Các bước ({detail?.steps.length ?? 0}):
                </span>
                {calledTools.map((t) => (
                  <span key={t} className="badge ok">
                    {t}
                  </span>
                ))}
              </div>
              <button
                type="button"
                style={{ padding: "2px 8px", fontSize: 11 }}
                onClick={() => setStepsExpanded((v) => !v)}
              >
                {stepsExpanded ? "Thu gọn" : "Xem chi tiết bước"}
              </button>
            </div>
            {stepsExpanded && detail && (
              <div className="chat-tool-steps">
                {detail.steps.map((s) => (
                  <div key={s.id} className="chat-tool-step">
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                        <strong>#{s.step_no}</strong>
                        <code>{s.tool_name ?? s.phase}</code>
                        <span
                          className={`badge ${
                            s.status === "ok" || s.status === "completed"
                              ? "ok"
                              : s.status === "failed" || s.status === "error"
                                ? "danger"
                                : "warn"
                          }`}
                        >
                          {s.status}
                        </span>
                      </div>
                      {s.args_json && (
                        <div
                          style={{
                            fontSize: 11,
                            color: "var(--muted)",
                            marginTop: 2,
                            wordBreak: "break-word",
                          }}
                        >
                          {s.args_json.length > 180 ? `${s.args_json.slice(0, 180)}…` : s.args_json}
                        </div>
                      )}
                    </div>
                    <span style={{ fontSize: 11, color: "var(--muted)", flexShrink: 0 }}>
                      {s.latency_ms}ms
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        {infoMsg && (
          <div
            className="warn-box"
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
              flexWrap: "wrap",
            }}
          >
            <span>{infoMsg}</span>
            {lastSwarmId && onOpenSwarm && (
              <button
                className="primary"
                style={{ padding: "4px 10px", fontSize: 12 }}
                onClick={() => onOpenSwarm(lastSwarmId)}
              >
                Mở trên Sơ đồ Swarm
              </button>
            )}
          </div>
        )}
        {error && <div className="alert-box">{error}</div>}
        {detail?.job.last_error && (
          <div className="alert-box">Lỗi thực thi: {detail.job.last_error}</div>
        )}

        <div ref={messagesBoxRef} className="chat-messages">
          {messages.length === 0 ? (
            <div style={{ color: "var(--muted)", margin: "auto", textAlign: "center" }}>
              Nhập yêu cầu công việc (VD: soạn tài liệu Word bằng WordCraft, lập bảng GridCraft...)
              hoặc nhấn <strong>Ctrl+K</strong> / <strong>Ctrl+Space</strong> để mở Command Palette.
            </div>
          ) : (
            messages.map((m, idx) => (
              <div key={idx} className={`msg-bubble ${m.role === "user" ? "user" : "assistant"}`}>
                {m.content}
              </div>
            ))
          )}
          {artifacts.length > 0 && (
            <div className="artifact-inline-strip">
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>
                Artifacts đã tạo ({artifacts.length}) — xem nhanh hoặc mở bằng ArtCraft:
              </div>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                {artifacts.map((art) => (
                  <div key={art.filePath} style={{ display: "inline-flex", gap: 4, alignItems: "center" }}>
                    <button
                      type="button"
                      className={`artifact-pill ${showBubble && selectedArtifactPath === art.filePath ? "active" : ""}`}
                      onClick={() => handleOpenArtifactBubble(art.filePath)}
                      title={art.filePath}
                    >
                      <span className={`artifact-ext-badge ${badgeClassForKind(art.kind)}`}>
                        {(art.extension || "FILE").toUpperCase()}
                      </span>
                      <span>{art.name}</span>
                      <span style={{ fontSize: 11, opacity: 0.75 }}>• {art.appLabel}</span>
                    </button>
                    <button
                      type="button"
                      style={{ padding: "3px 7px", fontSize: 11 }}
                      title={`Mở bằng ${art.appLabel}`}
                      onClick={() =>
                        void openArtifactExternal(art.filePath).catch((e) => setError(String(e)))
                      }
                    >
                      ↗
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
          {isRunning && (
            <div className="msg-bubble assistant" style={{ fontStyle: "italic", color: "var(--muted)" }}>
              AI Agent đang xử lý ({detail?.job.status}, bước {detail?.job.step_count ?? 0})...
            </div>
          )}
          <div ref={messagesEndRef} />
        </div>

        {isWaitingApproval && (
          <div
            className={`chat-human-gate ${
              pendingApprovals.some((a) => a.summary.toLowerCase().includes("prompt injection"))
                ? "injection"
                : ""
            }`}
          >
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
              <strong>⚠ Yêu cầu phê duyệt Human Gate (Tier 3)</strong>
              <span className="badge warn">Đang tạm dừng chờ bạn xác nhận</span>
            </div>
            {(pendingApprovals.length > 0 ? pendingApprovals : detail?.approvals ?? []).map((ap) => {
              let formattedArgs = ap.args_json;
              try {
                formattedArgs = JSON.stringify(JSON.parse(ap.args_json), null, 2);
              } catch {
                // keep raw string
              }
              return (
                <div key={ap.id} style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                  <div style={{ fontSize: 12, fontWeight: 600 }}>
                    Tool: <code>{ap.tool_name}</code> — {ap.summary}
                  </div>
                  <pre>{formattedArgs}</pre>
                </div>
              );
            })}
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
              <input
                type="text"
                style={{ flex: 1, minWidth: 200 }}
                placeholder="Ghi chú duyệt hoặc lý do từ chối (tùy chọn)..."
                value={gateNote}
                disabled={gateBusy}
                onChange={(e) => setGateNote(e.target.value)}
              />
              <button
                type="button"
                className="primary"
                disabled={gateBusy}
                onClick={() => void handleApproveGate()}
              >
                {gateBusy ? "Đang thực thi..." : "Approve & Thực thi"}
              </button>
              <button
                type="button"
                className="danger"
                disabled={gateBusy}
                onClick={() => void handleRejectGate()}
              >
                Từ chối & Hoàn tác
              </button>
            </div>
          </div>
        )}

        <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <label
            className={`swarm-mode-toggle ${swarmMode ? "active" : ""}`}
            title="Kích hoạt điều phối nhiều AI Agent chạy song song (Orchestrator → Worker Waves → Evaluator → Skill-Improver)"
          >
            <input
              type="checkbox"
              checked={swarmMode}
              onChange={(e) => setSwarmMode(e.target.checked)}
            />
            <span>Chế độ Swarm (Đa Agent)</span>
          </label>
          <input
            type="text"
            disabled={!swarmMode && isWaitingApproval}
            placeholder={
              !swarmMode && isWaitingApproval
                ? "Vui lòng duyệt hoặc từ chối thao tác Human Gate ở trên trước khi nhắn tiếp..."
                : swarmMode
                  ? "Nhập mục tiêu phức tạp để Swarm chia nhiều Agent thực thi song song..."
                  : activeConversationId
                    ? "Nhập tin nhắn tiếp theo trong cuộc hội thoại này..."
                    : "VD: Dùng WordCraft soạn báo cáo tổng kết quý IV..."
            }
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !sending && (swarmMode || (!isRunning && !isWaitingApproval))) {
                handleSend();
              }
            }}
          />
          <button
            className="primary"
            disabled={sending || (!swarmMode && (isRunning || isWaitingApproval)) || !input.trim()}
            onClick={handleSend}
          >
            {sending
              ? "Đang gửi..."
              : !swarmMode && isWaitingApproval
                ? "Chờ duyệt..."
                : !swarmMode && isRunning
                  ? "Đang chạy..."
                  : swarmMode
                    ? "Chạy Swarm"
                    : "Gửi"}
          </button>
        </div>
      </section>

      {showBubble && (
        <ArtifactPreviewPanel
          artifacts={artifacts}
          selectedPath={selectedArtifactPath}
          onSelectPath={(fp) => setSelectedArtifactPath(fp)}
          onClose={handleCloseArtifactBubble}
          mode="bubble"
          isEditing={isRunning}
          refreshToken={detail?.job.updated_at}
          onRequestEdit={handleEditArtifactFromBubble}
        />
      )}
    </div>
  );
}
