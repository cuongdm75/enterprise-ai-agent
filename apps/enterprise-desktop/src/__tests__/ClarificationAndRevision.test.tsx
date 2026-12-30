import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ArtifactDto,
  ClarificationRecord,
  DesignProjectRecord,
  DesignRevisionDiff,
  DesignRevisionRecord,
  Job,
} from "../api";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      submitClarification: vi.fn(),
      readArtifactPreview: vi.fn(),
      listDesignProjects: vi.fn(),
      listProjectRevisions: vi.fn(),
      diffProjectRevisions: vi.fn(),
      rollbackProjectRevision: vi.fn(),
    },
  };
});

import { api } from "../api";
import ArtifactPreviewPanel from "../components/ArtifactPreviewPanel";
import ClarificationCard from "../components/ClarificationCard";

const SAMPLE_JOB: Job = {
  id: "job-clarify-1",
  title: "Thiết kế nhà 8x24",
  source: "chat",
  flow_id: null,
  workspace: "D:\\EAA\\projects\\nha-8x24",
  input_path: null,
  status: "executing",
  tainted: false,
  messages_json: "[]",
  active_servers_json: "[]",
  step_count: 1,
  verify_attempts: 0,
  token_in: 100,
  token_out: 40,
  cost_usd: 0.001,
  last_error: null,
  created_at: "2026-12-30T00:00:00Z",
  updated_at: "2026-12-30T00:00:00Z",
};

const SAMPLE_CLARIFICATION: ClarificationRecord = {
  id: "clar-1",
  job_id: "job-clarify-1",
  session_id: "job-clarify-1",
  round_no: 1,
  status: "pending",
  domain: "cad_floorplan",
  reason: "Cần làm rõ bố trí cầu thang và số tầng trước khi xuất DXF.",
  questions: [
    {
      id: "floors",
      prompt: "Số tầng thiết kế?",
      input_type: "select",
      required: true,
      options: [
        { value: "1", label: "1 tầng" },
        { value: "2", label: "2 tầng" },
      ],
      default: "2",
    },
    {
      id: "extras",
      prompt: "Hạng mục bổ sung?",
      input_type: "multi_select",
      required: false,
      options: [
        { value: "skylight", label: "Giếng trời" },
        { value: "garage", label: "Gara ô tô" },
      ],
    },
    {
      id: "note_room",
      prompt: "Phòng ngủ tầng 1 cần ghi chú?",
      input_type: "text",
      required: true,
    },
  ],
  answers: null,
  used_defaults: false,
  created_at: "2026-12-30T00:00:00Z",
  answered_at: null,
};

describe("ClarificationCard", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("validates required fields, submits selected options, and handles dismiss", async () => {
    const user = userEvent.setup();
    const onSubmitted = vi.fn();
    const onDismiss = vi.fn();
    vi.mocked(api.submitClarification).mockResolvedValueOnce(SAMPLE_JOB);

    render(
      <ClarificationCard
        record={SAMPLE_CLARIFICATION}
        onSubmitted={onSubmitted}
        onDismiss={onDismiss}
      />,
    );

    // Missing required text input shows validation error
    await user.click(screen.getByRole("button", { name: "Xác nhận & Tiếp tục" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Phòng ngủ tầng 1 cần ghi chú?");
    expect(api.submitClarification).not.toHaveBeenCalled();

    // Select option + multi-select + fill required field + optional free text
    await user.click(screen.getByRole("radio", { name: "1 tầng" }));
    await user.click(screen.getByRole("button", { name: /Giếng trời/ }));
    await user.type(screen.getByLabelText(/Phòng ngủ tầng 1 cần ghi chú/), "Ưu tiên cửa sổ lớn");
    await user.type(screen.getByLabelText("Ghi chú bổ sung"), "Làm gọn cầu thang");

    await user.click(screen.getByRole("button", { name: "Xác nhận & Tiếp tục" }));

    await waitFor(() => {
      expect(api.submitClarification).toHaveBeenCalledWith(
        "job-clarify-1",
        {
          floors: "1",
          extras: ["skylight"],
          note_room: "Ưu tiên cửa sổ lớn",
        },
        false,
        "Làm gọn cầu thang",
      );
    });
    expect(onSubmitted).toHaveBeenCalledWith(SAMPLE_JOB, false);

    await user.click(screen.getByRole("button", { name: "Ẩn thẻ làm rõ" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("submits defaults when clicking 'Bạn tự chọn hợp lý (Dùng mặc định)'", async () => {
    const user = userEvent.setup();
    const onSubmitted = vi.fn();
    vi.mocked(api.submitClarification).mockResolvedValueOnce(SAMPLE_JOB);

    render(
      <ClarificationCard record={SAMPLE_CLARIFICATION} onSubmitted={onSubmitted} />,
    );

    await user.click(
      screen.getByRole("button", { name: "Bạn tự chọn hợp lý (Dùng mặc định)" }),
    );

    await waitFor(() => {
      expect(api.submitClarification).toHaveBeenCalledWith(
        "job-clarify-1",
        { floors: "2" },
        true,
        undefined,
      );
    });
    expect(onSubmitted).toHaveBeenCalledWith(SAMPLE_JOB, true);
  });
});

describe("ArtifactPreviewPanel revision switcher & rollback", () => {
  const project: DesignProjectRecord = {
    id: "proj-1",
    slug: "nha-8x24",
    title: "Nhà 8x24",
    domain: "cad_floorplan",
    root_dir: "D:\\EAA\\projects\\nha-8x24",
    phase: "detail_2d",
    active_revision_id: "rev-2",
    latest_manifest_json: "{}",
    created_at: "2026-12-30T00:00:00Z",
    updated_at: "2026-12-30T01:00:00Z",
  };

  const rev1: DesignRevisionRecord = {
    id: "rev-1",
    project_id: "proj-1",
    rev_no: 1,
    parent_rev_id: null,
    slug: "init",
    summary: "Bản vẽ ban đầu",
    dir_path: "D:\\EAA\\projects\\nha-8x24\\revisions\\v001-init",
    manifest_json: "{}",
    files_json: "[]",
    created_by_job_id: "job-1",
    created_at: "2026-12-30T00:00:00Z",
  };

  const rev2: DesignRevisionRecord = {
    id: "rev-2",
    project_id: "proj-1",
    rev_no: 2,
    parent_rev_id: "rev-1",
    slug: "move-stair",
    summary: "Dịch cầu thang về giữa",
    dir_path: "D:\\EAA\\projects\\nha-8x24\\revisions\\v002-move-stair",
    manifest_json: "{}",
    files_json: "[]",
    created_by_job_id: "job-2",
    created_at: "2026-12-30T01:00:00Z",
  };

  const rev3: DesignRevisionRecord = {
    id: "rev-3",
    project_id: "proj-1",
    rev_no: 3,
    parent_rev_id: "rev-2",
    slug: "revert-v1",
    summary: "Khôi phục từ v1",
    dir_path: "D:\\EAA\\projects\\nha-8x24\\revisions\\v003-revert-v1",
    manifest_json: "{}",
    files_json: "[]",
    created_by_job_id: null,
    created_at: "2026-12-30T02:00:00Z",
  };

  const diff12: DesignRevisionDiff = {
    project_id: "proj-1",
    rev_a: 1,
    rev_b: 2,
    manifest_changes: [],
    added_files: [],
    removed_files: [],
    changed_files: ["floorplan.dxf"],
    summary: "Dịch cầu thang 1.2m",
  };

  const artifact: ArtifactDto = {
    id: "art-dxf",
    name: "floorplan.dxf",
    filePath: "D:\\EAA\\projects\\nha-8x24\\current\\floorplan.dxf",
    extension: "dxf",
    kind: "cad",
    appLabel: "CadCraft",
    sizeBytes: 4096,
    modifiedAt: "2026-12-30T01:00:00Z",
    exists: true,
    previewImageUrl: null,
    jobId: "job-2",
    producer: "agent",
  };

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.readArtifactPreview).mockResolvedValue({
      artifact,
      previewKind: "cad_summary",
      textContent: "DXF v2",
      tableRows: null,
      imageDataUrl: null,
      summaryNote: null,
      truncated: false,
    });
  });

  it("does not match sibling project directories sharing a string prefix", async () => {
    vi.mocked(api.listDesignProjects).mockResolvedValueOnce([project]);
    const siblingArtifact: ArtifactDto = {
      ...artifact,
      filePath: "D:\\EAA\\projects\\nha-8x24-phase2\\current\\floorplan.dxf",
    };

    render(
      <ArtifactPreviewPanel
        artifacts={[siblingArtifact]}
        selectedPath={siblingArtifact.filePath}
        onSelectPath={vi.fn()}
        onClose={vi.fn()}
        mode="bubble"
      />,
    );

    await waitFor(() => {
      expect(api.listDesignProjects).toHaveBeenCalledTimes(1);
    });
    expect(api.listProjectRevisions).not.toHaveBeenCalled();
    expect(screen.queryByLabelText("Phiên bản:")).not.toBeInTheDocument();
  });

  it("displays diff chip, switches revision, rolls back, and reloads preview", async () => {
    const user = userEvent.setup();
    vi.mocked(api.listDesignProjects).mockResolvedValueOnce([project]);
    vi.mocked(api.listProjectRevisions)
      .mockResolvedValueOnce([rev1, rev2])
      .mockResolvedValueOnce([rev1, rev2, rev3]);
    vi.mocked(api.diffProjectRevisions).mockResolvedValue(diff12);
    vi.mocked(api.rollbackProjectRevision).mockResolvedValueOnce(rev3);

    render(
      <ArtifactPreviewPanel
        artifacts={[artifact]}
        selectedPath={artifact.filePath}
        onSelectPath={vi.fn()}
        onClose={vi.fn()}
        mode="bubble"
      />,
    );

    // Wait for revision bar & diff chip for v2
    const select = await screen.findByLabelText("Phiên bản:");
    expect(select).toHaveValue("2");
    expect(await screen.findByText(/Δ v1→v2: Dịch cầu thang 1.2m/)).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Khôi phục phiên bản này" }),
    ).not.toBeInTheDocument();

    // Switch to v1 -> rollback button appears
    await user.selectOptions(select, "1");
    const rollbackBtn = await screen.findByRole("button", {
      name: "Khôi phục phiên bản này",
    });

    await user.click(rollbackBtn);

    await waitFor(() => {
      expect(api.rollbackProjectRevision).toHaveBeenCalledWith("proj-1", 1);
    });
    expect(await screen.findByText(/Đã khôi phục phiên bản v1 thành bản mới v3/)).toBeInTheDocument();
    // Preview reloads after rollback restores files to current/
    expect(api.readArtifactPreview).toHaveBeenCalledTimes(2);
    expect(select).toHaveValue("3");
  });
});
