import { Component, ErrorInfo, ReactNode } from "react";

interface ErrorBoundaryProps {
  children: ReactNode;
  onReset?: () => void;
}

interface ErrorBoundaryState {
  hasError: boolean;
}

/**
 * Top-level React ErrorBoundary preventing blank screens on uncaught render errors
 * while ensuring internal stack traces and sensitive details are never leaked to the UI.
 */
export default class ErrorBoundary extends Component<
  ErrorBoundaryProps,
  ErrorBoundaryState
> {
  public state: ErrorBoundaryState = { hasError: false };

  public static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  public componentDidCatch(_error: Error, _errorInfo: ErrorInfo): void {
    // Intentionally suppress raw error/stack leakage to UI and console noise.
  }

  private handleReload = (): void => {
    window.location.reload();
  };

  private handleRetry = (): void => {
    this.setState({ hasError: false });
    this.props.onReset?.();
  };

  public render(): ReactNode {
    if (this.state.hasError) {
      return (
        <div
          role="alert"
          aria-live="assertive"
          style={{
            minHeight: "100vh",
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            padding: 24,
            background: "var(--bg)",
          }}
        >
          <div className="card" style={{ maxWidth: 480, width: "100%", padding: 24 }}>
            <h1 style={{ margin: "0 0 8px", fontSize: 18 }}>
              Đã xảy ra lỗi giao diện
            </h1>
            <p style={{ margin: "0 0 16px", fontSize: 13.5, color: "var(--muted)", lineHeight: 1.5 }}>
              Ứng dụng gặp sự cố hiển thị ngoài ý muốn. Dữ liệu cục bộ của bạn không bị ảnh hưởng.
              Vui lòng tải lại ứng dụng để tiếp tục làm việc.
            </p>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <button
                type="button"
                className="primary"
                onClick={this.handleReload}
              >
                Tải lại ứng dụng
              </button>
              <button type="button" onClick={this.handleRetry}>
                Thử khôi phục
              </button>
            </div>
          </div>
        </div>
      );
    }

    return this.props.children;
  }
}
