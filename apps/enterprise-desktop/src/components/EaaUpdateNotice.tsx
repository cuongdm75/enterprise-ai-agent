import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { EaaUpdateEvent, EaaUpdateInfo } from "../api";
import { IconExternalLink, IconRefresh } from "./Icons";

export function formatUpdateBytes(bytes: number | null | undefined): string {
  const n = Number(bytes ?? 0);
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  if (n >= 1024 * 1024 * 1024) {
    return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  }
  if (n >= 1024 * 1024) {
    return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  }
  if (n >= 1024) {
    return `${Math.round(n / 1024)} KB`;
  }
  return `${Math.round(n)} B`;
}

export function extractChangelogItems(info: EaaUpdateInfo | null | undefined): string[] {
  if (!info) return [];
  if (Array.isArray(info.changelogItems) && info.changelogItems.length > 0) {
    return info.changelogItems.map((s) => s.trim()).filter(Boolean);
  }
  if (info.releaseNotes) {
    return info.releaseNotes
      .split(/\r?\n/)
      .map((line) => line.replace(/^[-*•]\s+/, "").trim())
      .filter((line) => line.length > 0 && !line.startsWith("#"));
  }
  return [];
}

export async function openExternalReleaseUrl(url: string): Promise<void> {
  if (!url) return;
  try {
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

export interface EaaUpdateNoticeProps {
  event: EaaUpdateEvent | null;
  dismissedVersion: string | null;
  sessionDismissed: boolean;
  manualTriggered: boolean;
  busyAction: "checking" | "downloading" | "installing" | "dismissing" | null;
  onDownload: () => void;
  onInstall: () => void;
  onRetry: () => void;
  onDismissForSession: () => void;
  onSkipVersion: (version: string) => void;
}

export default function EaaUpdateNotice({
  event,
  dismissedVersion,
  sessionDismissed,
  manualTriggered,
  busyAction,
  onDownload,
  onInstall,
  onRetry,
  onDismissForSession,
  onSkipVersion,
}: EaaUpdateNoticeProps) {
  const [changelogExpanded, setChangelogExpanded] = useState(false);

  if (!event) return null;

  const { phase, info, downloadedBytes, totalBytes, error } = event;
  const visiblePhases = new Set([
    "available",
    "downloading",
    "ready_to_install",
    "installing",
    "error",
  ]);
  if (!visiblePhases.has(phase)) return null;

  if (phase === "error" && !manualTriggered && !info?.updateAvailable) {
    return null;
  }

  if (
    phase === "available" &&
    !manualTriggered &&
    info?.latestVersion &&
    dismissedVersion === info.latestVersion
  ) {
    return null;
  }

  if (sessionDismissed && phase !== "installing") {
    return null;
  }

  const allItems = extractChangelogItems(info);
  const inlineItems = allItems.slice(0, 3);
  const hasMoreChangelog =
    allItems.length > 3 ||
    (Boolean(info?.releaseNotes?.trim()) && allItems.length <= 3 && (info?.releaseNotes?.length ?? 0) > 220);

  const effectiveTotal = totalBytes ?? info?.assetSizeBytes ?? null;
  const progressPct =
    effectiveTotal && effectiveTotal > 0
      ? Math.min(100, Math.max(0, Math.round((downloadedBytes / effectiveTotal) * 100)))
      : null;

  const versionTransition = info
    ? `v${info.currentVersion} → v${info.latestVersion}`
    : null;

  const isBusy = busyAction !== null;

  let badgeLabel = "Cập nhật mới";
  let badgeClass = "badge primary";
  let heading = "Có bản cập nhật mới cho EAA";
  let containerClass = "eaa-update-notice";

  if (phase === "downloading") {
    badgeLabel = "Đang tải";
    heading = "Đang tải bản cập nhật EAA...";
    containerClass += " is-downloading";
  } else if (phase === "ready_to_install") {
    badgeLabel = "Sẵn sàng cài đặt";
    badgeClass = "badge ok";
    heading = "Bản cập nhật EAA đã tải xong";
    containerClass += " is-ready";
  } else if (phase === "installing") {
    badgeLabel = "Đang cài đặt";
    heading = "Đang cài đặt & khởi động lại EAA...";
    containerClass += " is-installing";
  } else if (phase === "error") {
    badgeLabel = "Lỗi cập nhật";
    badgeClass = "badge danger";
    heading = "Không thể hoàn tất cập nhật EAA";
    containerClass += " is-error";
  }

  return (
    <section className={containerClass} role="region" aria-label="Thông báo cập nhật EAA">
      <div className="eaa-update-notice-main">
        <div className="eaa-update-notice-header">
          <div className="eaa-update-notice-title-row">
            <span className={badgeClass}>{badgeLabel}</span>
            <strong className="eaa-update-notice-title">{heading}</strong>
            {versionTransition && (
              <code className="eaa-update-version-pill">{versionTransition}</code>
            )}
            {info?.releaseName && info.releaseName !== info.tagName && (
              <span className="eaa-update-release-name">{info.releaseName}</span>
            )}
          </div>

          {info?.releaseUrl && (
            <button
              type="button"
              className="eaa-update-link-btn"
              onClick={() => void openExternalReleaseUrl(info.releaseUrl)}
              title="Mở trang phát hành trên GitHub"
            >
              <span>GitHub Release</span>
              <IconExternalLink size={12} />
            </button>
          )}
        </div>

        {phase === "downloading" && (
          <div className="eaa-update-progress-wrap">
            <div
              className="eaa-update-progress-track"
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={progressPct ?? undefined}
            >
              <div
                className={`eaa-update-progress-fill${progressPct === null ? " indeterminate" : ""}`}
                style={progressPct !== null ? { width: `${progressPct}%` } : undefined}
              />
            </div>
            <div className="eaa-update-progress-meta">
              <span>
                {formatUpdateBytes(downloadedBytes)}
                {effectiveTotal ? ` / ${formatUpdateBytes(effectiveTotal)}` : ""}
              </span>
              <span>{progressPct !== null ? `${progressPct}%` : "Đang tải..."}</span>
            </div>
          </div>
        )}

        {phase === "error" && (
          <div className="eaa-update-error-text">
            {error || "Đã xảy ra lỗi trong quá trình kiểm tra hoặc tải bản cập nhật."}
          </div>
        )}

        {inlineItems.length > 0 && phase !== "error" && (
          <div className="eaa-update-changelog">
            <ul className="eaa-update-changelog-list">
              {(changelogExpanded ? allItems : inlineItems).map((item, idx) => (
                <li key={`${idx}-${item.slice(0, 24)}`}>{item}</li>
              ))}
            </ul>
            {changelogExpanded && info?.releaseNotes && allItems.length <= 3 && (
              <pre className="eaa-update-release-notes">{info.releaseNotes}</pre>
            )}
            {hasMoreChangelog && (
              <button
                type="button"
                className="eaa-update-changelog-toggle"
                onClick={() => setChangelogExpanded((v) => !v)}
              >
                {changelogExpanded ? "Thu gọn changelog" : "Xem thêm changelog"}
              </button>
            )}
          </div>
        )}
      </div>

      <div className="eaa-update-notice-actions">
        {phase === "available" && (
          <button
            type="button"
            className="primary"
            disabled={isBusy}
            onClick={onDownload}
          >
            {busyAction === "downloading" ? "Đang bắt đầu..." : "Tải & Cập nhật"}
          </button>
        )}

        {phase === "ready_to_install" && (
          <button
            type="button"
            className="primary"
            disabled={isBusy}
            onClick={onInstall}
          >
            {busyAction === "installing" ? "Đang cài đặt..." : "Cài đặt & Khởi động lại"}
          </button>
        )}

        {phase === "installing" && (
          <span className="eaa-update-installing-status">
            <IconRefresh size={14} className="spin" />
            <span>Đang khởi chạy trình cài đặt...</span>
          </span>
        )}

        {phase === "error" && (
          <button
            type="button"
            className="primary"
            disabled={isBusy}
            onClick={onRetry}
          >
            Thử lại
          </button>
        )}

        {phase !== "installing" && (
          <button
            type="button"
            disabled={isBusy}
            onClick={onDismissForSession}
          >
            Để sau
          </button>
        )}

        {(phase === "available" || phase === "ready_to_install") && info?.latestVersion && (
          <button
            type="button"
            className="eaa-update-skip-btn"
            disabled={isBusy}
            onClick={() => onSkipVersion(info.latestVersion)}
          >
            Bỏ qua bản này
          </button>
        )}
      </div>
    </section>
  );
}
