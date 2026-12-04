import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, KnowledgeHit } from "../api";

const TAGS = ["SOP", "Policy", "Template", "Pricing", "Technical Standard"];

export default function KnowledgePage() {
  const [dir, setDir] = useState("");
  const [indexTag, setIndexTag] = useState("SOP");
  const [indexMsg, setIndexMsg] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [filterTag, setFilterTag] = useState("ALL");
  const [hits, setHits] = useState<KnowledgeHit[]>([]);
  const [error, setError] = useState<string | null>(null);

  const handleBrowse = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setDir(selected);
    }
  };

  const handleIndex = async () => {
    if (!dir.trim()) return;
    setError(null);
    setIndexMsg(null);
    try {
      const count = await api.knowledgeIndexTagged(dir.trim(), indexTag);
      setIndexMsg(`Đã lập chỉ mục ${count} mục tri thức [${indexTag}] từ ${dir.trim()}.`);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleSearch = async () => {
    if (!query.trim()) return;
    setError(null);
    try {
      setHits(
        await api.knowledgeSearchTagged(
          query.trim(),
          filterTag === "ALL" ? undefined : filterTag,
        ),
      );
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div>
      <div className="page-header">
        <h1>Source of Knowledge (Hybrid RAG: FTS5 + Vector)</h1>
      </div>

      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}
      {indexMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {indexMsg}
        </div>
      )}

      <div className="card" style={{ marginBottom: 16 }}>
        <div className="section-title">Lập chỉ mục thư mục tài liệu (.md / .txt) theo Nhãn</div>
        <div style={{ display: "flex", gap: 8 }}>
          <input
            type="text"
            placeholder="Đường dẫn thư mục SOP..."
            value={dir}
            onChange={(e) => setDir(e.target.value)}
          />
          <select
            style={{ width: 180 }}
            value={indexTag}
            onChange={(e) => setIndexTag(e.target.value)}
          >
            {TAGS.map((t) => (
              <option key={t} value={t}>
                {t}
              </option>
            ))}
          </select>
          <button onClick={handleBrowse}>Chọn thư mục</button>
          <button className="primary" onClick={handleIndex}>
            Lập chỉ mục
          </button>
        </div>
      </div>

      <div className="card">
        <div className="section-title">Tìm kiếm kiểm chứng (Hybrid BM25 + Vector)</div>
        <div style={{ display: "flex", gap: 8, marginBottom: 14 }}>
          <input
            type="text"
            placeholder="VD: báo giá, ma trận phân công, dieu phoi may chu..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") handleSearch();
            }}
          />
          <select
            style={{ width: 180 }}
            value={filterTag}
            onChange={(e) => setFilterTag(e.target.value)}
          >
            <option value="ALL">Tất cả nhãn</option>
            {TAGS.map((t) => (
              <option key={t} value={t}>
                {t}
              </option>
            ))}
          </select>
          <button className="primary" onClick={handleSearch}>
            Tìm kiếm
          </button>
        </div>

        {hits.map((h) => (
          <div
            key={h.id}
            style={{
              borderTop: "1px solid var(--border)",
              padding: "10px 0",
            }}
          >
            <div style={{ display: "flex", gap: 6, alignItems: "center", marginBottom: 4 }}>
              <strong>
                {h.file_path} &gt; {h.heading}
              </strong>
              {h.tag && <span className="badge primary">{h.tag}</span>}
              {h.match_source && <span className="badge">{h.match_source}</span>}
            </div>
            <div style={{ fontSize: 13, color: "var(--muted)", whiteSpace: "pre-wrap" }}>
              {h.content}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
