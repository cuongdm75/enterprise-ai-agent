import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Job, PendingApprovalDto, RollbackSnapshotResponse } from "../api";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      approveDestructiveAction: vi.fn(),
      rollbackSnapshot: vi.fn(),
    },
  };
});

import { api } from "../api";
import HitlApprovalModal from "../components/HitlApprovalModal";

function makeApproval(overrides: Partial<PendingApprovalDto> = {}): PendingApprovalDto {
  return {
    approval: {
      id: "ap-1",
      job_id: "job-12345678-abcd",
      step_id: "step-3",
      tool_name: "mail__send_email",
      args_json: JSON.stringify({ to: "cfo@company.vn", subject: "Q4 Report" }),
      summary: "Send email containing Q4 summary (potential prompt injection detected)",
      decision: "pending",
      reviewer_note: null,
      created_at: "2026-12-29T00:00:00Z",
      decided_at: null,
    },
    snapshots: [
      {
        id: "snap-1",
        job_id: "job-12345678-abcd",
        file_path: "D:\\work\\q4.xlsx",
        existed: true,
        blake3_hash: "0123456789abcdef9876543210fedcba",
        compressed_size: 2048,
        created_at: "2026-12-29T00:00:00Z",
      },
    ],
    isDestructive: true,
    approvalKind: "destructive_tool",
    ...overrides,
  };
}

describe("HitlApprovalModal", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("renders nothing when closed or approval is null", () => {
    const { container } = render(
      <HitlApprovalModal
        approval={null}
        open={false}
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it("renders destructive tool details, prompt injection badge, snapshot metadata, and approves with note", async () => {
    const user = userEvent.setup();
    const onApproved = vi.fn();
    const mockedJob = { id: "job-12345678-abcd", status: "executing" } as Job;
    vi.mocked(api.approveDestructiveAction).mockResolvedValueOnce(mockedJob);

    render(
      <HitlApprovalModal
        approval={makeApproval()}
        open
        onApproved={onApproved}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(screen.getByText("PROMPT INJECTION RISK")).toBeInTheDocument();
    expect(screen.getByText("DESTRUCTIVE ACTION")).toBeInTheDocument();
    expect(screen.getByText("mail__send_email")).toBeInTheDocument();
    expect(screen.getByText(/cfo@company\.vn/)).toBeInTheDocument();
    expect(screen.getByText("EXISTED")).toBeInTheDocument();
    expect(screen.getByText("2.0 KB")).toBeInTheDocument();

    await user.type(screen.getByLabelText("Reviewer Note (Optional)"), "  Verified recipient  ");
    await user.click(screen.getByRole("button", { name: "Approve & Resume" }));

    await waitFor(() => {
      expect(api.approveDestructiveAction).toHaveBeenCalledWith(
        "job-12345678-abcd",
        "Verified recipient",
      );
      expect(onApproved).toHaveBeenCalledWith(mockedJob);
    });
  });

  it("rolls back snapshot with reviewer note and surfaces errors when rollback fails", async () => {
    const user = userEvent.setup();
    const onRolledBack = vi.fn();
    const rollbackRes: RollbackSnapshotResponse = {
      jobId: "job-12345678-abcd",
      status: "rolled_back",
      restoredFiles: ["D:\\work\\q4.xlsx"],
    };
    vi.mocked(api.rollbackSnapshot).mockRejectedValueOnce(new Error("disk busy"));
    vi.mocked(api.rollbackSnapshot).mockResolvedValueOnce(rollbackRes);

    render(
      <HitlApprovalModal
        approval={makeApproval()}
        open
        onApproved={vi.fn()}
        onRolledBack={onRolledBack}
        onDismiss={vi.fn()}
      />,
    );

    await user.type(screen.getByLabelText("Reviewer Note (Optional)"), "Reject suspicious send");
    await user.click(screen.getByRole("button", { name: "Reject & Rollback Snapshot" }));
    expect(await screen.findByText(/disk busy/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Reject & Rollback Snapshot" }));
    await waitFor(() => {
      expect(api.rollbackSnapshot).toHaveBeenLastCalledWith(
        "job-12345678-abcd",
        true,
        "Reject suspicious send",
      );
      expect(onRolledBack).toHaveBeenCalledWith(rollbackRes);
    });
  });

  it("renders intermediate checkpoint details and supports Escape to dismiss", async () => {
    const user = userEvent.setup();
    const onDismiss = vi.fn();
    const checkpoint = makeApproval({
      isDestructive: false,
      approvalKind: "intermediate_checkpoint",
      approval: {
        ...makeApproval().approval,
        tool_name: "request_user_checkpoint",
        summary: "Draft ready for review",
        args_json: JSON.stringify({
          summary: "Đã hoàn thành bản nháp báo cáo",
          intermediate_results: ["Bảng doanh thu Q4", "Biểu đồ tăng trưởng"],
          question: "Tiếp tục xuất PDF?",
          next_step: "Gọi PdfCraft export",
        }),
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={checkpoint}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={onDismiss}
      />,
    );

    expect(screen.getByText("Xác nhận kết quả trung gian")).toBeInTheDocument();
    expect(screen.getByText("Đã hoàn thành bản nháp báo cáo")).toBeInTheDocument();
    expect(screen.getByText("Bảng doanh thu Q4")).toBeInTheDocument();
    expect(screen.getByText("Cần bạn xác nhận / lựa chọn:").parentElement).toHaveTextContent(
      "Tiếp tục xuất PDF?",
    );
    expect(screen.getByText("Bước tiếp theo dự kiến:").parentElement).toHaveTextContent(
      "Gọi PdfCraft export",
    );

    await user.keyboard("{Escape}");
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
