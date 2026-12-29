import { useEffect, useState } from "react";
import { AgentRule, api } from "../api";
import { ARTCRAFT_APPS } from "../utils/artifacts";
import { confirmAction } from "../utils/dialog";

const SCOPES = [
  { value: "general", label: "Chung (Mọi tác vụ)" },
  ...ARTCRAFT_APPS.filter((a) => a.mcpCapable !== false).map((a) => ({
    value: a.id,
    label: `${a.displayName} (${a.id})`,
  })),
];

interface AgentRulesPageProps {
  onDirtyChange?: (dirty: boolean) => void;
}

export default function AgentRulesPage({ onDirtyChange }: AgentRulesPageProps) {
  const [rules, setRules] = useState<AgentRule[]>([]);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  const load = async () => {
    setError(null);
    try {
      setRules(await api.listAgentRules());
      setDirty(false);
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    load();
  }, []);

  const updateRule = (id: string, patch: Partial<AgentRule>) => {
    setRules((prev) => prev.map((r) => (r.id === id ? { ...r, ...patch } : r)));
    setDirty(true);
  };

  const handleAddRule = () => {
    const newRule: AgentRule = {
      id: `rule-${Date.now().toString(36)}`,
      name: "Quy tắc mới",
      scope: "general",
      enabled: true,
      content: "- Nhập hướng dẫn chi tiết cho Agent tại đây...",
    };
    setRules((prev) => [...prev, newRule]);
    setDirty(true);
    setStatusMsg(null);
  };

  const handleDeleteRule = async (id: string) => {
    const target = rules.find((r) => r.id === id);
    if (!(await confirmAction(`Xóa quy tắc "${target?.name ?? id}"?`))) return;
    setRules((prev) => prev.filter((r) => r.id !== id));
    setDirty(true);
    setStatusMsg(null);
  };

  const handleSave = async () => {
    setSaving(true);
    setError(null);
    setStatusMsg(null);
    try {
      await api.saveAgentRules(rules);
      setDirty(false);
      setStatusMsg("Đã lưu bộ quy tắc chỉ dẫn Agent.");
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const handleReset = async () => {
    if (
      !(await confirmAction(
        "Khôi phục bộ quy tắc mặc định? Mọi quy tắc tùy chỉnh hiện tại sẽ bị thay thế.",
      ))
    ) {
      return;
    }
    setSaving(true);
    setError(null);
    setStatusMsg(null);
    try {
      const defaults = await api.resetAgentRules();
      setRules(defaults);
      setDirty(false);
      setStatusMsg("Đã khôi phục bộ quy tắc chuẩn mặc định.");
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div>
      <div className="page-header">
        <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
          <h1>Quy tắc chỉ dẫn Agent (Agent Rules)</h1>
          {dirty && <span className="badge warn">Chưa lưu thay đổi</span>}
        </div>
        <div className="toolbar">
          <button onClick={handleAddRule}>+ Thêm quy tắc</button>
          <button className="warn" disabled={saving} onClick={handleReset}>
            Khôi phục mặc định
          </button>
          <button className="primary" disabled={saving} onClick={handleSave}>
            {saving ? "Đang lưu..." : "Lưu quy tắc"}
          </button>
        </div>
      </div>

      <p style={{ color: "var(--muted)", marginTop: 0 }}>
        Các quy tắc đang bật sẽ được tự động đưa vào hướng dẫn hệ thống của Agent theo đúng công cụ
        đang dùng (Word, Excel/Grid, Slide/Deck, Email, CAD...).
      </p>

      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}
      {statusMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {statusMsg}
        </div>
      )}

      <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        {rules.map((r) => (
          <div key={r.id} className="card">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: 10,
                flexWrap: "wrap",
                marginBottom: 10,
              }}
            >
              <label htmlFor={`agent-rule-enabled-${r.id}`} style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 600 }}>
                <input
                  id={`agent-rule-enabled-${r.id}`}
                  type="checkbox"
                  checked={r.enabled}
                  onChange={(e) => updateRule(r.id, { enabled: e.target.checked })}
                />
                Áp dụng quy tắc này
              </label>
              <div style={{ display: "flex", gap: 8, alignItems: "center", flex: 1, minWidth: 260 }}>
                <input
                  type="text"
                  value={r.name}
                  onChange={(e) => updateRule(r.id, { name: e.target.value })}
                  placeholder="Tên quy tắc"
                />
                <select
                  style={{ width: 220 }}
                  value={r.scope}
                  onChange={(e) => updateRule(r.id, { scope: e.target.value })}
                >
                  {SCOPES.map((s) => (
                    <option key={s.value} value={s.value}>
                      {s.label}
                    </option>
                  ))}
                </select>
                <button className="danger" onClick={() => void handleDeleteRule(r.id)}>
                  Xóa
                </button>
              </div>
            </div>
            <textarea
              rows={5}
              value={r.content}
              onChange={(e) => updateRule(r.id, { content: e.target.value })}
              placeholder="Nhập hướng dẫn định dạng, văn phong, công thức, nhận diện thương hiệu..."
            />
          </div>
        ))}
      </div>
    </div>
  );
}
