import { useEffect, useState } from "react";
import { api, ChatMessageItem, JobDetailDto } from "../api";

interface Props {
  initialJobId?: string | null;
  onOpenFlow?: (flowId: string) => void;
}

export default function CopilotChat({ initialJobId, onOpenFlow }: Props) {
  const [input, setInput] = useState("");
  const [activeJobId, setActiveJobId] = useState<string | null>(initialJobId ?? null);
  const [detail, setDetail] = useState<JobDetailDto | null>(null);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialJobId) {
      setActiveJobId(initialJobId);
    }
  }, [initialJobId]);

  useEffect(() => {
    if (!activeJobId) return;
    let cancelled = false;
    const poll = async () => {
      try {
        const d = await api.getJobDetail(activeJobId);
        if (!cancelled) {
          setDetail(d);
        }
      } catch (e) {
        if (!cancelled) setError(String(e));
      }
    };
    poll();
    const timer = setInterval(() => {
      if (
        detail &&
        ["completed", "failed", "cancelled", "rolled_back", "waiting_approval"].includes(
          detail.job.status,
        ) &&
        detail.job.id === activeJobId
      ) {
        return;
      }
      poll();
    }, 1000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [activeJobId, detail?.job.status, detail?.job.id]);

  const handleSend = async () => {
    const text = input.trim();
    if (!text) return;
    setSending(true);
    setError(null);
    try {
      const jobId = await api.chatSend(text);
      setInput("");
      setActiveJobId(jobId);
    } catch (e) {
      setError(String(e));
    } finally {
      setSending(false);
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

  return (
    <div className="chat-box">
      <div className="page-header" style={{ marginBottom: 4 }}>
        <h1>Copilot Chat</h1>
        <div className="toolbar">
          {detail && <span className="badge primary">Trạng thái: {detail.job.status}</span>}
          {detail && detail.job.status === "completed" && (
            <button onClick={handleSaveAsFlow}>Lưu thành Flow mẫu</button>
          )}
        </div>
      </div>

      {error && <div className="alert-box">{error}</div>}

      <div className="chat-messages">
        {messages.length === 0 ? (
          <div style={{ color: "var(--muted)", margin: "auto", textAlign: "center" }}>
            Nhập yêu cầu công việc hoặc nhấn <strong>Ctrl+Space</strong> để mở Command Palette.
          </div>
        ) : (
          messages.map((m, idx) => (
            <div key={idx} className={`msg-bubble ${m.role === "user" ? "user" : "assistant"}`}>
              {m.content}
            </div>
          ))
        )}
      </div>

      <div style={{ display: "flex", gap: 8 }}>
        <input
          type="text"
          placeholder="VD: Tổng hợp báo giá từ thư mục này và tạo báo cáo Word..."
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !sending) {
              handleSend();
            }
          }}
        />
        <button className="primary" disabled={sending || !input.trim()} onClick={handleSend}>
          {sending ? "Đang gửi..." : "Gửi"}
        </button>
      </div>
    </div>
  );
}
