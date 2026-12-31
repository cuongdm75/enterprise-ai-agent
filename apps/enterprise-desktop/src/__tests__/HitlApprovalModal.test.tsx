import { render, screen, waitFor, within } from "@testing-library/react";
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

  it("renders zalo__zalo_send_message DM and Group previews with recipient, warning, CTA, and collapsible JSON", async () => {
    const user = userEvent.setup();
    const onApproved = vi.fn();
    const mockedJob = { id: "job-12345678-abcd", status: "executing" } as Job;
    vi.mocked(api.approveDestructiveAction).mockResolvedValueOnce(mockedJob);

    const dmApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_send_message",
        summary: "Gửi tin nhắn nhắc tiến độ",
        args_json: JSON.stringify({
          to_id: "84901234567",
          thread_name: "Nguyễn Văn A",
          is_group: false,
          text: "Chào anh A,\nNhờ anh gửi báo cáo trước 17h.",
        }),
      },
      snapshots: [],
    });

    const { rerender } = render(
      <HitlApprovalModal
        approval={dmApproval}
        open
        onApproved={onApproved}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    const previewCard = screen.getByTestId("zalo-preview-card");
    expect(within(previewCard).getByText("Cá nhân")).toBeInTheDocument();
    expect(within(previewCard).getByText("Nguyễn Văn A")).toBeInTheDocument();
    expect(within(previewCard).getByText(/to_id: 84901234567/)).toBeInTheDocument();
    expect(
      within(previewCard).getByText(/Nhờ anh gửi báo cáo trước 17h\./),
    ).toBeInTheDocument();
    expect(screen.getByText(/prompt injection/i)).toBeInTheDocument();

    const jsonSummary = screen.getByText("Xem tham số gốc (JSON)");
    const details = jsonSummary.closest("details");
    expect(details).not.toHaveAttribute("open");
    await user.click(jsonSummary);
    expect(details).toHaveAttribute("open");

    await user.click(screen.getByRole("button", { name: "Xác nhận gửi Zalo" }));
    await waitFor(() => {
      expect(api.approveDestructiveAction).toHaveBeenCalledWith(
        "job-12345678-abcd",
        undefined,
      );
      expect(onApproved).toHaveBeenCalledWith(mockedJob);
    });

    const groupApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_send_message",
        summary: "Gửi thông báo vào nhóm",
        args_json: JSON.stringify({
          to_id: "g-99887766",
          thread_name: "Phòng Kỹ Thuật",
          is_group: true,
          text: "Họp sprint lúc 9h sáng mai.",
        }),
      },
      snapshots: [],
    });

    rerender(
      <HitlApprovalModal
        approval={groupApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    const groupCard = screen.getByTestId("zalo-preview-card");
    expect(within(groupCard).getByText("Nhóm")).toBeInTheDocument();
    expect(within(groupCard).getByText("Phòng Kỹ Thuật")).toBeInTheDocument();
    expect(within(groupCard).getByText(/to_id: g-99887766/)).toBeInTheDocument();
    expect(within(groupCard).getByText("Họp sprint lúc 9h sáng mai.")).toBeInTheDocument();
  });

  it("renders zalo__zalo_send_file preview with file_path and caption", () => {
    const fileApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_send_file",
        summary: "Gửi tệp báo cáo",
        args_json: JSON.stringify({
          to_id: "g-554433",
          thread_name: "Nhóm Dự Án",
          is_group: true,
          file_path: "D:\\work\\bao-cao-q4.pdf",
          caption: "Bản báo cáo tài chính Q4 đã duyệt",
        }),
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={fileApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText("Nhóm")).toBeInTheDocument();
    expect(screen.getByText("D:\\work\\bao-cao-q4.pdf")).toBeInTheDocument();
    expect(screen.getByText("Bản báo cáo tài chính Q4 đã duyệt")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Xác nhận gửi Zalo" })).toBeInTheDocument();
  });

  it("renders zalo__zalo_schedule_message preview with when and schedule CTA", () => {
    const scheduleApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_schedule_message",
        summary: "Hẹn giờ nhắc việc",
        args_json: JSON.stringify({
          to_id: "u-112233",
          thread_name: "Trần Thị B",
          is_group: false,
          when: "2026-12-31 08:30",
          text: "Nhắc nộp bảng chấm công tháng 12.",
        }),
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={scheduleApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText("Cá nhân")).toBeInTheDocument();
    expect(screen.getByText("2026-12-31 08:30")).toBeInTheDocument();
    expect(screen.getByText("Nhắc nộp bảng chấm công tháng 12.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Xác nhận hẹn giờ Zalo" })).toBeInTheDocument();
  });

  it("renders zalo__zalo_privacy preview with action and thread_id", () => {
    const privacyApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_privacy",
        summary: "Bật quyền đọc tệp cho hội thoại",
        args_json: JSON.stringify({
          action: "on",
          thread_id: "t-778899",
        }),
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={privacyApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText("on")).toBeInTheDocument();
    expect(screen.getByText(/thread_id: t-778899/)).toBeInTheDocument();
    expect(screen.getByText("Chưa rõ loại")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Phê duyệt & Tiếp tục" })).toBeInTheDocument();
  });

  it("renders zalo__zalo_mark_read and zalo__zalo_cancel_scheduled previews cleanly", () => {
    const markReadApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_mark_read",
        summary: "Đánh dấu đã đọc",
        args_json: JSON.stringify({
          thread_id: "t-1234",
          msg_id: "msg-999",
          is_group: false,
        }),
      },
      snapshots: [],
    });

    const { rerender } = render(
      <HitlApprovalModal
        approval={markReadApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText(/thread_id: t-1234/)).toBeInTheDocument();
    expect(screen.getByText("msg-999")).toBeInTheDocument();

    const cancelApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_cancel_scheduled",
        summary: "Hủy lịch gửi tin",
        args_json: JSON.stringify({ id: "sched-42" }),
      },
      snapshots: [],
    });

    rerender(
      <HitlApprovalModal
        approval={cancelApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText("sched-42")).toBeInTheDocument();
  });

  it("falls back safely to raw JSON when Zalo args_json is malformed", () => {
    const malformed = "{to_id: broken json";
    const badApproval = makeApproval({
      isDestructive: false,
      approvalKind: "external_action",
      approval: {
        ...makeApproval().approval,
        tool_name: "zalo__zalo_send_message",
        summary: "Malformed Zalo payload",
        args_json: malformed,
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={badApproval}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText(/Không thể phân tích tham số JSON/)).toBeInTheDocument();
    expect(screen.getByText(malformed)).toBeInTheDocument();
    expect(screen.getByText("Xem tham số gốc (JSON)").closest("details")).toHaveAttribute(
      "open",
    );
  });

  it("renders Zalo task-fetch intermediate_checkpoint with extracted tasks list", () => {
    const taskCheckpoint = makeApproval({
      isDestructive: false,
      approvalKind: "intermediate_checkpoint",
      approval: {
        ...makeApproval().approval,
        tool_name: "request_user_checkpoint",
        summary: "Đã trích xuất công việc từ Zalo",
        args_json: JSON.stringify({
          summary: "Đã quét 3 hội thoại Zalo và trích xuất 2 việc cần tạo",
          intermediate_results: [
            "1. Gửi báo giá dự án A cho Minh (hạn: thứ 6)",
            "2. Rà soát hợp đồng NCC với Lan (ưu tiên: cao)",
          ],
          question: "Xác nhận lưu 2 việc vào bảng đề xuất?",
          next_step: "Gọi board__create_task (proposed)",
        }),
      },
      snapshots: [],
    });

    render(
      <HitlApprovalModal
        approval={taskCheckpoint}
        open
        onApproved={vi.fn()}
        onRolledBack={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    const banner = screen.getByText("Kết quả trung gian đã hoàn thành:").closest(".hitl-tool-banner") as HTMLElement;
    expect(within(banner).getByText(/Đã quét 3 hội thoại Zalo/)).toBeInTheDocument();
    expect(within(banner).getByText(/Gửi báo giá dự án A cho Minh/)).toBeInTheDocument();
    expect(within(banner).getByText(/Rà soát hợp đồng NCC với Lan/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Xác nhận & Tiếp tục" })).toBeInTheDocument();
  });
});
