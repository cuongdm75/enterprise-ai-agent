import { Fragment, ReactNode, useCallback, useEffect, useMemo, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { confirmAction } from "../utils/dialog";
import { reportNonFatalError } from "../utils/errorReport";
import {
  api,
  LlmModelProfile,
  SaveSkillInput,
  SkillDocument,
  SkillFrontmatter,
  SkillImprovementProposal,
} from "../api";
import {
  cloneFrontmatter,
  createEmptyFrontmatter,
  DEFAULT_BODY_TEMPLATE,
  isValidKebabCase,
  parseAndValidateSkillMarkdown,
  parseCsvList,
  QUICK_TOOLS,
  serializeSkillMarkdown,
  toKebabSlug,
} from "../utils/skillMarkdown";

export { serializeSkillMarkdown } from "../utils/skillMarkdown";

type FilterMode = "all" | "enabled" | "disabled";
type EditorMode = "form" | "raw";
type ProposalFilter = "pending" | "all";

interface SkillsPageProps {
  onDirtyChange?: (dirty: boolean) => void;
}

function formatDateTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("vi-VN", {
    hour12: false,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function renderInlineBackticks(text: string): ReactNode {
  if (!text.includes("`")) return text;
  const parts = text.split(/(`[^`]+`)/g);
  return parts.map((part, idx) => {
    if (part.length >= 2 && part.startsWith("`") && part.endsWith("`")) {
      return <code key={idx}>{part.slice(1, -1)}</code>;
    }
    return <Fragment key={idx}>{part}</Fragment>;
  });
}

export default function SkillsPage({ onDirtyChange }: SkillsPageProps) {
  const [skills, setSkills] = useState<SkillDocument[]>([]);
  const [proposals, setProposals] = useState<SkillImprovementProposal[]>([]);
  const [configuredModels, setConfiguredModels] = useState<LlmModelProfile[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [isNewDraft, setIsNewDraft] = useState(false);

  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<FilterMode>("all");
  const [editorMode, setEditorMode] = useState<EditorMode>("form");
  const [proposalFilter, setProposalFilter] = useState<ProposalFilter>("pending");
  const [expandedProposals, setExpandedProposals] = useState<Record<string, boolean>>({});

  const [draftFrontmatter, setDraftFrontmatter] = useState<SkillFrontmatter>(() =>
    createEmptyFrontmatter(),
  );
  const [draftBody, setDraftBody] = useState<string>(DEFAULT_BODY_TEMPLATE);
  const [draftRaw, setDraftRaw] = useState<string>(() =>
    serializeSkillMarkdown(createEmptyFrontmatter(), DEFAULT_BODY_TEMPLATE),
  );
  const [allowedToolsInput, setAllowedToolsInput] = useState<string>("read_file, knowledge_search");
  const [tagsInput, setTagsInput] = useState<string>("enterprise");
  const [dirty, setDirty] = useState(false);

  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [busyProposalId, setBusyProposalId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  const loadSkillIntoEditor = useCallback((skill: SkillDocument) => {
    const fm = cloneFrontmatter(skill.frontmatter);
    const body = skill.body ?? "";
    const raw =
      skill.rawMarkdown && skill.rawMarkdown.trim().length > 0
        ? skill.rawMarkdown
        : serializeSkillMarkdown(fm, body);

    setSelectedId(skill.id);
    setIsNewDraft(false);
    setDraftFrontmatter(fm);
    setDraftBody(body);
    setDraftRaw(raw);
    setAllowedToolsInput((fm.allowedTools ?? []).join(", "));
    setTagsInput((fm.tags ?? []).join(", "));
    setDirty(false);
  }, []);

  const refreshAll = useCallback(
    async (preferSelectId?: string | null) => {
      setError(null);
      try {
        const [skillList, proposalList] = await Promise.all([
          api.listSkills(),
          api.listSkillProposals(),
        ]);
        setSkills(skillList);
        setProposals(proposalList);

        const targetId = preferSelectId !== undefined ? preferSelectId : selectedId;
        if (targetId) {
          const found = skillList.find((s) => s.id === targetId);
          if (found) {
            loadSkillIntoEditor(found);
            return;
          }
        }
        if (skillList.length > 0 && !isNewDraft) {
          loadSkillIntoEditor(skillList[0]);
        } else if (skillList.length === 0 && !isNewDraft) {
          setSelectedId(null);
        }
      } catch (e) {
        setError(String(e));
      } finally {
        setLoading(false);
      }
    },
    [isNewDraft, loadSkillIntoEditor, selectedId],
  );

  useEffect(() => {
    void refreshAll();
    api
      .getSettings()
      .then((s) => {
        if (s.models && s.models.length > 0) {
          setConfiguredModels(s.models.slice(0, 3));
        } else if (s.model && s.model.trim()) {
          setConfiguredModels([
            {
              id: "model-1",
              label: "Model chính",
              model: s.model.trim(),
              provider: null,
              baseUrl: null,
              role: "reasoning",
              strengths: "",
              supportsVision: false,
            },
          ]);
        }
      })
      .catch((err) => {
        reportNonFatalError("SkillsPage.loadConfiguredModels", err);
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const filteredSkills = useMemo(() => {
    const q = search.trim().toLowerCase();
    return skills.filter((s) => {
      if (filter === "enabled" && !s.frontmatter.enabled) return false;
      if (filter === "disabled" && s.frontmatter.enabled) return false;
      if (!q) return true;
      const inName = s.frontmatter.name.toLowerCase().includes(q);
      const inDesc = s.frontmatter.description.toLowerCase().includes(q);
      const inTags = (s.frontmatter.tags ?? []).some((t) => t.toLowerCase().includes(q));
      const inTools = (s.frontmatter.allowedTools ?? []).some((t) => t.toLowerCase().includes(q));
      const inModel = (s.frontmatter.model ?? "").toLowerCase().includes(q);
      return inName || inDesc || inTags || inTools || inModel;
    });
  }, [skills, search, filter]);

  const selectedSkill = useMemo(
    () => (selectedId ? skills.find((s) => s.id === selectedId) ?? null : null),
    [skills, selectedId],
  );

  const rawValidation = useMemo(() => parseAndValidateSkillMarkdown(draftRaw), [draftRaw]);

  const pendingProposalsCount = useMemo(
    () => proposals.filter((p) => p.status === "pending").length,
    [proposals],
  );

  const visibleProposals = useMemo(() => {
    if (proposalFilter === "pending") {
      return proposals.filter((p) => p.status === "pending");
    }
    return proposals;
  }, [proposals, proposalFilter]);

  const syncFromForm = useCallback((nextFm: SkillFrontmatter, nextBody: string) => {
    setDraftFrontmatter(nextFm);
    setDraftBody(nextBody);
    setDraftRaw(serializeSkillMarkdown(nextFm, nextBody));
    setDirty(true);
  }, []);

  const updateFrontmatter = (patch: Partial<SkillFrontmatter>) => {
    const nextFm = { ...draftFrontmatter, ...patch };
    syncFromForm(nextFm, draftBody);
  };

  const handleAllowedToolsTextChange = (text: string) => {
    setAllowedToolsInput(text);
    const parsed = parseCsvList(text);
    updateFrontmatter({ allowedTools: parsed });
  };

  const handleToggleQuickTool = (tool: string) => {
    const exists = draftFrontmatter.allowedTools.includes(tool);
    const next = exists
      ? draftFrontmatter.allowedTools.filter((t) => t !== tool)
      : [...draftFrontmatter.allowedTools, tool];
    setAllowedToolsInput(next.join(", "));
    updateFrontmatter({ allowedTools: next });
  };

  const handleTagsTextChange = (text: string) => {
    setTagsInput(text);
    const parsed = parseCsvList(text);
    updateFrontmatter({ tags: parsed });
  };

  const handleRawChange = (nextRaw: string) => {
    setDraftRaw(nextRaw);
    setDirty(true);
    const check = parseAndValidateSkillMarkdown(nextRaw);
    if (check.parsed) {
      setDraftFrontmatter(check.parsed.frontmatter);
      setDraftBody(check.parsed.body);
      setAllowedToolsInput(check.parsed.frontmatter.allowedTools.join(", "));
      setTagsInput(check.parsed.frontmatter.tags.join(", "));
    }
  };

  const handleSwitchMode = (nextMode: EditorMode) => {
    if (nextMode === editorMode) return;
    setError(null);
    if (nextMode === "raw") {
      setDraftRaw(serializeSkillMarkdown(draftFrontmatter, draftBody));
      setEditorMode("raw");
      return;
    }
    // Switching raw -> form: ensure frontmatter can be parsed cleanly
    const check = parseAndValidateSkillMarkdown(draftRaw);
    if (!check.parsed) {
      setError(
        "Chưa thể chuyển sang Biểu mẫu vì YAML frontmatter thiếu dấu `---` hợp lệ. Hãy sửa phần `---` trước.",
      );
      return;
    }
    setDraftFrontmatter(check.parsed.frontmatter);
    setDraftBody(check.parsed.body);
    setAllowedToolsInput(check.parsed.frontmatter.allowedTools.join(", "));
    setTagsInput(check.parsed.frontmatter.tags.join(", "));
    setEditorMode("form");
  };

  const confirmDiscardIfDirty = async (): Promise<boolean> => {
    if (!dirty) return true;
    return confirmAction(
      "Bạn có thay đổi chưa lưu trong Skill hiện tại. Tiếp tục và bỏ thay đổi?",
    );
  };

  const handleSelectSkill = async (skill: SkillDocument) => {
    if (!isNewDraft && skill.id === selectedId) return;
    if (!(await confirmDiscardIfDirty())) return;
    setError(null);
    setStatusMsg(null);
    try {
      const fresh = await api.getSkill(skill.id);
      loadSkillIntoEditor(fresh);
    } catch {
      loadSkillIntoEditor(skill);
    }
  };

  const handleCreateNew = async () => {
    if (!(await confirmDiscardIfDirty())) return;
    setError(null);
    setStatusMsg(null);
    const fm = createEmptyFrontmatter();
    const raw = serializeSkillMarkdown(fm, DEFAULT_BODY_TEMPLATE);
    setSelectedId(null);
    setIsNewDraft(true);
    setDraftFrontmatter(fm);
    setDraftBody(DEFAULT_BODY_TEMPLATE);
    setDraftRaw(raw);
    setAllowedToolsInput(fm.allowedTools.join(", "));
    setTagsInput(fm.tags.join(", "));
    setDirty(true);
  };

  const handleImport = async () => {
    if (!(await confirmDiscardIfDirty())) return;
    setError(null);
    setStatusMsg(null);
    try {
      const picked = await open({
        multiple: false,
        filters: [{ name: "Markdown Skill", extensions: ["md"] }],
      });
      if (!picked || typeof picked !== "string") return;
      const imported = await api.importSkillFile(picked);
      setStatusMsg(`Đã import Skill "${imported.frontmatter.name}" từ ${picked}.`);
      setIsNewDraft(false);
      await refreshAll(imported.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleResetDefaults = async () => {
    if (
      !(await confirmAction(
        "Khôi phục bộ Claude Skills mặc định? Các Skill mặc định bị sửa/xóa sẽ được tạo lại.",
      ))
    ) {
      return;
    }
    setSaving(true);
    setError(null);
    setStatusMsg(null);
    try {
      const defaults = await api.resetDefaultSkills();
      setSkills(defaults);
      setIsNewDraft(false);
      if (defaults.length > 0) {
        loadSkillIntoEditor(defaults[0]);
      } else {
        setSelectedId(null);
      }
      setStatusMsg(`Đã khôi phục ${defaults.length} Claude Skills mặc định.`);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const handleSave = async () => {
    setError(null);
    setStatusMsg(null);

    let input: SaveSkillInput;
    if (editorMode === "raw") {
      if (!rawValidation.valid) {
        setError(`Frontmatter không hợp lệ: ${rawValidation.errors.join(" ")}`);
        return;
      }
      input = {
        id: isNewDraft ? undefined : selectedId ?? undefined,
        rawMarkdown: draftRaw,
      };
    } else {
      if (!draftFrontmatter.name.trim()) {
        setError("Vui lòng nhập tên Skill (`name`, dạng kebab-case).");
        return;
      }
      if (!draftFrontmatter.description.trim()) {
        setError("Vui lòng nhập mô tả (`description`) để Agent biết khi nào cần kích hoạt Skill.");
        return;
      }
      const cleanFm: SkillFrontmatter = {
        ...draftFrontmatter,
        name: draftFrontmatter.name.trim(),
        description: draftFrontmatter.description.trim(),
        version: (draftFrontmatter.version || "1.0.0").trim(),
        model: draftFrontmatter.model?.trim() ? draftFrontmatter.model.trim() : null,
        argumentHint: draftFrontmatter.argumentHint?.trim()
          ? draftFrontmatter.argumentHint.trim()
          : null,
      };
      input = {
        id: isNewDraft ? undefined : selectedId ?? undefined,
        frontmatter: cleanFm,
        body: draftBody,
      };
    }

    setSaving(true);
    try {
      const saved = await api.saveSkill(input);
      setIsNewDraft(false);
      await refreshAll(saved.id);
      setStatusMsg(`Đã lưu Skill "${saved.frontmatter.name}" (v${saved.frontmatter.version}).`);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const handleCopyMarkdown = async () => {
    setError(null);
    const content =
      editorMode === "raw" ? draftRaw : serializeSkillMarkdown(draftFrontmatter, draftBody);
    try {
      await navigator.clipboard.writeText(content);
      setStatusMsg("Đã sao chép nội dung SKILL.md vào clipboard.");
    } catch (e) {
      setError(`Không thể sao chép clipboard: ${String(e)}`);
    }
  };

  const handleDelete = async () => {
    if (isNewDraft) {
      setIsNewDraft(false);
      if (skills.length > 0) {
        loadSkillIntoEditor(skills[0]);
      } else {
        setSelectedId(null);
      }
      setStatusMsg("Đã hủy bản nháp Skill mới.");
      return;
    }
    if (!selectedId) return;
    const skillName = selectedSkill?.frontmatter.name ?? selectedId;
    if (!(await confirmAction(`Xóa vĩnh viễn Skill "${skillName}"?`))) return;

    setSaving(true);
    setError(null);
    setStatusMsg(null);
    try {
      await api.deleteSkill(selectedId);
      setSelectedId(null);
      await refreshAll(null);
      setStatusMsg(`Đã xóa Skill "${skillName}".`);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  const handleApplyProposal = async (proposal: SkillImprovementProposal) => {
    setBusyProposalId(proposal.id);
    setError(null);
    setStatusMsg(null);
    try {
      const updated = await api.applySkillProposal(proposal.id);
      setIsNewDraft(false);
      await refreshAll(updated.id);
      setStatusMsg(
        `Đã áp dụng đề xuất "${proposal.title}" vào Skill "${updated.frontmatter.name}".`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyProposalId(null);
    }
  };

  const handleDismissProposal = async (proposal: SkillImprovementProposal) => {
    setBusyProposalId(proposal.id);
    setError(null);
    setStatusMsg(null);
    try {
      await api.dismissSkillProposal(proposal.id);
      await refreshAll(selectedId);
      setStatusMsg(`Đã bỏ qua đề xuất "${proposal.title}".`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyProposalId(null);
    }
  };

  const toggleProposalPreview = (id: string) => {
    setExpandedProposals((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const hasActiveEditor = isNewDraft || selectedSkill !== null;

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="page-header" style={{ marginBottom: 0 }}>
        <div>
          <h1>Quản lý Claude Skills (SKILL.md)</h1>
          <div style={{ color: "var(--muted)", fontSize: 13, marginTop: 2 }}>
            Chuẩn Anthropic Claude <code>.md</code> + YAML frontmatter — đồng bộ hai chiều giữa Biểu
            mẫu &amp; Raw Markdown, dùng cho Agent Swarm và Copilot.
          </div>
        </div>
        <div className="toolbar">
          <button onClick={() => void handleCreateNew()}>+ Tạo Skill mới</button>
          <button onClick={() => void handleImport()}>Import SKILL.md</button>
          <button className="warn" disabled={saving} onClick={() => void handleResetDefaults()}>
            Khôi phục mặc định
          </button>
        </div>
      </div>

      {error && <div className="alert-box">{renderInlineBackticks(error)}</div>}
      {statusMsg && (
        <div
          style={{
            padding: "10px 12px",
            borderRadius: 8,
            border: "1px solid #bbf7d0",
            background: "var(--ok-bg)",
            color: "#166534",
            fontWeight: 500,
          }}
        >
          {statusMsg}
        </div>
      )}

      {/* Master-Detail Skill Workspace */}
      <div
        style={{
          display: "grid",
          gridTemplateColumns: "minmax(250px, 310px) minmax(0, 1fr)",
          gap: 14,
          alignItems: "stretch",
          minHeight: 420,
        }}
      >
        {/* Left Master Sidebar */}
        <div
          className="card"
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 10,
            padding: 12,
            minWidth: 0,
            maxHeight: "calc(100vh - 260px)",
            overflow: "hidden",
          }}
        >
          <input
            type="text"
            aria-label="Tìm kiếm skill"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Tìm theo tên, mô tả, tag, tool..."
          />

          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
            }}
          >
            <div className="policy-seg" style={{ width: "100%", display: "flex" }}>
              <button
                className={filter === "all" ? "active" : ""}
                style={{ flex: 1 }}
                onClick={() => setFilter("all")}
              >
                Tất cả ({skills.length})
              </button>
              <button
                className={filter === "enabled" ? "active ok" : ""}
                style={{ flex: 1 }}
                onClick={() => setFilter("enabled")}
              >
                Đang bật
              </button>
              <button
                className={filter === "disabled" ? "active" : ""}
                style={{ flex: 1 }}
                onClick={() => setFilter("disabled")}
              >
                Đã tắt
              </button>
            </div>
          </div>

          <div className="chat-conv-list" style={{ paddingRight: 2 }}>
            {loading && (
              <div style={{ color: "var(--muted)", fontSize: 13, padding: 8 }}>
                Đang tải danh sách Skills...
              </div>
            )}

            {!loading && filteredSkills.length === 0 && (
              <div
                style={{
                  color: "var(--muted)",
                  fontSize: 13,
                  padding: 12,
                  textAlign: "center",
                  border: "1px dashed var(--border)",
                  borderRadius: 8,
                }}
              >
                Không tìm thấy Skill nào phù hợp.
              </div>
            )}

            {filteredSkills.map((skill) => {
              const isSelected = !isNewDraft && selectedId === skill.id;
              const fm = skill.frontmatter;
              const isSkillMd =
                skill.source.toLowerCase().includes("skill.md") ||
                skill.filePath.toLowerCase().endsWith("skill.md");
              const tools = fm.allowedTools ?? [];

              return (
                <div
                  key={skill.id}
                  className={`chat-conv-item ${isSelected ? "active" : ""}`}
                  onClick={() => void handleSelectSkill(skill)}
                  style={{
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                    opacity: fm.enabled ? 1 : 0.78,
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                      gap: 6,
                    }}
                  >
                    <span
                      style={{
                        fontWeight: 700,
                        fontSize: 13,
                        color: "var(--text)",
                        wordBreak: "break-word",
                      }}
                    >
                      {fm.name || skill.id}
                    </span>
                    <div style={{ display: "flex", gap: 4, flexShrink: 0 }}>
                      <span className="badge primary">v{fm.version || "1.0.0"}</span>
                      <span className={`badge ${fm.enabled ? "ok" : ""}`}>
                        {fm.enabled ? "Bật" : "Tắt"}
                      </span>
                    </div>
                  </div>

                  <div style={{ display: "flex", gap: 4, flexWrap: "wrap", alignItems: "center" }}>
                    <span className={`badge ${isSkillMd ? "primary" : ""}`}>
                      {isSkillMd ? "SKILL.md" : ".md"}
                    </span>
                    {skill.source &&
                      skill.source !== "SKILL.md" &&
                      skill.source !== ".md" && (
                        <span className="badge">{skill.source}</span>
                      )}
                    {fm.model && fm.model.trim() && (
                      <span
                        className="badge"
                        style={{
                          background: "#ecfeff",
                          color: "#0e7490",
                          border: "1px solid #a5f3fc",
                        }}
                        title={`Model ưu tiên: ${fm.model}`}
                      >
                        🤖 {fm.model}
                      </span>
                    )}
                    {(fm.tags ?? []).slice(0, 2).map((tag) => (
                      <span key={tag} className="badge">
                        #{tag}
                      </span>
                    ))}
                  </div>

                  <div
                    style={{
                      fontSize: 12,
                      color: "var(--muted)",
                      display: "-webkit-box",
                      WebkitLineClamp: 2,
                      WebkitBoxOrient: "vertical",
                      overflow: "hidden",
                    }}
                  >
                    {fm.description || "Chưa có mô tả."}
                  </div>

                  {tools.length > 0 && (
                    <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                      {tools.slice(0, 4).map((tool) => (
                        <span
                          key={tool}
                          style={{
                            fontSize: 11,
                            padding: "1px 6px",
                            borderRadius: 6,
                            background: "var(--surface)",
                            border: "1px solid var(--border)",
                            color: "#334155",
                            fontFamily: "Consolas, monospace",
                          }}
                        >
                          {tool}
                        </span>
                      ))}
                      {tools.length > 4 && (
                        <span style={{ fontSize: 11, color: "var(--muted)" }}>
                          +{tools.length - 4}
                        </span>
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>

        {/* Right Editor Pane */}
        <div
          className="card"
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 12,
            minWidth: 0,
          }}
        >
          {!hasActiveEditor ? (
            <div
              style={{
                flex: 1,
                display: "flex",
                flexDirection: "column",
                alignItems: "center",
                justifyContent: "center",
                gap: 10,
                color: "var(--muted)",
                padding: 32,
                textAlign: "center",
              }}
            >
              <div style={{ fontWeight: 600, fontSize: 15, color: "var(--text)" }}>
                Chọn một Skill bên trái để xem và chỉnh sửa
              </div>
              <div style={{ fontSize: 13 }}>
                Hoặc tạo mới theo chuẩn Anthropic Claude <code>SKILL.md</code> hay import từ tệp{" "}
                <code>.md</code>.
              </div>
              <div style={{ display: "flex", gap: 8, marginTop: 4 }}>
                <button className="primary" onClick={() => void handleCreateNew()}>
                  + Tạo Skill mới
                </button>
                <button onClick={() => void handleImport()}>Import SKILL.md</button>
              </div>
            </div>
          ) : (
            <>
              {/* Editor Toolbar */}
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 10,
                  flexWrap: "wrap",
                  paddingBottom: 10,
                  borderBottom: "1px solid var(--border)",
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <div className="policy-seg">
                    <button
                      className={editorMode === "form" ? "active" : ""}
                      onClick={() => handleSwitchMode("form")}
                    >
                      Biểu mẫu (Form + Markdown)
                    </button>
                    <button
                      className={editorMode === "raw" ? "active" : ""}
                      onClick={() => handleSwitchMode("raw")}
                    >
                      Raw .md (Claude Frontmatter)
                    </button>
                  </div>
                  {isNewDraft && <span className="badge warn">Bản nháp mới</span>}
                  {dirty && !isNewDraft && <span className="badge warn">Chưa lưu thay đổi</span>}
                </div>

                <div className="toolbar">
                  <button onClick={() => void handleCopyMarkdown()}>Copy SKILL.md</button>
                  <button className="danger" disabled={saving} onClick={() => void handleDelete()}>
                    {isNewDraft ? "Hủy nháp" : "Xóa Skill"}
                  </button>
                  <button
                    className="primary"
                    disabled={saving || (editorMode === "raw" && !rawValidation.valid)}
                    onClick={() => void handleSave()}
                  >
                    {saving ? "Đang lưu..." : "Lưu Skill"}
                  </button>
                </div>
              </div>

              {/* File Path & Metadata Strip */}
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 10,
                  flexWrap: "wrap",
                  fontSize: 12,
                  color: "var(--muted)",
                  background: "var(--surface-alt)",
                  padding: "6px 10px",
                  borderRadius: 8,
                  border: "1px solid var(--border)",
                }}
              >
                <div style={{ wordBreak: "break-all" }}>
                  <strong>Đường dẫn:</strong>{" "}
                  <span style={{ fontFamily: "Consolas, monospace" }}>
                    {isNewDraft
                      ? "(Sẽ lưu vào thư mục Claude Skills khi bấm Lưu Skill)"
                      : selectedSkill?.filePath || "—"}
                  </span>
                </div>
                {selectedSkill && (
                  <div style={{ flexShrink: 0 }}>
                    Cập nhật: {formatDateTime(selectedSkill.updatedAt)}
                  </div>
                )}
              </div>

              {/* Editor Body */}
              {editorMode === "form" ? (
                <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                  <div
                    style={{
                      display: "grid",
                      gridTemplateColumns: "1fr 150px",
                      gap: 10,
                    }}
                  >
                    <div className="form-field" style={{ marginBottom: 0 }}>
                      <label htmlFor="skill-name-input">
                        Tên Skill (<code>name</code> — kebab-case) *
                      </label>
                      <div style={{ display: "flex", gap: 6 }}>
                        <input
                          id="skill-name-input"
                          type="text"
                          value={draftFrontmatter.name}
                          onChange={(e) => updateFrontmatter({ name: e.target.value })}
                          placeholder="vd: bao-cao-tai-chinh"
                        />
                        {draftFrontmatter.name && !isValidKebabCase(draftFrontmatter.name) && (
                          <button
                            type="button"
                            onClick={() =>
                              updateFrontmatter({ name: toKebabSlug(draftFrontmatter.name) })
                            }
                            title="Chuyển sang dạng kebab-case chuẩn"
                            style={{ whiteSpace: "nowrap", fontSize: 12 }}
                          >
                            Chuẩn hóa
                          </button>
                        )}
                      </div>
                      {draftFrontmatter.name && !isValidKebabCase(draftFrontmatter.name) && (
                        <div style={{ fontSize: 11, color: "var(--warn)", marginTop: 3 }}>
                          Khuyến nghị dùng kebab-case chữ thường không dấu (vd:{" "}
                          <code>audit-hop-dong</code>).
                        </div>
                      )}
                    </div>

                    <div className="form-field" style={{ marginBottom: 0 }}>
                      <label htmlFor="skill-version-input">
                        Phiên bản (<code>version</code>)
                      </label>
                      <input
                        id="skill-version-input"
                        type="text"
                        value={draftFrontmatter.version}
                        onChange={(e) => updateFrontmatter({ version: e.target.value })}
                        placeholder="1.0.0"
                      />
                    </div>
                  </div>

                  <div className="form-field" style={{ marginBottom: 0 }}>
                    <label htmlFor="skill-model-select">
                      Model ưu tiên (<code>model</code>)
                    </label>
                    {(() => {
                      const currentModel = (draftFrontmatter.model ?? "").trim();
                      const roleAliases = ["reasoning", "vision", "fast"];
                      const configuredNames = configuredModels
                        .map((m) => m.model.trim())
                        .filter((m, i, arr) => m.length > 0 && arr.indexOf(m) === i);
                      const fallbackPresets =
                        configuredNames.length > 0
                          ? configuredNames
                          : ["gpt-oss:120b", "gemma4:31b", "deepseek-v4.1-flash"];
                      const knownOptions = new Set([...fallbackPresets, ...roleAliases]);
                      const selectValue =
                        currentModel === ""
                          ? ""
                          : knownOptions.has(currentModel)
                            ? currentModel
                            : "__custom__";

                      return (
                        <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                          <div
                            style={{
                              display: "grid",
                              gridTemplateColumns: "1fr 1fr",
                              gap: 8,
                            }}
                          >
                            <select
                              id="skill-model-select"
                              value={selectValue}
                              onChange={(e) => {
                                const val = e.target.value;
                                if (val === "__custom__") return;
                                updateFrontmatter({ model: val ? val : null });
                              }}
                            >
                              <option value="">Mặc định hệ thống</option>
                              {configuredModels
                                .filter((m) => m.model.trim().length > 0)
                                .map((m, idx) => (
                                  <option key={`${m.id}-${idx}`} value={m.model.trim()}>
                                    {m.label ? `${m.label} (${m.model.trim()})` : m.model.trim()} •{" "}
                                    {m.role}
                                  </option>
                                ))}
                              {configuredModels.length === 0 && (
                                <>
                                  <option value="gpt-oss:120b">gpt-oss:120b (reasoning)</option>
                                  <option value="gemma4:31b">gemma4:31b (vision)</option>
                                  <option value="deepseek-v4.1-flash">
                                    deepseek-v4.1-flash (fast)
                                  </option>
                                </>
                              )}
                              <option value="reasoning">Alias vai trò: reasoning</option>
                              <option value="vision">Alias vai trò: vision</option>
                              <option value="fast">Alias vai trò: fast</option>
                              {selectValue === "__custom__" && (
                                <option value="__custom__">Tùy chỉnh: {currentModel}</option>
                              )}
                            </select>

                            <input
                              type="text"
                              aria-label="Tên model tùy chỉnh cho skill"
                              value={draftFrontmatter.model ?? ""}
                              onChange={(e) =>
                                updateFrontmatter({
                                  model: e.target.value ? e.target.value : null,
                                })
                              }
                              placeholder="Mặc định hệ thống (hoặc nhập model / alias)"
                            />
                          </div>

                          <div
                            style={{
                              display: "flex",
                              gap: 5,
                              flexWrap: "wrap",
                              alignItems: "center",
                            }}
                          >
                            <span style={{ fontSize: 11, color: "var(--muted)" }}>Chọn nhanh:</span>
                            <button
                              type="button"
                              onClick={() => updateFrontmatter({ model: null })}
                              style={{
                                padding: "2px 8px",
                                fontSize: 11,
                                borderRadius: 999,
                                background: currentModel === "" ? "#dbeafe" : "var(--surface-alt)",
                                color: currentModel === "" ? "#1e40af" : "var(--muted)",
                                borderColor: currentModel === "" ? "#93c5fd" : "var(--border)",
                              }}
                            >
                              Mặc định hệ thống
                            </button>
                            {fallbackPresets.map((mName) => {
                              const active = currentModel === mName;
                              return (
                                <button
                                  key={mName}
                                  type="button"
                                  onClick={() => updateFrontmatter({ model: mName })}
                                  style={{
                                    padding: "2px 8px",
                                    fontSize: 11,
                                    borderRadius: 999,
                                    fontFamily: "Consolas, monospace",
                                    background: active ? "#ecfeff" : "var(--surface-alt)",
                                    color: active ? "#0e7490" : "var(--text)",
                                    borderColor: active ? "#67e8f9" : "var(--border)",
                                  }}
                                >
                                  🤖 {mName}
                                </button>
                              );
                            })}
                            {roleAliases.map((alias) => {
                              const active = currentModel === alias;
                              return (
                                <button
                                  key={alias}
                                  type="button"
                                  onClick={() => updateFrontmatter({ model: alias })}
                                  style={{
                                    padding: "2px 8px",
                                    fontSize: 11,
                                    borderRadius: 999,
                                    background: active ? "#ede9fe" : "var(--surface-alt)",
                                    color: active ? "#5b21b6" : "var(--muted)",
                                    borderColor: active ? "#c4b5fd" : "var(--border)",
                                  }}
                                >
                                  @{alias}
                                </button>
                              );
                            })}
                          </div>

                          <div style={{ fontSize: 11, color: "var(--muted)" }}>
                            Trường <code>model:</code> trong <code>SKILL.md</code> sẽ ghi đè model
                            mặc định của Orchestrator/Chat mỗi khi Skill này được kích hoạt.
                          </div>
                        </div>
                      );
                    })()}
                  </div>

                  <div className="form-field" style={{ marginBottom: 0 }}>
                    <label htmlFor="skill-description-input">
                      Mô tả kích hoạt (<code>description</code>) *
                    </label>
                    <textarea
                      id="skill-description-input"
                      rows={2}
                      value={draftFrontmatter.description}
                      onChange={(e) => updateFrontmatter({ description: e.target.value })}
                      placeholder="Mô tả rõ tình huống, ngữ cảnh và kết quả để Orchestrator chọn đúng Skill..."
                    />
                  </div>

                  <div
                    style={{
                      display: "grid",
                      gridTemplateColumns: "1fr 1fr",
                      gap: 10,
                    }}
                  >
                    <div className="form-field" style={{ marginBottom: 0 }}>
                      <label htmlFor="skill-tags-input">
                        Thẻ phân loại (<code>tags</code>, phân cách bởi dấu phẩy)
                      </label>
                      <input
                        id="skill-tags-input"
                        type="text"
                        value={tagsInput}
                        onChange={(e) => handleTagsTextChange(e.target.value)}
                        placeholder="word, report, finance"
                      />
                    </div>

                    <div className="form-field" style={{ marginBottom: 0 }}>
                      <label htmlFor="skill-arg-hint-input">
                        Gợi ý tham số (<code>argument-hint</code>)
                      </label>
                      <input
                        id="skill-arg-hint-input"
                        type="text"
                        value={draftFrontmatter.argumentHint ?? ""}
                        onChange={(e) =>
                          updateFrontmatter({
                            argumentHint: e.target.value ? e.target.value : null,
                          })
                        }
                        placeholder="vd: <file-path> [template-name]"
                      />
                    </div>
                  </div>

                  <div className="form-field" style={{ marginBottom: 0 }}>
                    <label htmlFor="skill-allowed-tools-input">
                      Công cụ được phép (<code>allowed-tools</code>, phân cách bởi dấu phẩy)
                    </label>
                    <input
                      id="skill-allowed-tools-input"
                      type="text"
                      value={allowedToolsInput}
                      onChange={(e) => handleAllowedToolsTextChange(e.target.value)}
                      placeholder="Read, Write, knowledge_search, word__*"
                    />
                    <div
                      style={{
                        display: "flex",
                        gap: 6,
                        flexWrap: "wrap",
                        marginTop: 6,
                        alignItems: "center",
                      }}
                    >
                      <span style={{ fontSize: 11, color: "var(--muted)" }}>Chọn nhanh:</span>
                      {QUICK_TOOLS.map((tool) => {
                        const active = draftFrontmatter.allowedTools.includes(tool);
                        return (
                          <button
                            key={tool}
                            type="button"
                            onClick={() => handleToggleQuickTool(tool)}
                            style={{
                              padding: "2px 8px",
                              fontSize: 11,
                              borderRadius: 999,
                              fontFamily: "Consolas, monospace",
                              background: active ? "#dbeafe" : "var(--surface-alt)",
                              color: active ? "#1e40af" : "var(--muted)",
                              borderColor: active ? "#93c5fd" : "var(--border)",
                            }}
                          >
                            {active ? `✓ ${tool}` : `+ ${tool}`}
                          </button>
                        );
                      })}
                    </div>
                  </div>

                  <div
                    style={{
                      display: "flex",
                      gap: 18,
                      flexWrap: "wrap",
                      padding: "8px 12px",
                      background: "var(--surface-alt)",
                      borderRadius: 8,
                      border: "1px solid var(--border)",
                    }}
                  >
                    <label htmlFor="skill-enabled-checkbox" style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 600 }}>
                      <input
                        id="skill-enabled-checkbox"
                        type="checkbox"
                        checked={draftFrontmatter.enabled}
                        onChange={(e) => updateFrontmatter({ enabled: e.target.checked })}
                      />
                      Đang bật (<code>enabled</code>)
                    </label>
                    <label htmlFor="skill-user-invocable-checkbox" style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 500 }}>
                      <input
                        id="skill-user-invocable-checkbox"
                        type="checkbox"
                        checked={draftFrontmatter.userInvocable}
                        onChange={(e) => updateFrontmatter({ userInvocable: e.target.checked })}
                      />
                      Người dùng gọi trực tiếp (<code>user-invocable</code>)
                    </label>
                    <label htmlFor="skill-disable-model-checkbox" style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 500 }}>
                      <input
                        id="skill-disable-model-checkbox"
                        type="checkbox"
                        checked={draftFrontmatter.disableModelInvocation}
                        onChange={(e) =>
                          updateFrontmatter({ disableModelInvocation: e.target.checked })
                        }
                      />
                      Chặn Model tự gọi (<code>disable-model-invocation</code>)
                    </label>
                  </div>

                  <div className="form-field" style={{ marginBottom: 0 }}>
                    <label htmlFor="skill-body-textarea">
                      Nội dung hướng dẫn Markdown (<code>SKILL.md</code> Body)
                    </label>
                    <textarea
                      id="skill-body-textarea"
                      rows={13}
                      value={draftBody}
                      onChange={(e) => syncFromForm(draftFrontmatter, e.target.value)}
                      style={{
                        fontFamily: "Consolas, Monaco, 'Courier New', monospace",
                        fontSize: 13,
                        lineHeight: 1.5,
                      }}
                      placeholder="Nhập hướng dẫn quy trình, ví dụ, tiêu chuẩn kiểm tra cho Agent..."
                    />
                  </div>
                </div>
              ) : (
                <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                  {/* Live Client-side Validation Banner */}
                  {!rawValidation.valid ? (
                    <div className="alert-box">
                      <strong>Lỗi YAML Frontmatter:</strong>
                      <ul style={{ margin: "4px 0 0 18px", padding: 0 }}>
                        {rawValidation.errors.map((err, idx) => (
                          <li key={idx}>{renderInlineBackticks(err)}</li>
                        ))}
                      </ul>
                    </div>
                  ) : rawValidation.warnings.length > 0 ? (
                    <div className="warn-box">
                      <strong>Frontmatter hợp lệ (có lưu ý):</strong>{" "}
                      {renderInlineBackticks(rawValidation.warnings.join(" • "))}
                    </div>
                  ) : (
                    <div
                      style={{
                        padding: "8px 12px",
                        borderRadius: 8,
                        border: "1px solid #bbf7d0",
                        background: "var(--ok-bg)",
                        color: "#166534",
                        fontSize: 13,
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "center",
                      }}
                    >
                      <span>
                        ✓ Frontmatter chuẩn Claude <code>SKILL.md</code> hợp lệ (name:{" "}
                        <strong>{rawValidation.parsed?.frontmatter.name}</strong>)
                      </span>
                      <span className="badge ok">Ready</span>
                    </div>
                  )}

                  <textarea
                    rows={22}
                    aria-label="Nội dung SKILL.md thô"
                    value={draftRaw}
                    onChange={(e) => handleRawChange(e.target.value)}
                    spellCheck={false}
                    style={{
                      fontFamily: "Consolas, Monaco, 'Courier New', monospace",
                      fontSize: 13,
                      lineHeight: 1.55,
                    }}
                    placeholder={"---\nname: my-skill\ndescription: ...\n---\n\n## Hướng dẫn\n"}
                  />
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {/* Bottom Section: Skill-Improver Proposals */}
      <div className="card">
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 10,
            flexWrap: "wrap",
            marginBottom: 12,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <h2 style={{ margin: 0, fontSize: 16 }}>
              Đề xuất cải tiến Skill từ Agent theo dõi (Skill-Improver)
            </h2>
            <span className={`badge ${pendingProposalsCount > 0 ? "warn" : "ok"}`}>
              {pendingProposalsCount} chờ duyệt
            </span>
          </div>

          <div className="policy-seg">
            <button
              className={proposalFilter === "pending" ? "active" : ""}
              onClick={() => setProposalFilter("pending")}
            >
              Chờ duyệt ({pendingProposalsCount})
            </button>
            <button
              className={proposalFilter === "all" ? "active" : ""}
              onClick={() => setProposalFilter("all")}
            >
              Tất cả ({proposals.length})
            </button>
          </div>
        </div>

        {visibleProposals.length === 0 ? (
          <div
            style={{
              padding: 16,
              textAlign: "center",
              color: "var(--muted)",
              background: "var(--surface-alt)",
              borderRadius: 8,
              border: "1px dashed var(--border)",
              fontSize: 13,
            }}
          >
            {proposalFilter === "pending"
              ? "Hiện không có đề xuất cải tiến nào đang chờ duyệt. Agent Skill-Improver sẽ tự động tổng hợp đề xuất sau các phiên Swarm."
              : "Chưa có lịch sử đề xuất cải tiến Skill nào."}
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            {visibleProposals.map((proposal) => {
              const isPending = proposal.status === "pending";
              const isExpanded = !!expandedProposals[proposal.id];
              const isBusy = busyProposalId === proposal.id;
              const statusBadgeClass =
                proposal.status === "applied"
                  ? "ok"
                  : proposal.status === "pending"
                    ? "warn"
                    : "";
              const statusLabel =
                proposal.status === "applied"
                  ? "Đã áp dụng"
                  : proposal.status === "dismissed"
                    ? "Đã bỏ qua"
                    : "Chờ duyệt";

              return (
                <div
                  key={proposal.id}
                  style={{
                    border: "1px solid var(--border)",
                    borderRadius: 8,
                    padding: 12,
                    background: isPending ? "var(--surface)" : "var(--surface-alt)",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "flex-start",
                      gap: 12,
                      flexWrap: "wrap",
                    }}
                  >
                    <div style={{ flex: 1, minWidth: 260 }}>
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 6,
                          flexWrap: "wrap",
                          marginBottom: 4,
                        }}
                      >
                        <span style={{ fontWeight: 700, fontSize: 14 }}>{proposal.title}</span>
                        <span className="badge primary">{proposal.skillName}</span>
                        {proposal.isNewSkill && <span className="badge ok">Skill mới</span>}
                        <span className={`badge ${statusBadgeClass}`}>{statusLabel}</span>
                      </div>

                      <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 6 }}>
                        Swarm: <span style={{ fontFamily: "Consolas, monospace" }}>{proposal.swarmId}</span>{" "}
                        • Tạo lúc: {formatDateTime(proposal.createdAt)}
                        {proposal.decidedAt && ` • Xử lý lúc: ${formatDateTime(proposal.decidedAt)}`}
                      </div>

                      <div style={{ fontSize: 13, marginBottom: 6 }}>
                        <strong>Lý do đề xuất:</strong> {proposal.rationale}
                      </div>

                      {proposal.diffSummary && (
                        <div
                          style={{
                            fontSize: 12,
                            color: "#334155",
                            background: "var(--surface-alt)",
                            border: "1px solid var(--border)",
                            borderRadius: 6,
                            padding: "6px 8px",
                          }}
                        >
                          <strong>Tóm tắt thay đổi:</strong> {proposal.diffSummary}
                        </div>
                      )}
                    </div>

                    <div className="toolbar" style={{ flexShrink: 0 }}>
                      <button onClick={() => toggleProposalPreview(proposal.id)}>
                        {isExpanded ? "Ẩn nội dung đề xuất" : "Xem nội dung đề xuất"}
                      </button>
                      {isPending && (
                        <>
                          <button
                            disabled={isBusy}
                            onClick={() => void handleDismissProposal(proposal)}
                          >
                            Bỏ qua
                          </button>
                          <button
                            className="primary"
                            disabled={isBusy}
                            onClick={() => void handleApplyProposal(proposal)}
                          >
                            {isBusy ? "Đang áp dụng..." : "Áp dụng cải tiến"}
                          </button>
                        </>
                      )}
                    </div>
                  </div>

                  {isExpanded && (
                    <pre
                      style={{
                        marginTop: 10,
                        marginBottom: 0,
                        padding: 10,
                        borderRadius: 8,
                        border: "1px solid var(--border)",
                        background: "#0f172a",
                        color: "#e2e8f0",
                        fontSize: 12,
                        fontFamily: "Consolas, Monaco, 'Courier New', monospace",
                        overflowX: "auto",
                        maxHeight: 280,
                        whiteSpace: "pre-wrap",
                      }}
                    >
                      {proposal.proposedContent}
                    </pre>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
