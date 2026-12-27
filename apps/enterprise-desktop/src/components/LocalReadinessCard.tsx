import { useCallback, useEffect, useState } from "react";
import { api, LocalReadinessReportDto, LocalRuntimeStatusKind } from "../api";
import { IconRefresh } from "./Icons";

interface Props {
  compact?: boolean;
  onReportLoaded?: (report: LocalReadinessReportDto) => void;
}

function runtimeStatusMeta(status: LocalRuntimeStatusKind): {
  label: string;
  badgeClass: string;
} {
  switch (status) {
    case "running":
      return { label: "Đang chạy", badgeClass: "ok" };
    case "not_installed":
      return { label: "Chưa cài (tùy chọn)", badgeClass: "" };
    case "not_running":
      return { label: "Chưa bật (tùy chọn)", badgeClass: "" };
  }
}

function formatGpuSummary(report: LocalReadinessReportDto): string {
  if (!report.hardware.gpus || report.hardware.gpus.length === 0) {
    return "GPU tích hợp / chưa xác định";
  }
  return report.hardware.gpus
    .map((g) => {
      const nameHasMemory = /\b\d+(?:\.\d+)?\s*(?:gb|gib|mb|mib)\b/i.test(g.name);
      const mem = g.vramGb !== null && !nameHasMemory ? ` • ${g.vramGb.toFixed(1)} GB` : "";
      const kind = g.isUnifiedMemory
        ? " (Unified)"
        : g.isDiscrete
          ? " (Rời)"
          : " (Tích hợp)";
      return `${g.name}${mem}${kind}`;
    })
    .join(", ");
}

export default function LocalReadinessCard({ compact = false, onReportLoaded }: Props) {
  const [report, setReport] = useState<LocalReadinessReportDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const runProbe = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.probeLocalReadiness();
      setReport(res);
      onReportLoaded?.(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [onReportLoaded]);

  useEffect(() => {
    void runProbe();
  }, [runProbe]);

  return (
    <section
      className={`local-readiness-card${compact ? " compact" : ""}`}
      aria-label="Kiểm tra phần cứng và gợi ý mô hình AI"
    >
      <div className="local-readiness-head">
        <div>
          <div className="local-readiness-title">
            Sẵn sàng chạy Local &amp; Gợi ý Phần cứng
          </div>
          <div className="local-readiness-sub">
            {report
              ? report.preset.label
              : "Đang kiểm tra CPU, RAM, GPU và công cụ AI cục bộ (chỉ nội bộ, không gửi ra ngoài)..."}
          </div>
        </div>
        <button
          type="button"
          className="local-readiness-refresh"
          disabled={loading}
          onClick={() => void runProbe()}
        >
          <IconRefresh size={13} className={loading ? "spin" : undefined} />
          <span>{loading ? "Đang kiểm tra..." : "Kiểm tra lại"}</span>
        </button>
      </div>

      {/* Explicit reassurance that Web LLM ($0) works out of the box without Ollama */}
      <div className="local-web-reassurance">
        <strong>Web LLM ($0) hoạt động bình thường, không cần cài Ollama.</strong>{" "}
        <span>
          Bạn có thể dùng ngay <code>web/gemini-default</code>,{" "}
          <code>web/chatgpt-default</code> hoặc <code>web/claude-default</code> mà không tốn
          RAM máy.
        </span>
      </div>

      {error && (
        <div className="alert-box" style={{ fontSize: 12, padding: "7px 10px" }}>
          Không thể kiểm tra phần cứng cục bộ: {error}
        </div>
      )}

      {report && (
        <>
          <div className={`local-hw-grid${compact ? " compact" : ""}`}>
            <div className="local-hw-item">
              <span className="local-hw-label">CPU</span>
              <strong className="local-hw-val" title={report.hardware.cpuBrand}>
                {report.hardware.cpuBrand} ({report.hardware.logicalCores} luồng)
              </strong>
            </div>
            <div className="local-hw-item">
              <span className="local-hw-label">RAM</span>
              <strong className="local-hw-val">
                {report.hardware.totalRamGb.toFixed(1)} GB
                {report.hardware.availableRamGb !== null
                  ? ` (trống ${report.hardware.availableRamGb.toFixed(1)} GB)`
                  : ""}
              </strong>
            </div>
            <div className="local-hw-item local-hw-item-wide">
              <span className="local-hw-label">GPU</span>
              <strong className="local-hw-val" title={formatGpuSummary(report)}>
                {formatGpuSummary(report)}
              </strong>
            </div>
          </div>

          <div className="local-preset-box">
            <div className="local-preset-row">
              <span className="badge primary">
                {report.preset.recommendedDefaultMode === "web_llm"
                  ? "Khuyên dùng: Web LLM ($0)"
                  : `Gợi ý: ${report.preset.recommendedModelTier}`}
              </span>
              <span className="badge">
                Cục bộ tùy chọn: {report.preset.recommendedModelTier}
              </span>
              <span className="badge">
                num_ctx: {report.preset.recommendedNumCtxMin.toLocaleString()}–
                {report.preset.recommendedNumCtxMax.toLocaleString()}
              </span>
              {report.preset.recommendedVisionTier && (
                <span className="badge ok">
                  Vision: {report.preset.recommendedVisionTier}
                </span>
              )}
            </div>
            <div className="local-preset-rationale">{report.preset.rationale}</div>
          </div>

          <div className="local-runtime-list">
            {report.runtimes.map((rt) => {
              const meta = runtimeStatusMeta(rt.status);
              return (
                <div key={`${rt.kind}-${rt.url}`} className="local-runtime-row">
                  <div className="local-runtime-info">
                    <span className="local-runtime-name">{rt.name}</span>
                    {!compact && <code className="local-runtime-url">{rt.url}</code>}
                    {rt.models.length > 0 && (
                      <span className="local-runtime-models">
                        ({rt.models.length} model:{" "}
                        {rt.models
                          .slice(0, 3)
                          .map((m) => m.name)
                          .join(", ")}
                        {rt.models.length > 3 ? "…" : ""})
                      </span>
                    )}
                  </div>
                  <span className={`badge ${meta.badgeClass}`}>{meta.label}</span>
                </div>
              );
            })}
          </div>

          {!compact && report.runtimes.some((r) => r.models.length > 0) && (
            <div className="local-models-chips">
              {report.runtimes.flatMap((r) =>
                r.models.slice(0, 6).map((m) => (
                  <span
                    key={`${r.kind}-${m.id}`}
                    className="local-model-chip"
                    title={`Nguồn phát hiện tool calling: ${m.toolCallingSource}`}
                  >
                    <code>{m.name}</code>
                    {m.supportsNativeToolCalling && (
                      <span className="badge ok">tools</span>
                    )}
                    {m.defaultNumCtx !== null && (
                      <span className="badge">ctx {m.defaultNumCtx}</span>
                    )}
                  </span>
                )),
              )}
            </div>
          )}

          {report.isLocalModel && report.numCtxWarnings.length > 0 && (
            <div className="local-ctx-warning-stack">
              {report.numCtxWarnings.map((w, idx) => (
                <div
                  key={`${w.scope}-${idx}`}
                  className={`local-ctx-warning${w.severity === "high" ? " high" : ""}`}
                >
                  <strong>
                    {w.scope === "agent_loop" ? "Cảnh báo Agent Loop" : "Cảnh báo Swarm"}:
                  </strong>{" "}
                  {w.message}
                </div>
              ))}
            </div>
          )}
        </>
      )}
    </section>
  );
}
