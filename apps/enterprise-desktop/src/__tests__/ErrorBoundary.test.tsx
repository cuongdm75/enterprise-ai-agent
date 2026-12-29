import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import ErrorBoundary from "../components/ErrorBoundary";

function Boom({ shouldThrow }: { shouldThrow: boolean }) {
  if (shouldThrow) {
    throw new Error("SECRET_API_KEY=sk-live-12345 internal stack detail");
  }
  return <div>App content healthy</div>;
}

describe("ErrorBoundary", () => {
  it("renders children when no error occurs", () => {
    render(
      <ErrorBoundary>
        <Boom shouldThrow={false} />
      </ErrorBoundary>,
    );
    expect(screen.getByText("App content healthy")).toBeInTheDocument();
  });

  it("catches uncaught errors without leaking sensitive details or stack traces", () => {
    const consoleErrorSpy = vi
      .spyOn(console, "error")
      .mockImplementation(() => undefined);

    try {
      render(
        <ErrorBoundary>
          <Boom shouldThrow />
        </ErrorBoundary>,
      );

      expect(screen.getByRole("alert")).toBeInTheDocument();
      expect(screen.getByText("Đã xảy ra lỗi giao diện")).toBeInTheDocument();
      expect(screen.queryByText(/sk-live-12345/i)).not.toBeInTheDocument();
      expect(screen.queryByText(/SECRET_API_KEY/i)).not.toBeInTheDocument();
      expect(screen.queryByText(/internal stack detail/i)).not.toBeInTheDocument();
    } finally {
      consoleErrorSpy.mockRestore();
    }
  });

  it("provides a safe reload button and retry recovery", async () => {
    const user = userEvent.setup();
    const consoleErrorSpy = vi
      .spyOn(console, "error")
      .mockImplementation(() => undefined);
    const reloadSpy = vi.fn();
    const originalLocation = window.location;

    Object.defineProperty(window, "location", {
      configurable: true,
      value: { ...originalLocation, reload: reloadSpy },
    });

    try {
      let shouldThrow = true;
      function ToggleChild() {
        if (shouldThrow) {
          throw new Error("boom");
        }
        return <div>Recovered view</div>;
      }

      render(
        <ErrorBoundary>
          <ToggleChild />
        </ErrorBoundary>,
      );

      await user.click(screen.getByRole("button", { name: "Tải lại ứng dụng" }));
      expect(reloadSpy).toHaveBeenCalledTimes(1);

      shouldThrow = false;
      await user.click(screen.getByRole("button", { name: "Thử khôi phục" }));
      expect(screen.getByText("Recovered view")).toBeInTheDocument();
    } finally {
      Object.defineProperty(window, "location", {
        configurable: true,
        value: originalLocation,
      });
      consoleErrorSpy.mockRestore();
    }
  });
});
