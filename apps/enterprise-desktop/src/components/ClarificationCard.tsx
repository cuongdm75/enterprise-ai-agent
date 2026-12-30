import { useEffect, useMemo, useState } from "react";
import {
  api,
  ClarificationQuestion,
  ClarificationRecord,
  Job,
} from "../api";

export interface ClarificationCardProps {
  record: ClarificationRecord;
  busy?: boolean;
  onSubmitted?: (job: Job, usedDefaults: boolean) => void;
  onSubmit?: (
    jobId: string,
    answers: Record<string, unknown>,
    useDefaults: boolean,
    freeText?: string,
  ) => Promise<Job | void>;
  onDismiss?: () => void;
}

function formatDefaultLabel(q: ClarificationQuestion): string | null {
  if (q.default === undefined || q.default === null) return null;
  if (q.input_type === "boolean") {
    return q.default ? "Có" : "Không";
  }
  if (q.input_type === "select" && q.options?.length) {
    const matched = q.options.find((opt) => opt.value === String(q.default));
    return matched ? matched.label : String(q.default);
  }
  if (q.input_type === "multi_select" && Array.isArray(q.default)) {
    const labels = q.default.map((val) => {
      const matched = q.options?.find((opt) => opt.value === String(val));
      return matched ? matched.label : String(val);
    });
    return labels.join(", ");
  }
  if (q.input_type === "number" && q.validation?.unit) {
    return `${String(q.default)} ${q.validation.unit}`;
  }
  return String(q.default);
}

function buildInitialDraft(
  questions: ClarificationQuestion[],
  existingAnswers?: Record<string, unknown> | null,
): Record<string, unknown> {
  const next: Record<string, unknown> = {};
  for (const q of questions) {
    if (existingAnswers && q.id in existingAnswers) {
      next[q.id] = existingAnswers[q.id];
      continue;
    }
    if (q.default !== undefined && q.default !== null) {
      next[q.id] =
        q.input_type === "multi_select" && Array.isArray(q.default)
          ? [...q.default]
          : q.default;
      continue;
    }
    switch (q.input_type) {
      case "multi_select":
        next[q.id] = [];
        break;
      case "boolean":
        next[q.id] = false;
        break;
      case "number":
        next[q.id] = "";
        break;
      default:
        next[q.id] = "";
        break;
    }
  }
  return next;
}

function buildDefaultAnswers(
  questions: ClarificationQuestion[],
): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const q of questions) {
    if (q.default !== undefined && q.default !== null) {
      out[q.id] =
        q.input_type === "multi_select" && Array.isArray(q.default)
          ? [...q.default]
          : q.default;
    }
  }
  return out;
}

function isValueEmpty(q: ClarificationQuestion, val: unknown): boolean {
  if (val === undefined || val === null) return true;
  if (q.input_type === "multi_select") {
    return !Array.isArray(val) || val.length === 0;
  }
  if (q.input_type === "boolean") {
    return typeof val !== "boolean";
  }
  if (q.input_type === "number") {
    return val === "" || Number.isNaN(Number(val));
  }
  return String(val).trim().length === 0;
}

function formatAnswerDisplay(q: ClarificationQuestion, val: unknown): string {
  if (val === undefined || val === null || val === "") return "—";
  if (q.input_type === "boolean") return val ? "Có" : "Không";
  if (q.input_type === "select" && q.options?.length) {
    return q.options.find((o) => o.value === String(val))?.label ?? String(val);
  }
  if (q.input_type === "multi_select" && Array.isArray(val)) {
    return val
      .map(
        (v) => q.options?.find((o) => o.value === String(v))?.label ?? String(v),
      )
      .join(", ");
  }
  if (q.input_type === "number" && q.validation?.unit) {
    return `${String(val)} ${q.validation.unit}`;
  }
  return String(val);
}

export default function ClarificationCard({
  record,
  busy = false,
  onSubmitted,
  onSubmit,
  onDismiss,
}: ClarificationCardProps) {
  const [draft, setDraft] = useState<Record<string, unknown>>(() =>
    buildInitialDraft(record.questions, record.answers),
  );
  const [freeText, setFreeText] = useState("");
  const [submitting, setSubmitting] = useState<"confirm" | "defaults" | null>(
    null,
  );
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setDraft(buildInitialDraft(record.questions, record.answers));
    setFreeText("");
    setError(null);
    setSubmitting(null);
  }, [record.id, record.questions, record.answers]);

  const isPending = record.status === "pending";
  const isBusy = busy || submitting !== null;

  const statusMeta = useMemo(() => {
    switch (record.status) {
      case "answered":
        return { label: "Đã xác nhận", cls: "ok" };
      case "skipped_defaults":
        return { label: "Đã dùng mặc định", cls: "ok" };
      case "superseded":
        return { label: "Đã thay thế", cls: "" };
      default:
        return { label: `Chờ trả lời · Vòng ${record.round_no}`, cls: "warn" };
    }
  }, [record.status, record.round_no]);

  const setAnswer = (id: string, value: unknown) => {
    setError(null);
    setDraft((prev) => ({ ...prev, [id]: value }));
  };

  const toggleMultiOption = (id: string, optionValue: string) => {
    setError(null);
    setDraft((prev) => {
      const current = Array.isArray(prev[id])
        ? (prev[id] as string[])
        : [];
      const exists = current.includes(optionValue);
      return {
        ...prev,
        [id]: exists
          ? current.filter((item) => item !== optionValue)
          : [...current, optionValue],
      };
    });
  };

  const normalizeAndValidate = (): Record<string, unknown> | null => {
    const payload: Record<string, unknown> = {};
    for (const q of record.questions) {
      const raw = draft[q.id];
      if (isValueEmpty(q, raw)) {
        if (q.required) {
          setError(`Vui lòng trả lời câu hỏi bắt buộc: "${q.prompt}"`);
          return null;
        }
        continue;
      }
      if (q.input_type === "number") {
        const num = Number(raw);
        if (!Number.isFinite(num)) {
          setError(`Giá trị số không hợp lệ cho "${q.prompt}"`);
          return null;
        }
        if (
          q.validation?.min !== undefined &&
          q.validation?.min !== null &&
          num < q.validation.min
        ) {
          setError(
            `"${q.prompt}" phải lớn hơn hoặc bằng ${q.validation.min}${
              q.validation.unit ? ` ${q.validation.unit}` : ""
            }.`,
          );
          return null;
        }
        if (
          q.validation?.max !== undefined &&
          q.validation?.max !== null &&
          num > q.validation.max
        ) {
          setError(
            `"${q.prompt}" phải nhỏ hơn hoặc bằng ${q.validation.max}${
              q.validation.unit ? ` ${q.validation.unit}` : ""
            }.`,
          );
          return null;
        }
        payload[q.id] = num;
      } else if (q.input_type === "text" || q.input_type === "file_path") {
        payload[q.id] = String(raw).trim();
      } else {
        payload[q.id] = raw;
      }
    }
    return payload;
  };

  const submitPayload = async (
    answers: Record<string, unknown>,
    useDefaults: boolean,
  ) => {
    if (isBusy) return;
    setSubmitting(useDefaults ? "defaults" : "confirm");
    setError(null);
    const trimmedNote = freeText.trim() || undefined;
    try {
      const job = onSubmit
        ? await onSubmit(record.job_id, answers, useDefaults, trimmedNote)
        : await api.submitClarification(
            record.job_id,
            answers,
            useDefaults,
            trimmedNote,
          );
      if (job) {
        onSubmitted?.(job, useDefaults);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setSubmitting(null);
    }
  };

  const handleConfirm = async () => {
    const payload = normalizeAndValidate();
    if (!payload) return;
    await submitPayload(payload, false);
  };

  const handleUseDefaults = async () => {
    const defaults = buildDefaultAnswers(record.questions);
    await submitPayload(defaults, true);
  };

  return (
    <div
      className="clarification-card"
      role="region"
      aria-label="Làm rõ yêu cầu"
      style={{
        background: "var(--surface)",
        border: `1px solid ${isPending ? "var(--primary-ring)" : "var(--border)"}`,
        borderRadius: "var(--radius)",
        padding: "14px 16px",
        margin: "8px 0",
        boxShadow: "var(--shadow-sm)",
        display: "flex",
        flexDirection: "column",
        gap: 12,
      }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
          flexWrap: "wrap",
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          <span
            style={{
              fontWeight: 600,
              fontSize: 13.5,
              color: "var(--text)",
            }}
          >
            Làm rõ thông tin trước khi thực hiện
          </span>
          {record.domain && (
            <span className="badge primary" style={{ fontSize: 11.5 }}>
              {record.domain}
            </span>
          )}
        </div>
        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
          <span className={`badge ${statusMeta.cls}`}>{statusMeta.label}</span>
          {onDismiss && (
            <button
              type="button"
              onClick={onDismiss}
              disabled={isBusy}
              title="Ẩn thẻ hỏi lại (không hủy hay hoàn tác công việc)"
              aria-label="Ẩn thẻ làm rõ"
              style={{
                padding: "2px 8px",
                fontSize: 12,
                color: "var(--muted)",
                background: "transparent",
                border: "1px solid transparent",
                boxShadow: "none",
              }}
            >
              Ẩn
            </button>
          )}
        </div>
      </div>

      {record.reason && (
        <div style={{ fontSize: 13, color: "var(--text-secondary)", lineHeight: 1.45 }}>
          {record.reason}
        </div>
      )}

      {!isPending ? (
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 6,
            padding: "8px 10px",
            borderRadius: "var(--radius-sm)",
            background: "var(--surface-alt)",
            border: "1px solid var(--border)",
          }}
        >
          {record.questions.map((q) => {
            const answerVal = record.answers?.[q.id] ?? q.default;
            return (
              <div
                key={q.id}
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  gap: 12,
                  fontSize: 12.5,
                }}
              >
                <span style={{ color: "var(--muted)" }}>{q.prompt}</span>
                <strong style={{ color: "var(--text)", textAlign: "right" }}>
                  {formatAnswerDisplay(q, answerVal)}
                </strong>
              </div>
            );
          })}
        </div>
      ) : (
        <>
          <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            {record.questions.map((q, idx) => {
              const defaultLabel = formatDefaultLabel(q);
              const val = draft[q.id];
              return (
                <div
                  key={q.id}
                  style={{
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                    padding: "10px 12px",
                    borderRadius: "var(--radius-sm)",
                    background: "var(--surface-alt)",
                    border: "1px solid var(--border)",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      alignItems: "flex-start",
                      justifyContent: "space-between",
                      gap: 8,
                      flexWrap: "wrap",
                    }}
                  >
                    <label
                      htmlFor={`clarify-${record.id}-${q.id}`}
                      style={{
                        fontSize: 13,
                        fontWeight: 600,
                        color: "var(--text)",
                      }}
                    >
                      {idx + 1}. {q.prompt}
                      {q.required && (
                        <span
                          aria-hidden="true"
                          style={{ color: "var(--danger)", marginLeft: 3 }}
                        >
                          *
                        </span>
                      )}
                    </label>
                    {defaultLabel !== null && (
                      <span
                        className="badge"
                        style={{
                          fontSize: 11,
                          background: "var(--primary-soft)",
                          color: "var(--primary)",
                          border: "1px solid var(--primary-ring)",
                        }}
                      >
                        Mặc định: {defaultLabel}
                      </span>
                    )}
                  </div>

                  {q.rationale && (
                    <div style={{ fontSize: 12, color: "var(--muted)" }}>
                      {q.rationale}
                    </div>
                  )}

                  {q.input_type === "select" && (
                    <div
                      role="radiogroup"
                      aria-label={q.prompt}
                      style={{ display: "flex", flexWrap: "wrap", gap: 6 }}
                    >
                      {(q.options ?? []).map((opt) => {
                        const selected = String(val ?? "") === opt.value;
                        return (
                          <button
                            key={opt.value}
                            type="button"
                            role="radio"
                            aria-checked={selected}
                            disabled={isBusy}
                            onClick={() => setAnswer(q.id, opt.value)}
                            title={opt.description ?? undefined}
                            style={{
                              padding: "6px 12px",
                              fontSize: 12.5,
                              borderRadius: 999,
                              background: selected
                                ? "var(--primary-soft)"
                                : "var(--surface)",
                              color: selected
                                ? "var(--primary)"
                                : "var(--text-secondary)",
                              borderColor: selected
                                ? "var(--primary)"
                                : "var(--border-strong)",
                              fontWeight: selected ? 600 : 500,
                            }}
                          >
                            {opt.label}
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {q.input_type === "multi_select" && (
                    <div
                      role="group"
                      aria-label={q.prompt}
                      style={{ display: "flex", flexWrap: "wrap", gap: 6 }}
                    >
                      {(q.options ?? []).map((opt) => {
                        const selected =
                          Array.isArray(val) && val.includes(opt.value);
                        return (
                          <button
                            key={opt.value}
                            type="button"
                            aria-pressed={selected}
                            disabled={isBusy}
                            onClick={() => toggleMultiOption(q.id, opt.value)}
                            title={opt.description ?? undefined}
                            style={{
                              padding: "6px 12px",
                              fontSize: 12.5,
                              borderRadius: 999,
                              background: selected
                                ? "var(--primary-soft)"
                                : "var(--surface)",
                              color: selected
                                ? "var(--primary)"
                                : "var(--text-secondary)",
                              borderColor: selected
                                ? "var(--primary)"
                                : "var(--border-strong)",
                              fontWeight: selected ? 600 : 500,
                            }}
                          >
                            {selected ? "✓ " : ""}
                            {opt.label}
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {q.input_type === "number" && (
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 8,
                        flexWrap: "wrap",
                      }}
                    >
                      <input
                        id={`clarify-${record.id}-${q.id}`}
                        type="number"
                        value={val === undefined || val === null ? "" : String(val)}
                        min={q.validation?.min ?? undefined}
                        max={q.validation?.max ?? undefined}
                        step="any"
                        disabled={isBusy}
                        onChange={(e) => setAnswer(q.id, e.target.value)}
                        style={{
                          width: 150,
                          padding: "6px 10px",
                          borderRadius: "var(--radius-sm)",
                          border: "1px solid var(--border-strong)",
                          background: "var(--surface)",
                          color: "var(--text)",
                          fontSize: 13,
                        }}
                      />
                      {q.validation?.unit && (
                        <span style={{ fontSize: 12.5, color: "var(--muted)" }}>
                          {q.validation.unit}
                        </span>
                      )}
                      {(q.validation?.min != null || q.validation?.max != null) && (
                        <span style={{ fontSize: 11.5, color: "var(--muted-light)" }}>
                          ({q.validation?.min != null ? `min ${q.validation.min}` : ""}
                          {q.validation?.min != null && q.validation?.max != null
                            ? " – "
                            : ""}
                          {q.validation?.max != null ? `max ${q.validation.max}` : ""})
                        </span>
                      )}
                    </div>
                  )}

                  {q.input_type === "boolean" && (
                    <div
                      role="radiogroup"
                      aria-label={q.prompt}
                      style={{ display: "inline-flex", gap: 6 }}
                    >
                      {[
                        { value: true, label: "Có" },
                        { value: false, label: "Không" },
                      ].map((opt) => {
                        const selected = val === opt.value;
                        return (
                          <button
                            key={String(opt.value)}
                            type="button"
                            role="radio"
                            aria-checked={selected}
                            disabled={isBusy}
                            onClick={() => setAnswer(q.id, opt.value)}
                            style={{
                              padding: "6px 16px",
                              fontSize: 12.5,
                              borderRadius: 999,
                              background: selected
                                ? "var(--primary-soft)"
                                : "var(--surface)",
                              color: selected
                                ? "var(--primary)"
                                : "var(--text-secondary)",
                              borderColor: selected
                                ? "var(--primary)"
                                : "var(--border-strong)",
                              fontWeight: selected ? 600 : 500,
                            }}
                          >
                            {opt.label}
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {q.input_type === "text" && (
                    <input
                      id={`clarify-${record.id}-${q.id}`}
                      type="text"
                      value={val === undefined || val === null ? "" : String(val)}
                      disabled={isBusy}
                      placeholder="Nhập câu trả lời..."
                      onChange={(e) => setAnswer(q.id, e.target.value)}
                      style={{
                        width: "100%",
                        padding: "7px 10px",
                        borderRadius: "var(--radius-sm)",
                        border: "1px solid var(--border-strong)",
                        background: "var(--surface)",
                        color: "var(--text)",
                        fontSize: 13,
                      }}
                    />
                  )}

                  {q.input_type === "file_path" && (
                    <input
                      id={`clarify-${record.id}-${q.id}`}
                      type="text"
                      value={val === undefined || val === null ? "" : String(val)}
                      disabled={isBusy}
                      placeholder="VD: D:\EAA\projects\nha-8x24\floorplan.dxf"
                      onChange={(e) => setAnswer(q.id, e.target.value)}
                      style={{
                        width: "100%",
                        padding: "7px 10px",
                        borderRadius: "var(--radius-sm)",
                        border: "1px solid var(--border-strong)",
                        background: "var(--surface)",
                        color: "var(--text)",
                        fontSize: 12.5,
                        fontFamily:
                          "Consolas, 'Cascadia Mono', 'Courier New', monospace",
                      }}
                    />
                  )}
                </div>
              );
            })}
          </div>

          <input
            type="text"
            value={freeText}
            disabled={isBusy}
            placeholder="Ghi chú thêm cho Agent (tùy chọn)..."
            onChange={(e) => setFreeText(e.target.value)}
            aria-label="Ghi chú bổ sung"
            style={{
              width: "100%",
              padding: "7px 10px",
              borderRadius: "var(--radius-sm)",
              border: "1px solid var(--border)",
              background: "var(--surface)",
              color: "var(--text)",
              fontSize: 12.5,
            }}
          />

          {error && (
            <div className="alert-box" role="alert">
              {error}
            </div>
          )}

          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "flex-end",
              gap: 8,
              flexWrap: "wrap",
            }}
          >
            <button
              type="button"
              disabled={isBusy}
              onClick={handleUseDefaults}
              style={{
                background: "var(--surface-alt)",
                borderColor: "var(--border-strong)",
                color: "var(--text-secondary)",
                fontSize: 12.5,
              }}
            >
              {submitting === "defaults"
                ? "Đang áp dụng mặc định..."
                : "Bạn tự chọn hợp lý (Dùng mặc định)"}
            </button>
            <button
              type="button"
              disabled={isBusy}
              onClick={handleConfirm}
              style={{
                background: "var(--primary)",
                borderColor: "var(--primary)",
                color: "#fff",
                fontWeight: 600,
                fontSize: 12.5,
              }}
            >
              {submitting === "confirm"
                ? "Đang gửi..."
                : "Xác nhận & Tiếp tục"}
            </button>
          </div>
        </>
      )}
    </div>
  );
}
