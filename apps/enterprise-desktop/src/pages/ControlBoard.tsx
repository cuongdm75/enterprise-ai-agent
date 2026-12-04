import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { openPath } from "@tauri-apps/plugin-opener";
import { api, JobCardDto, JobDetailDto } from "../api";

type ColumnKey = "queued" | "running" | "waiting_approval" | "assigned" | "done";

const COLUMNS: { key: ColumnKey; title: string }[] = [
  { key: "queued", title: "Đang chờ" },
  { key: "running", title: "AI đang chạy" },
  { key: "waiting_approval", title: "Chờ duyệt" },
  { key: "assigned", title: "Đã giao việc" },
  { key: "done", title: "Hoàn thành / Lỗi" },
];

function classifyCard(card: JobCardDto): ColumnKey {
  const st = card.job.status;
  if (st === "queued" || st === "paused") return "queued";
  if (st === "planning" || st === "executing" || st === "verifying") return "running";
  if (st === "waiting_approval") return "waiting_approval";
  if (st === "completed" && card.assignedTaskCount > 0) return "assigned";
  return "done";
}

function statusLabel(st: string): string {
  switch (st) {
    case "queued":
      return "Đang chờ";
    case "planning":
      return "Lập kế hoạch";
    case "executing":
      return "Đang thực thi";
    case "paused":
      return "Tạm dừng";
    case "verifying":
      return "Kiểm chứng";
    case "waiting_approval":
      return "Chờ duyệt";
    case "completed":
      return "Hoàn thành";
    case "failed":
      return "Lỗi";
    case "cancelled":
      return "Đã hủy";
    case "rolled_back":
      return "Đã hoàn tác";
    default:
      return st;
  }
}

export default function ControlBoard() {
  const [cards, setCards] = useState<JobCardDto[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<JobDetailDto | null>(null);
  const [note, setNote] = useState("");
  const [assigneeEdits, setAssigneeEdits] = useState<Record<string, string>>({});
  const [busyMsg, setBusyMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [flows, setFlows] = useState<{ id: string; name: string }[]>([]);
  const [selectedFlowId, setSelectedFlowId] = useState<string>("business-jira-triage");
  const [lightboxUrl, setLightboxUrl] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const [list, fl] = await Promise.all([api.listJobs(), api.listFlows()]);
      setCards(list);
      setFlows(fl.map((f) => ({ id: f.id, name: f.name })));
    } catch (e) {
      setError(String(e));
    }
  }, []);

  const loadDetail = useCallback(async (id: string) => {
    try {
      const d = await api.getJobDetail(id);
      setDetail(d);
      const map: Record<string, string> = {};
      for (const t of d.tasks) {
        map[t.id] = t.assignee;
      }
      setAssigneeEdits(map);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    refresh();
    const timer = setInterval(refresh, 1500);
    const unlistenPromise = listen("job-updated", () => {
      refresh();
      if (selectedId) {
        loadDetail(selectedId);
      }
    });
    return () => {
      clearInterval(timer);
      unlistenPromise.then((u) => u());
    };
  }, [refresh, loadDetail, selectedId]);

  useEffect(() => {
    if (selectedId) {
      loadDetail(selectedId);
    } else {
      setDetail(null);
    }
  }, [selectedId, loadDetail]);

  const handleStartFlow1 = async () => {
    setError(null);
    const selected = await open({
      multiple: false,
      filters: [{ name: "PDF / Text", extensions: ["pdf", "txt", "csv"] }],
    });
    if (typeof selected !== "string") return;
    setBusyMsg("Đang khởi chạy Luồng 1 (PdfCraft -> GridCraft -> WordCraft)...");
    try {
      const jobId = await api.startFlow1(selected);
      await refresh();
      setSelectedId(jobId);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyMsg(null);
    }
  };

  const handleCheckMail = async () => {
    setError(null);
    setBusyMsg("Đang kiểm tra hộp thư MailCraft...");
    try {
      const created = await api.checkMail();
      await refresh();
      if (created.length > 0) {
        setSelectedId(created[0]);
      } else {
        setBusyMsg("Không có email mới chưa xử lý.");
        setTimeout(() => setBusyMsg(null), 2500);
        return;
      }
    } catch (e) {
      setError(String(e));
    }
    setBusyMsg(null);
  };

  const handleApprove = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.approveJob(detail.job.id, note.trim() ? note.trim() : undefined);
      setNote("");
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleReject = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.rejectJob(detail.job.id, note.trim() ? note.trim() : undefined);
      setNote("");
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleRollback = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.rollbackJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const runFlowWithOptionalFile = async (flowId: string) => {
    setError(null);
    let inputPath: string | undefined;
    if (
      flowId === "pdf-grid-word" ||
      flowId === "cad-qto" ||
      flowId === "media-brief-review"
    ) {
      const picked = await open({
        multiple: false,
        filters: [
          {
            name: "Tài liệu / Bản vẽ / Brief",
            extensions: ["pdf", "txt", "csv", "dxf", "dwg", "md"],
          },
        ],
      });
      if (typeof picked !== "string") return;
      inputPath = picked;
    }
    setBusyMsg(`Đang chạy Flow "${flowId}"...`);
    try {
      const jid = await api.startFlow(flowId, inputPath);
      await refresh();
      setSelectedId(jid);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyMsg(null);
    }
  };

  const handleStartSelectedFlow = async () => {
    if (!selectedFlowId) return;
    await runFlowWithOptionalFile(selectedFlowId);
  };

  const handlePause = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.pauseJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleResume = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.resumeJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleCancel = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.cancelJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleRetry = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.retryJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleAssignTask = async (taskId: string) => {
    if (!detail) return;
    const assignee = (assigneeEdits[taskId] ?? "").trim();
    if (!assignee) return;
    setError(null);
    try {
      await api.assignTask(taskId, assignee);
      await loadDetail(detail.job.id);
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const uniqueFiles = detail
    ? Array.from(new Set(detail.snapshots.map((s) => s.file_path)))
    : [];

  return (
    <div>
      <div className="page-header">
        <h1>Control Board — Giám sát & Duyệt công việc</h1>
        <div className="toolbar">
          <button className="primary" onClick={handleStartFlow1}>
            Chạy Luồng 1 (PDF→Grid→Word)
          </button>
          <button onClick={() => runFlowWithOptionalFile("cad-qto")}>
            Chạy CAD QTO
          </button>
          <button onClick={() => runFlowWithOptionalFile("media-brief-review")}>
            Chạy Media Brief
          </button>
          <select
            style={{ width: 210 }}
            value={selectedFlowId}
            onChange={(e) => setSelectedFlowId(e.target.value)}
          >
            {flows.map((f) => (
              <option key={f.id} value={f.id}>
                {f.name}
              </option>
            ))}
          </select>
          <button onClick={handleStartSelectedFlow}>Chạy Flow đã chọn</button>
          <button onClick={handleCheckMail}>Kiểm tra thư mới</button>
          <button onClick={refresh}>Làm mới</button>
        </div>
      </div>

      {busyMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {busyMsg}
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}

      <div className="kanban-grid">
        {COLUMNS.map((col) => {
          const items = cards.filter((c) => classifyCard(c) === col.key);
          return (
            <div key={col.key} className="kanban-col">
              <div className="kanban-col-header">
                <span>{col.title}</span>
                <span className="badge">{items.length}</span>
              </div>
              {items.map((c) => (
                <div
                  key={c.job.id}
                  className="job-card"
                  onClick={() => setSelectedId(c.job.id)}
                >
                  <div className="job-card-title">{c.job.title}</div>
                  <div className="job-card-meta">
                    <span className="badge primary">{c.job.source}</span>
                    {c.job.tainted && <span className="badge tainted">⚠ Dữ liệu ngoài</span>}
                    <span>Bước: {c.job.step_count}</span>
                    <span>{statusLabel(c.job.status)}</span>
                  </div>
                  {c.pendingApprovalSummary &&
                    c.pendingApprovalSummary.toLowerCase().includes("prompt injection") && (
                      <div style={{ marginTop: 6 }}>
                        <span className="badge danger">⚠ Cảnh báo Prompt Injection</span>
                      </div>
                    )}
                </div>
              ))}
            </div>
          );
        })}
      </div>

      {detail && (
        <div className="drawer-backdrop" onClick={() => setSelectedId(null)}>
          <div className="drawer" onClick={(e) => e.stopPropagation()}>
            <div style={{ display: "flex", justifyContent: "space-between", gap: 10 }}>
              <div>
                <h2 style={{ margin: "0 0 4px" }}>{detail.job.title}</h2>
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  <span className="badge primary">{statusLabel(detail.job.status)}</span>
                  <span className="badge">{detail.job.source}</span>
                  {detail.job.tainted && (
                    <span className="badge tainted">⚠ Dữ liệu ngoài (tainted)</span>
                  )}
                </div>
              </div>
              <button onClick={() => setSelectedId(null)}>Đóng</button>
            </div>

            <div style={{ fontSize: 12, color: "var(--muted)" }}>
              <div>Job ID: {detail.job.id}</div>
              <div>Workspace: {detail.job.workspace}</div>
              <div>
                Tokens: in={detail.job.token_in} / out={detail.job.token_out}
              </div>
              {detail.job.last_error && (
                <div className="alert-box" style={{ marginTop: 8 }}>
                  Lỗi: {detail.job.last_error}
                </div>
              )}
              <div style={{ display: "flex", gap: 8, marginTop: 10, flexWrap: "wrap" }}>
                {["queued", "planning", "executing", "verifying"].includes(detail.job.status) && (
                  <button className="warn" onClick={handlePause}>
                    Tạm dừng (Pause)
                  </button>
                )}
                {detail.job.status === "paused" && (
                  <button className="primary" onClick={handleResume}>
                    Tiếp tục (Resume)
                  </button>
                )}
                {!["completed", "rolled_back", "cancelled"].includes(detail.job.status) && (
                  <button className="danger" onClick={handleCancel}>
                    Hủy công việc (Cancel)
                  </button>
                )}
                {["failed", "cancelled"].includes(detail.job.status) && (
                  <button className="primary" onClick={handleRetry}>
                    Thử lại (Retry)
                  </button>
                )}
              </div>
            </div>

            {detail.citations.length > 0 && (
              <div>
                <div className="section-title">Trích dẫn tri thức doanh nghiệp</div>
                <div className="card" style={{ padding: 10 }}>
                  {detail.citations.map((cit, i) => (
                    <div key={i} style={{ fontSize: 13 }}>
                      Áp dụng theo: <strong>{cit}</strong>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {detail.approvals.length > 0 && (
              <div>
                <div className="section-title">Phê duyệt Human Gate (Tier 3)</div>
                {detail.approvals.map((ap) => {
                  const hasInj = ap.summary.toLowerCase().includes("prompt injection");
                  return (
                    <div
                      key={ap.id}
                      className={hasInj ? "alert-box" : "warn-box"}
                      style={{ marginBottom: 8 }}
                    >
                      <div style={{ fontWeight: 700, marginBottom: 4 }}>
                        Tool: <code>{ap.tool_name}</code> — Trạng thái: {ap.decision}
                      </div>
                      <div style={{ fontSize: 13, marginBottom: 6 }}>{ap.summary}</div>
                      <pre
                        style={{
                          margin: 0,
                          fontSize: 12,
                          whiteSpace: "pre-wrap",
                          background: "rgba(255,255,255,0.6)",
                          padding: 8,
                          borderRadius: 6,
                        }}
                      >
                        {ap.args_json}
                      </pre>
                    </div>
                  );
                })}

                {detail.job.status === "waiting_approval" && (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    <input
                      type="text"
                      placeholder="Ghi chú duyệt hoặc yêu cầu sửa lại (tùy chọn)"
                      value={note}
                      onChange={(e) => setNote(e.target.value)}
                    />
                    <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                      <button className="primary" onClick={handleApprove}>
                        Approve & Thực thi
                      </button>
                      <button className="danger" onClick={handleReject}>
                        Yêu cầu sửa lại (Reject & Rollback)
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}

            {detail.tasks.length > 0 && (
              <div>
                <div className="section-title">Thẻ giao việc (Control Board Tasks)</div>
                {detail.tasks.map((t) => (
                  <div key={t.id} className="card" style={{ marginBottom: 8 }}>
                    <div style={{ display: "flex", justifyContent: "space-between", gap: 8 }}>
                      <strong>{t.title}</strong>
                      <span className="badge">{t.status}</span>
                    </div>
                    {t.summary && (
                      <p style={{ margin: "6px 0", fontSize: 13, color: "var(--muted)" }}>
                        {t.summary}
                      </p>
                    )}
                    <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
                      <input
                        type="text"
                        value={assigneeEdits[t.id] ?? t.assignee}
                        onChange={(e) =>
                          setAssigneeEdits((prev) => ({ ...prev, [t.id]: e.target.value }))
                        }
                      />
                      <button onClick={() => handleAssignTask(t.id)}>
                        Giao cho nhân sự
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}

            {detail.previews && detail.previews.length > 0 && (
              <div>
                <div className="section-title">Xem Preview (Visual Verifier PNG)</div>
                <div className="preview-grid">
                  {detail.previews.map((p) => (
                    <div key={p.pngPath} className="preview-card">
                      <img
                        src={p.dataUrl}
                        alt={p.filePath}
                        onClick={() => setLightboxUrl(p.dataUrl)}
                      />
                      <div style={{ fontSize: 11, color: "var(--muted)", marginTop: 4 }}>
                        {p.filePath.split(/[\\/]/).pop()}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {uniqueFiles.length > 0 && (
              <div>
                <div className="section-title">Tệp đã tạo / chỉnh sửa & Snapshot</div>
                <div className="card" style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  {uniqueFiles.map((fp) => (
                    <div
                      key={fp}
                      style={{
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "center",
                        gap: 8,
                      }}
                    >
                      <span style={{ fontSize: 12, wordBreak: "break-all" }}>{fp}</span>
                      <button onClick={() => openPath(fp)}>Mở file</button>
                    </div>
                  ))}
                  {detail.job.status !== "rolled_back" && (
                    <div style={{ marginTop: 6 }}>
                      <button className="warn" onClick={handleRollback}>
                        Hoàn tác toàn bộ (Rollback 1 chạm)
                      </button>
                    </div>
                  )}
                </div>
              </div>
            )}

            <div>
              <div className="section-title">Nhật ký các bước ({detail.steps.length})</div>
              <table className="table">
                <thead>
                  <tr>
                    <th>#</th>
                    <th>Tool</th>
                    <th>Trạng thái</th>
                    <th>Thời gian</th>
                  </tr>
                </thead>
                <tbody>
                  {detail.steps.map((s) => (
                    <tr key={s.id}>
                      <td>{s.step_no}</td>
                      <td>{s.tool_name ?? "-"}</td>
                      <td>{s.status}</td>
                      <td>{s.latency_ms}ms</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}

      {lightboxUrl && (
        <div className="palette-backdrop" onClick={() => setLightboxUrl(null)}>
          <div
            className="palette-box"
            style={{ width: "min(860px, 95vw)" }}
            onClick={(e) => e.stopPropagation()}
          >
            <div style={{ display: "flex", justifyContent: "space-between", marginBottom: 8 }}>
              <strong>Xem Preview Tài liệu (Visual Verifier)</strong>
              <button onClick={() => setLightboxUrl(null)}>Đóng</button>
            </div>
            <img src={lightboxUrl} alt="Document preview" style={{ width: "100%", borderRadius: 8 }} />
          </div>
        </div>
      )}
    </div>
  );
}
