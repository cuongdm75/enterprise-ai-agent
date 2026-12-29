import { useCallback, useEffect, useRef, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import { api, BusinessMcpDto, FlowEdge, FlowGraph, FlowNode, FlowNodeKind } from "../api";
import { useDialogA11y } from "../hooks/useDialogA11y";
import { confirmAction } from "../utils/dialog";
import { reportNonFatalError } from "../utils/errorReport";

interface Props {
  initialFlowId?: string | null;
  onFlowStarted?: () => void;
  onDirtyChange?: (dirty: boolean) => void;
}

const PALETTE: {
  kind: FlowNodeKind;
  title: string;
  color: string;
  defaultLabel: string;
  defaultConfig: Record<string, unknown>;
}[] = [
  {
    kind: "trigger",
    title: "1. Trigger",
    color: "#2563eb",
    defaultLabel: "Trigger đầu vào",
    defaultConfig: { trigger_type: "manual", extensions: ["pdf", "txt", "csv"] },
  },
  {
    kind: "knowledge",
    title: "2. Knowledge (SOP)",
    color: "#7c3aed",
    defaultLabel: "Tra cứu SOP",
    defaultConfig: { query: "quy trình xử lý", tag: "SOP" },
  },
  {
    kind: "craft_action",
    title: "3. Craft Action",
    color: "#059669",
    defaultLabel: "Craft App Action",
    defaultConfig: {
      server: "word",
      tool: "word__write_report",
      description: "Thực hiện tác vụ bằng Craft App",
    },
  },
  {
    kind: "business_mcp_action",
    title: "4. Business MCP",
    color: "#d97706",
    defaultLabel: "Business MCP Action",
    defaultConfig: {
      server: "jira",
      tool: "jira__search_issues",
      description: "Gọi công cụ hệ thống nghiệp vụ (ERP/Jira/CRM)",
    },
  },
  {
    kind: "logic_ai",
    title: "5. Logic & AI",
    color: "#0891b2",
    defaultLabel: "Logic / Phân loại AI",
    defaultConfig: { mode: "if_else", description: "Phân loại / rẽ nhánh điều kiện" },
  },
  {
    kind: "human_gate",
    title: "6. Human Gate",
    color: "#dc2626",
    defaultLabel: "Duyệt Human Gate",
    defaultConfig: {
      gate_mode: "approval",
      server: "board",
      description: "Dừng chờ người dùng duyệt trên Control Board",
    },
  },
];

const NODE_W = 196;
const NODE_H = 74;

const BUILTIN_FLOW_IDS = new Set([
  "pdf-grid-word",
  "mail-triage",
  "business-jira-triage",
  "cad-qto",
  "media-brief-review",
  "video-vfx-pipeline",
  "meeting-notes-actions",
  "doc-to-deck",
]);

function nodeColor(kind: FlowNodeKind): string {
  return PALETTE.find((p) => p.kind === kind)?.color ?? "#475569";
}

export default function FlowDesigner({ initialFlowId, onFlowStarted, onDirtyChange }: Props) {
  const [flows, setFlows] = useState<FlowGraph[]>([]);
  const [active, setActive] = useState<FlowGraph | null>(null);
  const [dirty, setDirty] = useState(false);
  const [bizMcps, setBizMcps] = useState<BusinessMcpDto[]>([]);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [selectedEdgeId, setSelectedEdgeId] = useState<string | null>(null);
  const [connectFromId, setConnectFromId] = useState<string | null>(null);
  const [connectTargetSelect, setConnectTargetSelect] = useState<string>("");
  const [connectDrag, setConnectDrag] = useState<{
    sourceId: string;
    x1: number;
    y1: number;
    x2: number;
    y2: number;
  } | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ioModal, setIoModal] = useState<{ mode: "export" | "import"; text: string } | null>(
    null,
  );
  const closeIoModal = useCallback(() => setIoModal(null), []);
  const ioModalRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(ioModal),
    onClose: closeIoModal,
  });
  const [zoom, setZoom] = useState<number>(1);
  const zoomRef = useRef<number>(1);
  const lastFittedFlowKeyRef = useRef<string | null>(null);

  useEffect(() => {
    zoomRef.current = zoom;
  }, [zoom]);

  const dragRef = useRef<{
    nodeId: string;
    startX: number;
    startY: number;
    origX: number;
    origY: number;
  } | null>(null);
  const connectDragRef = useRef<{
    sourceId: string;
    x1: number;
    y1: number;
    startClientX: number;
    startClientY: number;
    moved: boolean;
  } | null>(null);
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const activeIdRef = useRef<string | null>(null);

  useEffect(() => {
    activeIdRef.current = active?.id ?? null;
  }, [active?.id]);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  const connectEdge = useCallback((sourceId: string, targetId: string) => {
    if (!sourceId || !targetId || sourceId === targetId) return;
    let createdEdgeId: string | null = null;
    let edgeLabelMsg: string | null = null;
    setActive((prev) => {
      if (!prev) return prev;
      const exists = prev.edges.some(
        (ed) => ed.source === sourceId && ed.target === targetId,
      );
      if (exists) return prev;
      const edge: FlowEdge = {
        id: `edge_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`,
        source: sourceId,
        target: targetId,
        condition: null,
      };
      const srcLabel = prev.nodes.find((n) => n.id === sourceId)?.label ?? sourceId;
      const dstLabel = prev.nodes.find((n) => n.id === targetId)?.label ?? targetId;
      createdEdgeId = edge.id;
      edgeLabelMsg = `Đã nối "${srcLabel}" → "${dstLabel}".`;
      return { ...prev, edges: [...prev.edges, edge] };
    });
    if (createdEdgeId) {
      setStatusMsg(edgeLabelMsg);
      setSelectedEdgeId(createdEdgeId);
      setSelectedNodeId(null);
      setDirty(true);
    }
    setConnectFromId(null);
  }, []);

  const loadAll = useCallback(async (preferId?: string | null) => {
    try {
      const [list, mcps] = await Promise.all([api.listFlows(), api.listBusinessMcps()]);
      setFlows(list);
      setBizMcps(mcps);
      const targetId = preferId ?? activeIdRef.current;
      const found = list.find((f) => f.id === targetId) ?? list[0] ?? null;
      if (found) {
        setActive(structuredClone(found));
        setDirty(false);
      }
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    void loadAll(initialFlowId);
  }, [initialFlowId, loadAll]);

  const fitCanvasToNodes = useCallback((graph: FlowGraph | null) => {
    const el = canvasRef.current;
    if (!el || !graph || graph.nodes.length === 0) {
      setZoom(1);
      return;
    }
    const maxX = Math.max(...graph.nodes.map((n) => n.x + NODE_W)) + 36;
    const maxY = Math.max(...graph.nodes.map((n) => n.y + NODE_H)) + 36;
    const availW = Math.max(240, el.clientWidth - 16);
    const availH = Math.max(200, el.clientHeight - 16);
    const scaleX = availW / maxX;
    const scaleY = availH / maxY;
    const nextZoom = Math.max(0.55, Math.min(1, Math.floor(Math.min(scaleX, scaleY) * 100) / 100));
    setZoom(nextZoom);
    el.scrollTo({ left: 0, top: 0 });
  }, []);

  useEffect(() => {
    if (!active) return;
    if (lastFittedFlowKeyRef.current === active.id) return;
    lastFittedFlowKeyRef.current = active.id;
    const raf = requestAnimationFrame(() => {
      fitCanvasToNodes(active);
    });
    return () => cancelAnimationFrame(raf);
  }, [active, fitCanvasToNodes]);

  useEffect(() => {
    const onMove = (e: PointerEvent) => {
      const z = zoomRef.current || 1;
      const cd = connectDragRef.current;
      if (cd && canvasRef.current) {
        const dist = Math.hypot(e.clientX - cd.startClientX, e.clientY - cd.startClientY);
        if (dist > 5) {
          cd.moved = true;
        }
        const rect = canvasRef.current.getBoundingClientRect();
        const x2 = (e.clientX - rect.left + canvasRef.current.scrollLeft) / z;
        const y2 = (e.clientY - rect.top + canvasRef.current.scrollTop) / z;
        setConnectDrag({
          sourceId: cd.sourceId,
          x1: cd.x1,
          y1: cd.y1,
          x2,
          y2,
        });
        return;
      }

      const d = dragRef.current;
      if (!d) return;
      const dx = (e.clientX - d.startX) / z;
      const dy = (e.clientY - d.startY) / z;
      setDirty(true);
      setActive((prev) => {
        if (!prev) return prev;
        return {
          ...prev,
          nodes: prev.nodes.map((n) =>
            n.id === d.nodeId
              ? {
                  ...n,
                  x: Math.max(12, Math.round(d.origX + dx)),
                  y: Math.max(12, Math.round(d.origY + dy)),
                }
              : n,
          ),
        };
      });
    };

    const onUp = (e: PointerEvent) => {
      dragRef.current = null;

      const cd = connectDragRef.current;
      if (!cd) return;
      connectDragRef.current = null;
      setConnectDrag(null);

      if (cd.moved) {
        const els = document.elementsFromPoint(e.clientX, e.clientY);
        let targetId: string | null = null;
        for (const el of els) {
          const portAttr = el.getAttribute("data-port-in");
          if (portAttr && portAttr !== cd.sourceId) {
            targetId = portAttr;
            break;
          }
          const nodeAttr = el.getAttribute("data-node-id");
          if (nodeAttr && nodeAttr !== cd.sourceId) {
            targetId = nodeAttr;
            break;
          }
        }
        if (targetId) {
          connectEdge(cd.sourceId, targetId);
        }
      } else {
        setConnectFromId((prev) => (prev === cd.sourceId ? null : cd.sourceId));
      }
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  }, [connectEdge]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Delete" && e.key !== "Backspace") return;
      const tag = (e.target as HTMLElement | null)?.tagName?.toLowerCase();
      if (tag === "input" || tag === "textarea" || tag === "select") return;
      if (selectedEdgeId) {
        setActive((prev) =>
          prev
            ? { ...prev, edges: prev.edges.filter((ed) => ed.id !== selectedEdgeId) }
            : prev,
        );
        setSelectedEdgeId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedEdgeId]);

  const addNode = (kind: FlowNodeKind, x?: number, y?: number) => {
    if (!active) return;
    const spec = PALETTE.find((p) => p.kind === kind)!;
    const idx = active.nodes.length;
    let nx = x;
    let ny = y;
    if (nx === undefined || ny === undefined) {
      const col = idx % 4;
      const row = Math.floor(idx / 4);
      let candidateX = 60 + col * 236;
      let candidateY = 80 + row * 124;
      // Nudge forward if another node occupies a nearby slot so clicked nodes never stack.
      for (let guard = 0; guard < 12; guard += 1) {
        const collides = active.nodes.some(
          (n) => Math.abs(n.x - candidateX) < 160 && Math.abs(n.y - candidateY) < 80,
        );
        if (!collides) break;
        candidateX += 236;
        if (candidateX > 820) {
          candidateX = 60;
          candidateY += 124;
        }
      }
      nx = candidateX;
      ny = candidateY;
    }
    const newNode: FlowNode = {
      id: `${kind}_${Date.now().toString(36)}_${idx + 1}`,
      kind,
      label: spec.defaultLabel,
      x: nx,
      y: ny,
      config: structuredClone(spec.defaultConfig),
    };
    setActive({ ...active, nodes: [...active.nodes, newNode] });
    setSelectedNodeId(newNode.id);
    setSelectedEdgeId(null);
    setDirty(true);
  };

  const handleCanvasDrop = (e: React.DragEvent) => {
    e.preventDefault();
    const kind = e.dataTransfer.getData("application/x-flow-node-kind") as FlowNodeKind;
    if (!kind || !canvasRef.current) return;
    const rect = canvasRef.current.getBoundingClientRect();
    const z = zoomRef.current || 1;
    const x = Math.max(
      12,
      Math.round((e.clientX - rect.left + canvasRef.current.scrollLeft) / z - NODE_W / 2),
    );
    const y = Math.max(
      12,
      Math.round((e.clientY - rect.top + canvasRef.current.scrollTop) / z - NODE_H / 2),
    );
    addNode(kind, x, y);
  };

  const handleInPortClick = (nodeId: string, e: React.MouseEvent) => {
    e.stopPropagation();
    if (connectFromId && connectFromId !== nodeId) {
      connectEdge(connectFromId, nodeId);
    }
  };

  const handleOutPortPointerDown = (node: FlowNode, e: React.PointerEvent) => {
    e.stopPropagation();
    e.preventDefault();
    const x1 = node.x + NODE_W;
    const y1 = node.y + NODE_H / 2;
    connectDragRef.current = {
      sourceId: node.id,
      x1,
      y1,
      startClientX: e.clientX,
      startClientY: e.clientY,
      moved: false,
    };
    setConnectDrag({
      sourceId: node.id,
      x1,
      y1,
      x2: x1,
      y2: y1,
    });
  };

  const handleSave = async () => {
    if (!active) return;
    setError(null);
    setStatusMsg(null);
    try {
      await api.saveFlow(active);
      setDirty(false);
      setStatusMsg(`Đã lưu và kiểm tra DAG thành công (${active.name}).`);
      await loadAll(active.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleNewFlow = () => {
    const id = `custom-flow-${Date.now().toString(36)}`;
    const blank: FlowGraph = {
      id,
      name: "Luồng tự động mới",
      description: "Thiết kế bằng Visual Flow Designer",
      tainted_input: false,
      nodes: [
        {
          id: "start_1",
          kind: "trigger",
          label: "Khởi chạy thủ công",
          x: 60,
          y: 140,
          config: { trigger_type: "manual" },
        },
      ],
      edges: [],
      tool_tiers: {},
    };
    lastFittedFlowKeyRef.current = null;
    setActive(blank);
    setSelectedNodeId("start_1");
    setSelectedEdgeId(null);
    setConnectFromId(null);
    setError(null);
    setStatusMsg("Đã tạo bản nháp luồng mới — hãy thêm node và bấm Lưu.");
  };

  const isBuiltinFlow = Boolean(active && BUILTIN_FLOW_IDS.has(active.id));

  const handleResetOrDelete = async () => {
    if (!active) return;
    const wasBuiltin = BUILTIN_FLOW_IDS.has(active.id);
    const confirmed = await confirmAction(
      wasBuiltin
        ? `Khôi phục luồng "${active.name}" về cấu hình mặc định? Mọi tùy chỉnh chưa sao lưu sẽ bị mất.`
        : `Bạn có chắc chắn muốn xóa vĩnh viễn luồng "${active.name}" không?`,
    );
    if (!confirmed) return;
    setError(null);
    try {
      await api.deleteFlow(active.id);
      lastFittedFlowKeyRef.current = null;
      setStatusMsg(
        wasBuiltin
          ? "Đã khôi phục luồng về cấu hình mặc định."
          : "Đã xóa flow tùy chỉnh.",
      );
      await loadAll(wasBuiltin ? active.id : null);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleRunFlow = async () => {
    if (!active) return;
    setError(null);
    try {
      await api.saveFlow(active);
      setDirty(false);
      const triggerNode = active.nodes.find((n) => n.kind === "trigger");
      const triggerType = String(triggerNode?.config?.trigger_type ?? "");
      const triggerExts = Array.isArray(triggerNode?.config?.extensions)
        ? (triggerNode!.config.extensions as unknown[]).map((x) => String(x)).filter(Boolean)
        : [];
      const needsFile =
        active.id === "pdf-grid-word" ||
        active.id === "cad-qto" ||
        active.id === "media-brief-review" ||
        triggerType === "file_watcher" ||
        triggerExts.length > 0;
      let inputPath: string | undefined;
      if (needsFile) {
        const extensions =
          triggerExts.length > 0
            ? triggerExts
            : ["pdf", "txt", "csv", "dxf", "dwg", "md", "docx", "xlsx"];
        const picked = await open({
          multiple: false,
          filters: [{ name: "Tài liệu / Dữ liệu đầu vào", extensions }],
        });
        if (typeof picked !== "string") return;
        inputPath = picked;
      }
      const jid = await api.startFlow(active.id, inputPath);
      setStatusMsg(`Đã khởi chạy Job ${jid} từ Flow "${active.name}".`);
      if (onFlowStarted) onFlowStarted();
    } catch (e) {
      setError(String(e));
    }
  };

  const handleExport = async (format: "json" | "yaml") => {
    if (!active) return;
    setError(null);
    try {
      await api.saveFlow(active);
      const raw = await api.exportFlow(active.id, format);
      setIoModal({ mode: "export", text: raw });
    } catch (e) {
      setError(String(e));
    }
  };

  const handleSaveExportFile = async () => {
    if (!ioModal || !active) return;
    setError(null);
    const ext = ioModal.text.trimStart().startsWith("{") ? "json" : "yaml";
    const dest = await save({
      defaultPath: `${active.id}.${ext}`,
      filters: [{ name: ext.toUpperCase(), extensions: [ext] }],
    });
    if (dest) {
      try {
        await api.writeFlowExportFile(dest, ioModal.text);
        await navigator.clipboard?.writeText(ioModal.text).catch((err) => {
          reportNonFatalError("FlowDesigner.copyExportClipboard", err);
        });
        setStatusMsg(`Đã lưu Flow ra tệp: ${dest}`);
      } catch (e) {
        setError(String(e));
      }
    }
  };

  const handleImportSubmit = async () => {
    if (!ioModal || !ioModal.text.trim()) return;
    setError(null);
    try {
      const imported = await api.importFlow(ioModal.text);
      setIoModal(null);
      setStatusMsg(`Đã import Flow "${imported.name}".`);
      await loadAll(imported.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const selectedNode = active?.nodes.find((n) => n.id === selectedNodeId) ?? null;
  const selectedEdge = active?.edges.find((e) => e.id === selectedEdgeId) ?? null;
  const availableTargets =
    active && selectedNode ? active.nodes.filter((n) => n.id !== selectedNode.id) : [];

  const svgWidth = Math.max(
    1600,
    ...(active?.nodes.map((n) => n.x + NODE_W + 140) ?? [1600]),
  );
  const svgHeight = Math.max(
    900,
    ...(active?.nodes.map((n) => n.y + NODE_H + 140) ?? [900]),
  );

  const updateSelectedNode = (patch: Partial<FlowNode>) => {
    if (!active || !selectedNode) return;
    setDirty(true);
    setActive({
      ...active,
      nodes: active.nodes.map((n) => (n.id === selectedNode.id ? { ...n, ...patch } : n)),
    });
  };

  const updateNodeConfig = (key: string, val: unknown) => {
    if (!selectedNode) return;
    updateSelectedNode({
      config: { ...selectedNode.config, [key]: val },
    });
  };

  const deleteSelectedNode = () => {
    if (!active || !selectedNode) return;
    setActive({
      ...active,
      nodes: active.nodes.filter((n) => n.id !== selectedNode.id),
      edges: active.edges.filter(
        (e) => e.source !== selectedNode.id && e.target !== selectedNode.id,
      ),
    });
    setSelectedNodeId(null);
  };

  const renderPreviewCurve = () => {
    if (!connectDrag) return null;
    const { x1, y1, x2, y2 } = connectDrag;
    const cx = Math.max(40, Math.abs(x2 - x1) * 0.5);
    const d = `M ${x1} ${y1} C ${x1 + cx} ${y1}, ${x2 - cx} ${y2}, ${x2} ${y2}`;
    return (
      <path
        d={d}
        fill="none"
        stroke="#2563eb"
        strokeWidth={2.5}
        strokeDasharray="6 4"
        markerEnd="url(#flow-arrow)"
      />
    );
  };

  return (
    <div>
      <div className="page-header">
        <h1>Visual Flow Designer (Kéo-thả DAG)</h1>
        <div className="toolbar">
          <select
            className="flow-select"
            aria-label="Chọn Flow"
            title={active ? `${active.name} (${active.id})` : ""}
            value={active?.id ?? ""}
            onChange={(e) => {
              const found = flows.find((f) => f.id === e.target.value);
              if (found) {
                lastFittedFlowKeyRef.current = null;
                setActive(structuredClone(found));
                setSelectedNodeId(null);
                setSelectedEdgeId(null);
                setConnectFromId(null);
              }
            }}
          >
            {flows.map((f) => (
              <option key={f.id} value={f.id}>
                {f.name}
              </option>
            ))}
          </select>
          <button onClick={handleNewFlow}>+ Flow mới</button>
          <button className="primary" onClick={handleSave}>
            Lưu Flow
          </button>
          <button onClick={handleRunFlow}>Chạy Flow</button>
          <button onClick={() => handleExport("json")}>Export JSON</button>
          <button onClick={() => handleExport("yaml")}>Export YAML</button>
          <button onClick={() => setIoModal({ mode: "import", text: "" })}>Import</button>
          <button
            className={isBuiltinFlow ? "warn" : "danger"}
            title={
              isBuiltinFlow
                ? "Khôi phục luồng mẫu về cấu hình mặc định ban đầu"
                : "Xóa vĩnh viễn luồng tùy chỉnh này"
            }
            onClick={handleResetOrDelete}
          >
            {isBuiltinFlow ? "Khôi phục mặc định" : "Xóa flow"}
          </button>
        </div>
      </div>

      {error && (
        <div className="alert-box" style={{ marginBottom: 10 }}>
          {error}
        </div>
      )}
      {statusMsg && (
        <div className="warn-box" style={{ marginBottom: 10 }}>
          {statusMsg}
        </div>
      )}

      <div className="flow-workspace">
        {/* Left Node Palette */}
        <div className="flow-palette card">
          <div className="section-title">6 Nhóm Node (Kéo hoặc Bấm)</div>
          {PALETTE.map((item) => (
            <div
              key={item.kind}
              className="palette-item"
              draggable
              onDragStart={(e) => e.dataTransfer.setData("application/x-flow-node-kind", item.kind)}
              onClick={() => addNode(item.kind)}
              style={{ borderLeft: `4px solid ${item.color}` }}
            >
              <div style={{ fontWeight: 600, fontSize: 13 }}>{item.title}</div>
              <div style={{ fontSize: 11, color: "var(--muted)" }}>{item.defaultLabel}</div>
            </div>
          ))}
          <div className="flow-palette-hint">
            <strong>Nối dây:</strong> Kéo từ chấm phải (●) của node nguồn sang node đích, hoặc bấm
            chấm phải (●) rồi bấm vào cổng vào (○) / node đích.
          </div>
          {connectFromId && (
            <div className="warn-box" style={{ marginTop: 8, fontSize: 12 }}>
              Đang nối từ <code>{connectFromId}</code> — bấm cổng vào (○) hoặc thân node đích, hoặc
              bấm lại để hủy.
            </div>
          )}
        </div>

        {/* Center Interactive DAG Canvas */}
        <div className="flow-canvas-wrap">
          <div
            className="flow-canvas-zoom-bar"
            onClick={(e) => e.stopPropagation()}
            onPointerDown={(e) => e.stopPropagation()}
          >
            <button
              type="button"
              title="Thu nhỏ"
              onClick={() => setZoom((z) => Math.max(0.45, Math.round((z - 0.1) * 100) / 100))}
            >
              −
            </button>
            <span className="flow-zoom-label">{Math.round(zoom * 100)}%</span>
            <button
              type="button"
              title="Phóng to"
              onClick={() => setZoom((z) => Math.min(1.5, Math.round((z + 0.1) * 100) / 100))}
            >
              +
            </button>
            <button
              type="button"
              title="Tự căn vừa toàn bộ sơ đồ"
              onClick={() => fitCanvasToNodes(active)}
            >
              Vừa khung
            </button>
          </div>
          <div
            ref={canvasRef}
            className="flow-canvas"
            onDragOver={(e) => e.preventDefault()}
            onDrop={handleCanvasDrop}
            onClick={() => {
              setSelectedNodeId(null);
              setSelectedEdgeId(null);
              setConnectFromId(null);
            }}
          >
            <div
              className="flow-canvas-stage"
              style={{
                width: Math.ceil(svgWidth * zoom),
                height: Math.ceil(svgHeight * zoom),
              }}
            >
              <div
                className="flow-canvas-content"
                style={{
                  width: svgWidth,
                  height: svgHeight,
                  transform: `scale(${zoom})`,
                  transformOrigin: "0 0",
                }}
              >
                <svg className="flow-edges-svg" width={svgWidth} height={svgHeight}>
            <defs>
              <marker
                id="flow-arrow"
                viewBox="0 0 10 10"
                refX="9"
                refY="5"
                markerWidth="7"
                markerHeight="7"
                orient="auto-start-reverse"
              >
                <path d="M 0 1 L 10 5 L 0 9 z" fill="#64748b" />
              </marker>
            </defs>
            {active?.edges.map((ed) => {
              const src = active.nodes.find((n) => n.id === ed.source);
              const dst = active.nodes.find((n) => n.id === ed.target);
              if (!src || !dst) return null;
              const x1 = src.x + NODE_W;
              const y1 = src.y + NODE_H / 2;
              const x2 = dst.x;
              const y2 = dst.y + NODE_H / 2;
              const cx = Math.max(40, Math.abs(x2 - x1) * 0.5);
              const pathD = `M ${x1} ${y1} C ${x1 + cx} ${y1}, ${x2 - cx} ${y2}, ${x2} ${y2}`;
              const isSel = selectedEdgeId === ed.id;
              return (
                <g
                  key={ed.id}
                  onClick={(e) => {
                    e.stopPropagation();
                    setSelectedEdgeId(ed.id);
                    setSelectedNodeId(null);
                  }}
                  style={{ cursor: "pointer" }}
                >
                  <path
                    d={pathD}
                    fill="none"
                    stroke="transparent"
                    strokeWidth={14}
                    style={{ pointerEvents: "stroke" }}
                  />
                  <path
                    d={pathD}
                    fill="none"
                    stroke={isSel ? "#2563eb" : "#64748b"}
                    strokeWidth={isSel ? 3 : 2}
                    markerEnd="url(#flow-arrow)"
                    style={{ pointerEvents: "stroke" }}
                  />
                  {ed.condition && (
                    <text
                      x={(x1 + x2) / 2}
                      y={(y1 + y2) / 2 - 6}
                      textAnchor="middle"
                      fontSize="11"
                      fill="#0f172a"
                    >
                      {ed.condition}
                    </text>
                  )}
                </g>
              );
            })}
            {renderPreviewCurve()}
          </svg>

          {active?.nodes.map((node) => {
            const color = nodeColor(node.kind);
            const isSel = selectedNodeId === node.id;
            const isConnectTarget = Boolean(connectFromId && connectFromId !== node.id);
            return (
              <div
                key={node.id}
                data-node-id={node.id}
                className={`flow-node ${isSel ? "selected" : ""}`}
                style={{ left: node.x, top: node.y, width: NODE_W, minHeight: NODE_H }}
                onPointerDown={(e) => {
                  if ((e.target as HTMLElement).classList.contains("flow-port")) return;
                  if (connectFromId && connectFromId !== node.id) {
                    e.stopPropagation();
                    connectEdge(connectFromId, node.id);
                    return;
                  }
                  e.stopPropagation();
                  setSelectedNodeId(node.id);
                  setSelectedEdgeId(null);
                  setConnectTargetSelect("");
                  dragRef.current = {
                    nodeId: node.id,
                    startX: e.clientX,
                    startY: e.clientY,
                    origX: node.x,
                    origY: node.y,
                  };
                }}
                onClick={(e) => e.stopPropagation()}
              >
                <div className="flow-node-head" style={{ background: color }}>
                  <span>{node.kind}</span>
                  <span>{String(node.config?.server ?? "")}</span>
                </div>
                <div className="flow-node-body">
                  <div style={{ fontWeight: 600, fontSize: 13 }}>{node.label}</div>
                  {typeof node.config?.tool === "string" && node.config.tool && (
                    <div style={{ fontSize: 11, color: "var(--muted)" }}>{node.config.tool}</div>
                  )}
                </div>
                <div
                  data-port-in={node.id}
                  className={`flow-port in ${isConnectTarget ? "connect-target" : ""}`}
                  title="Cổng vào"
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={(e) => handleInPortClick(node.id, e)}
                />
                <div
                  className={`flow-port out ${connectFromId === node.id ? "active" : ""}`}
                  title="Kéo hoặc bấm để nối tới node tiếp theo"
                  onPointerDown={(e) => handleOutPortPointerDown(node, e)}
                  onClick={(e) => e.stopPropagation()}
                />
              </div>
            );
          })}
              </div>
            </div>
          </div>
        </div>

        {/* Right Property Inspector */}
        <div className="flow-inspector card">
          <div className="section-title">Thuộc tính</div>
          {selectedNode ? (
            <div>
              <div className="form-field">
                <label htmlFor="flow-node-label">Nhãn Node</label>
                <input
                  id="flow-node-label"
                  type="text"
                  value={selectedNode.label}
                  onChange={(e) => updateSelectedNode({ label: e.target.value })}
                />
              </div>
              <div className="form-field">
                <label htmlFor="flow-node-description">Mô tả / Lệnh cho AI</label>
                <textarea
                  id="flow-node-description"
                  rows={4}
                  value={String(selectedNode.config.description ?? "")}
                  onChange={(e) => updateNodeConfig("description", e.target.value)}
                />
              </div>

              {availableTargets.length > 0 && (
                <div className="form-field">
                  <label htmlFor="flow-node-connect-target">Nối nhanh tới Node</label>
                  <div style={{ display: "flex", gap: 6 }}>
                    <select
                      id="flow-node-connect-target"
                      value={connectTargetSelect}
                      onChange={(e) => setConnectTargetSelect(e.target.value)}
                    >
                      <option value="">-- Chọn node đích --</option>
                      {availableTargets.map((t) => (
                        <option key={t.id} value={t.id}>
                          {t.label} ({t.id})
                        </option>
                      ))}
                    </select>
                    <button
                      disabled={!connectTargetSelect}
                      onClick={() => {
                        if (connectTargetSelect) {
                          connectEdge(selectedNode.id, connectTargetSelect);
                          setConnectTargetSelect("");
                        }
                      }}
                    >
                      Nối
                    </button>
                  </div>
                </div>
              )}

              {selectedNode.kind === "trigger" && (
                <>
                  <div className="form-field">
                    <label htmlFor="flow-trigger-type">Loại Trigger</label>
                    <select
                      id="flow-trigger-type"
                      value={String(selectedNode.config.trigger_type ?? "manual")}
                      onChange={(e) => updateNodeConfig("trigger_type", e.target.value)}
                    >
                      <option value="manual">Thủ công (Manual)</option>
                      <option value="file_watcher">Theo dõi thư mục (File Watcher)</option>
                      <option value="mail">Email mới (MailCraft)</option>
                      <option value="cron">Định kỳ (Cron)</option>
                    </select>
                  </div>
                  {selectedNode.config.trigger_type === "file_watcher" && (
                    <div className="form-field">
                      <label htmlFor="flow-trigger-folder">Thư mục theo dõi</label>
                      <input
                        id="flow-trigger-folder"
                        type="text"
                        value={String(selectedNode.config.folder ?? "")}
                        onChange={(e) => updateNodeConfig("folder", e.target.value)}
                      />
                    </div>
                  )}
                  {selectedNode.config.trigger_type === "cron" && (
                    <div className="form-field">
                      <label htmlFor="flow-trigger-interval">Chu kỳ (giây)</label>
                      <input
                        id="flow-trigger-interval"
                        type="number"
                        min={10}
                        value={Number(selectedNode.config.interval_secs ?? 3600)}
                        onChange={(e) =>
                          updateNodeConfig("interval_secs", Number(e.target.value) || 60)
                        }
                      />
                    </div>
                  )}
                </>
              )}

              {selectedNode.kind === "knowledge" && (
                <>
                  <div className="form-field">
                    <label htmlFor="flow-knowledge-query">Truy vấn Knowledge</label>
                    <input
                      id="flow-knowledge-query"
                      type="text"
                      value={String(selectedNode.config.query ?? "")}
                      onChange={(e) => updateNodeConfig("query", e.target.value)}
                    />
                  </div>
                  <div className="form-field">
                    <label htmlFor="flow-knowledge-tag">Nhãn phân loại (Tag)</label>
                    <select
                      id="flow-knowledge-tag"
                      value={String(selectedNode.config.tag ?? "SOP")}
                      onChange={(e) => updateNodeConfig("tag", e.target.value)}
                    >
                      <option value="ALL">Tất cả</option>
                      <option value="SOP">SOP</option>
                      <option value="Policy">Policy</option>
                      <option value="Template">Template</option>
                      <option value="Pricing">Pricing</option>
                      <option value="Technical Standard">Technical Standard</option>
                    </select>
                  </div>
                </>
              )}

              {(selectedNode.kind === "craft_action" ||
                selectedNode.kind === "business_mcp_action" ||
                selectedNode.kind === "human_gate") && (
                <>
                  <div className="form-field">
                    <label htmlFor="flow-action-server">MCP Server</label>
                    {selectedNode.kind === "business_mcp_action" && bizMcps.length > 0 ? (
                      <select
                        id="flow-action-server"
                        value={String(selectedNode.config.server ?? "")}
                        onChange={(e) => updateNodeConfig("server", e.target.value)}
                      >
                        {bizMcps.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.displayName} ({m.id})
                          </option>
                        ))}
                        {!bizMcps.some((m) => m.id === String(selectedNode.config.server ?? "")) && (
                          <option value={String(selectedNode.config.server ?? "jira")}>
                            {String(selectedNode.config.server ?? "jira")}
                          </option>
                        )}
                      </select>
                    ) : (
                      <>
                        <input
                          id="flow-action-server"
                          type="text"
                          list="craft-servers-list"
                          value={String(selectedNode.config.server ?? "")}
                          onChange={(e) => updateNodeConfig("server", e.target.value)}
                        />
                        <datalist id="craft-servers-list">
                          {[
                            "pdf",
                            "grid",
                            "word",
                            "mail",
                            "deck",
                            "note",
                            "cad",
                            "solid",
                            "photo",
                            "vector",
                            "fig",
                            "film",
                            "board",
                          ].map((srv) => (
                            <option key={srv} value={srv} />
                          ))}
                        </datalist>
                      </>
                    )}
                  </div>
                  <div className="form-field">
                    <label htmlFor="flow-action-tool">Tool ưu tiên (server__tool)</label>
                    <input
                      id="flow-action-tool"
                      type="text"
                      value={String(selectedNode.config.tool ?? "")}
                      onChange={(e) => updateNodeConfig("tool", e.target.value)}
                    />
                  </div>
                  <div className="form-field">
                    <label htmlFor="flow-action-expected-output">File kết quả kỳ vọng (nếu có)</label>
                    <input
                      id="flow-action-expected-output"
                      type="text"
                      placeholder="VD: quote_report.md"
                      value={String(selectedNode.config.expected_output ?? "")}
                      onChange={(e) => updateNodeConfig("expected_output", e.target.value)}
                    />
                  </div>
                </>
              )}

              <button className="danger" style={{ width: "100%" }} onClick={deleteSelectedNode}>
                Xóa Node này
              </button>
            </div>
          ) : selectedEdge && active ? (
            <div>
              <div className="form-field">
                <label htmlFor="flow-edge-condition">Điều kiện rẽ nhánh (tùy chọn)</label>
                <input
                  id="flow-edge-condition"
                  type="text"
                  placeholder="VD: priority == high"
                  value={selectedEdge.condition ?? ""}
                  onChange={(e) => {
                    const val = e.target.value;
                    setActive({
                      ...active,
                      edges: active.edges.map((ed) =>
                        ed.id === selectedEdge.id ? { ...ed, condition: val || null } : ed,
                      ),
                    });
                  }}
                />
              </div>
              <button
                className="danger"
                style={{ width: "100%" }}
                onClick={() => {
                  setActive({
                    ...active,
                    edges: active.edges.filter((ed) => ed.id !== selectedEdge.id),
                  });
                  setSelectedEdgeId(null);
                }}
              >
                Xóa liên kết này
              </button>
            </div>
          ) : active ? (
            <div>
              <div className="form-field">
                <label htmlFor="flow-name">Tên Flow</label>
                <input
                  id="flow-name"
                  type="text"
                  value={active.name}
                  onChange={(e) => setActive({ ...active, name: e.target.value })}
                />
              </div>
              <div className="form-field">
                <label htmlFor="flow-description">Mô tả</label>
                <textarea
                  id="flow-description"
                  rows={5}
                  value={active.description}
                  onChange={(e) => setActive({ ...active, description: e.target.value })}
                />
              </div>
              <label htmlFor="flow-tainted-input" style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 13 }}>
                <input
                  id="flow-tainted-input"
                  type="checkbox"
                  checked={active.tainted_input}
                  onChange={(e) => setActive({ ...active, tainted_input: e.target.checked })}
                />
                Đánh dấu dữ liệu ngoài (Untrusted Guard)
              </label>
              <div style={{ fontSize: 12, color: "var(--muted)", marginTop: 12 }}>
                Chọn một Node hoặc Đường nối trên canvas để chỉnh sửa chi tiết.
              </div>
            </div>
          ) : null}
        </div>
      </div>

      {ioModal && (
        <div
          className="palette-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="flow-io-modal-title"
          onClick={closeIoModal}
        >
          <div
            ref={ioModalRef}
            className="palette-box"
            style={{ width: "min(680px, 94vw)" }}
            onClick={(e) => e.stopPropagation()}
          >
            <div id="flow-io-modal-title" style={{ fontWeight: 700, marginBottom: 8 }}>
              {ioModal.mode === "export"
                ? "Export Flow (JSON / YAML)"
                : "Import Flow (Dán JSON hoặc YAML)"}
            </div>
            <textarea
              aria-label={ioModal.mode === "export" ? "Nội dung Flow export" : "Nội dung Flow import"}
              rows={14}
              value={ioModal.text}
              onChange={(e) => setIoModal({ ...ioModal, text: e.target.value })}
              style={{ fontFamily: "monospace", fontSize: 12 }}
            />
            <div style={{ display: "flex", gap: 8, justifyContent: "flex-end", marginTop: 10 }}>
              <button onClick={closeIoModal}>Đóng</button>
              {ioModal.mode === "export" ? (
                <button className="primary" onClick={handleSaveExportFile}>
                  Sao chép / Lưu
                </button>
              ) : (
                <button className="primary" onClick={handleImportSubmit}>
                  Import & Lưu
                </button>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
