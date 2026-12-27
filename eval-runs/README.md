# EAA — ACEF v2.0 Evaluation Runs Drop-in Directory

Workflow [.github/workflows/acef-eval.yml](../.github/workflows/acef-eval.yml) sử dụng công cụ độc lập [`cuongdm75/acef-eval`](https://github.com/cuongdm75/acef-eval) để đánh giá năng lực AI Agent trên mọi PR/push.

## Tự động kích hoạt Strict CI Gate (Phase 2)
- Khi thư mục này **chưa có** file `.json`/`.jsonl`, CI chạy ở **Smoke Mode** (xác thực checksum + schema + dry-run fixture mẫu, không làm gãy PR).
- Ngay khi đặt các file kết quả thật vào `eval-runs/` (`AgentEvalSubmission` JSON, `SwarmDetailDto` JSON, hoặc EAA `traces/*.jsonl`):
  - CI tự động bật **Strict Merge Gate**: `--max-critical-fails 0`, `--min-pillar-score P1=70 P2=75 P3=70`.
  - Nếu có thêm `eval-artifacts/` (thư mục chứa file đầu ra thật): tự động bật kiểm định artifact trên đĩa (`--artifacts-dir`).
  - Nếu có thêm `eval-baselines/main.json`: tự động bật chống hồi quy từng task (`--fail-on-regression --noise-margin 3.0 --max-token-increase-pct 30`).

## Định dạng & Schema chuẩn
Xem JSON Schemas chính thức tại `https://github.com/cuongdm75/acef-eval/tree/main/schemas`.
