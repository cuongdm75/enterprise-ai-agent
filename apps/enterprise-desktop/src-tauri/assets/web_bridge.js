/*
 * Enterprise AI Agent (EAA) — Tauri v2 WebView JS Bridge
 * Loaded via WebviewWindowBuilder::initialization_script.
 *
 * Responsibilities:
 * 1. Monkey-patch window.fetch to intercept provider SSE / streaming responses
 *    while cloning the response stream so the native web UI stays functional.
 * 2. Parse text deltas for ChatGPT, Claude, and Gemini (stripping Gemini's
 *    cumulative prefix) and forward chunks to Rust via Tauri invoke:
 *    `on_web_stream_chunk({ requestId, delta, isDone, error })`.
 * 3. Expose `window.__EAA_BRIDGE__.sendPrompt(requestId, promptText, isNewChat)`
 *    with automatic `context.txt` File attachment when `promptText.length > maxInlineChars` (15000).
 * 4. Watch DOM/URL for Ready (chat input detected) vs Attention Needed
 *    (Cloudflare Turnstile / CAPTCHA / login redirect) and report via
 *    `on_web_bridge_event({ provider, event, detail })`.
 */
(function () {
  "use strict";
  try {

  if (window.__EAA_BRIDGE_INSTALLED__) {
    return;
  }
  window.__EAA_BRIDGE_INSTALLED__ = true;

  const DEFAULT_ADAPTER = {
    provider: "chatgpt_web",
    streamFormat: "chatgpt_sse",
    streamEndpointPatterns: ["/backend-api/conversation"],
    inputSelectors: ["#prompt-textarea", "div[contenteditable='true']", "textarea"],
    sendButtonSelectors: ["button[data-testid='send-button']", "button[aria-label*='Send']"],
    newChatSelectors: ["a[data-testid='create-new-chat-button']", "a[href='/']"],
    fileInputSelectors: ["input[type='file']"],
    captchaSelectors: ["iframe[src*='challenges.cloudflare.com']", "#cf-turnstile", ".cf-turnstile"],
    loginDomSelectors: [],
    loginUrlPatterns: ["/login", "accounts.google.com"],
    maxInlineChars: 15000,
  };

  function getAdapter() {
    return Object.assign({}, DEFAULT_ADAPTER, window.__EAA_WEB_ADAPTER__ || {});
  }

  function tauriInvoke(cmd, args) {
    try {
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
        return window.__TAURI__.core.invoke(cmd, args);
      }
      if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {
        return window.__TAURI_INTERNALS__.invoke(cmd, args);
      }
    } catch (err) {
      console.warn("[EAA Bridge] invoke failed:", cmd, err);
    }
    return Promise.resolve(null);
  }

  const state = {
    activeRequestId: null,
    lastCumulativeText: "",
    lastReportedStatus: null,
    streamCompletedForRequest: false,
    hasSentMessageInTab: false,
    pendingDelta: "",
    flushTimer: null,
    ipcChain: Promise.resolve(),
  };

  function enqueueInvokeChunk(requestId, delta, isDone, error) {
    const payload = {
      requestId: String(requestId),
      delta: delta || "",
      isDone: Boolean(isDone),
      error: error ? String(error) : null,
    };
    state.ipcChain = state.ipcChain
      .then(() => tauriInvoke("on_web_stream_chunk", payload))
      .catch(() => {});
  }

  function flushChunkBuffer(requestId, isDone, error) {
    if (state.flushTimer) {
      clearTimeout(state.flushTimer);
      state.flushTimer = null;
    }
    const delta = state.pendingDelta;
    state.pendingDelta = "";
    if (!delta && !isDone && !error) return;
    enqueueInvokeChunk(requestId, delta, isDone, error);
  }

  function emitChunk(requestId, delta, isDone, error) {
    if (!requestId) return;
    const reqId = String(requestId);
    if (delta) {
      state.pendingDelta += delta;
    }
    if (isDone || error) {
      flushChunkBuffer(reqId, isDone, error);
      if (state.activeRequestId === reqId) {
        state.activeRequestId = null;
      }
      return;
    }
    if (!state.flushTimer) {
      state.flushTimer = setTimeout(() => {
        state.flushTimer = null;
        flushChunkBuffer(reqId, false, null);
      }, 20);
    }
  }

  function emitBridgeEvent(eventName, detail) {
    const adapter = getAdapter();
    tauriInvoke("on_web_bridge_event", {
      provider: adapter.provider,
      event: eventName,
      detail: detail ? String(detail) : null,
    });
  }

  function matchesStreamUrl(urlStr) {
    if (!urlStr) return false;
    const adapter = getAdapter();
    const patterns = adapter.streamEndpointPatterns || [];
    if (adapter.streamFormat === "claude_sse") {
      return urlStr.includes("/chat_conversations/") && urlStr.includes("/completion");
    }
    return patterns.some((p) => p && urlStr.includes(p));
  }

  function computeCumulativeDelta(fullText) {
    if (typeof fullText !== "string" || !fullText) return "";
    const prev = state.lastCumulativeText || "";
    if (fullText === prev) return "";
    if (!prev) {
      state.lastCumulativeText = fullText;
      return fullText;
    }
    if (fullText.length < prev.length && prev.startsWith(fullText)) {
      return "";
    }
    if (fullText.startsWith(prev)) {
      const delta = fullText.slice(prev.length);
      state.lastCumulativeText = fullText;
      return delta;
    }
    // Find longest common prefix in case of minor formatting normalization
    let i = 0;
    const minLen = Math.min(prev.length, fullText.length);
    while (i < minLen && prev.charCodeAt(i) === fullText.charCodeAt(i)) {
      i++;
    }
    const delta = fullText.slice(i);
    state.lastCumulativeText = fullText;
    return delta;
  }

  function parseChatGptPayload(rawJson) {
    try {
      const data = JSON.parse(rawJson);
      // Newer ChatGPT delta patch format: { o: "append", v: "text" } or { v: "text" }
      if (typeof data.v === "string" && (!data.o || data.o === "append")) {
        return { delta: data.v, done: false };
      }
      if (Array.isArray(data.v)) {
        let combined = "";
        for (const patch of data.v) {
          if (patch && typeof patch.v === "string" && (!patch.o || patch.o === "append")) {
            combined += patch.v;
          }
        }
        if (combined) {
          return { delta: combined, done: false };
        }
      }
      // Classic ChatGPT SSE format: { message: { author: { role: "assistant" }, content: { parts: [...] }, status: "..." } }
      const msg = data.message;
      if (msg && msg.author && msg.author.role === "assistant") {
        const parts = msg.content && Array.isArray(msg.content.parts) ? msg.content.parts : null;
        if (parts && parts.length > 0 && typeof parts[0] === "string") {
          const delta = computeCumulativeDelta(parts[0]);
          const done = msg.status === "finished_successfully";
          return { delta, done };
        }
      }
      if (data.error) {
        return { error: typeof data.error === "string" ? data.error : JSON.stringify(data.error) };
      }
    } catch (_) {
      // Ignore non-JSON keepalives
    }
    return { delta: "", done: false };
  }

  function parseClaudePayload(rawJson) {
    try {
      const data = JSON.parse(rawJson);
      if (data.type === "content_block_delta" && data.delta && typeof data.delta.text === "string") {
        return { delta: data.delta.text, done: false };
      }
      if (typeof data.completion === "string") {
        return { delta: data.completion, done: Boolean(data.stop_reason) };
      }
      if (data.type === "message_stop" || data.stop_reason) {
        return { delta: "", done: true };
      }
      if (data.type === "error" || data.error) {
        const errMsg = data.error && data.error.message ? data.error.message : JSON.stringify(data.error || data);
        return { error: errMsg };
      }
    } catch (_) {
      // Ignore non-JSON events
    }
    return { delta: "", done: false };
  }

  function extractGeminiTextFromEnvelope(line) {
    // Gemini StreamGenerate returns lines starting with `[[` containing `["wrb.fr", null, "<inner_json>"]`
    try {
      const outer = JSON.parse(line);
      if (!Array.isArray(outer)) return null;
      for (const item of outer) {
        if (Array.isArray(item) && item[0] === "wrb.fr" && typeof item[2] === "string") {
          const inner = JSON.parse(item[2]);
          // Common path: inner[4][0][1][0] holds the cumulative assistant response string
          if (Array.isArray(inner) && Array.isArray(inner[4]) && Array.isArray(inner[4][0])) {
            const candidate = inner[4][0];
            if (Array.isArray(candidate[1]) && typeof candidate[1][0] === "string") {
              return candidate[1][0];
            }
            if (typeof candidate[1] === "string") {
              return candidate[1];
            }
          }
        }
      }
    } catch (_) {
      // Ignore length prefixes or non-JSON lines
    }
    return null;
  }

  async function consumeClonedStream(response, requestId) {
    const adapter = getAdapter();
    const status = response.status;

    if (status === 429) {
      emitChunk(requestId, "", true, "RATE_LIMITED: HTTP 429");
      return;
    }
    if (status === 401 || status === 403) {
      emitBridgeEvent("attention_needed", "HTTP " + status + " auth required");
      emitChunk(requestId, "", true, "AUTH_REQUIRED: HTTP " + status);
      return;
    }
    if (!response.body) {
      emitChunk(requestId, "", true, null);
      return;
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder("utf-8");
    let buffer = "";
    let finished = false;

    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });

        const lines = buffer.split(/\r?\n/);
        buffer = lines.pop() || "";

        for (const rawLine of lines) {
          const line = rawLine.trim();
          if (!line) continue;

          if (adapter.streamFormat === "gemini_batch") {
            if (line === ")]}'" || /^\d+$/.test(line)) continue;
            const fullText = extractGeminiTextFromEnvelope(line);
            if (fullText !== null) {
              const delta = computeCumulativeDelta(fullText);
              if (delta) {
                emitChunk(requestId, delta, false, null);
              }
            }
            continue;
          }

          // SSE formats (ChatGPT & Claude)
          if (!line.startsWith("data:")) continue;
          const payload = line.slice(5).trim();
          if (!payload) continue;

          if (payload === "[DONE]") {
            finished = true;
            emitChunk(requestId, "", true, null);
            break;
          }

          const parsed =
            adapter.streamFormat === "claude_sse"
              ? parseClaudePayload(payload)
              : parseChatGptPayload(payload);

          if (parsed.error) {
            finished = true;
            emitChunk(requestId, "", true, parsed.error);
            break;
          }
          if (parsed.delta) {
            emitChunk(requestId, parsed.delta, false, null);
          }
          if (parsed.done) {
            finished = true;
            emitChunk(requestId, "", true, null);
            break;
          }
        }
        if (finished) break;
      }

      if (!finished) {
        emitChunk(requestId, "", true, null);
      }
    } catch (err) {
      if (!finished) {
        emitChunk(requestId, "", true, "STREAM_ERROR: " + (err && err.message ? err.message : String(err)));
      }
    } finally {
      state.streamCompletedForRequest = true;
    }
  }

  // Monkey-patch window.fetch while preserving native web UI behavior via response.clone().
  // Fast-path: when no EAA request is active or URL does not match a chat stream endpoint,
  // pass straight through to originalFetch without wrapping or inspecting the response.
  if (typeof window.fetch === "function") {
    const originalFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      let urlStr = "";
      try {
        urlStr = typeof input === "string" ? input : input && input.url ? input.url : "";
      } catch (_) {}

      const reqId = state.activeRequestId;
      if (!reqId || !matchesStreamUrl(urlStr)) {
        return originalFetch(input, init);
      }

      return originalFetch(input, init).then((response) => {
        try {
          const cloned = response.clone();
          consumeClonedStream(cloned, reqId);
        } catch (err) {
          emitChunk(reqId, "", true, "CLONE_ERROR: " + String(err));
        }
        return response;
      });
    };
  }

  function queryFirst(selectors) {
    if (!Array.isArray(selectors)) return null;
    for (const sel of selectors) {
      try {
        const el = document.querySelector(sel);
        if (el) return el;
      } catch (_) {}
    }
    return null;
  }

  function isVisible(el) {
    if (!el) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === "none" || style.visibility === "hidden") return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }

  function waitForCondition(predicate, timeoutMs, observerOpts) {
    try {
      const immediate = predicate();
      if (immediate) return Promise.resolve(immediate);
    } catch (_) {}

    return new Promise((resolve) => {
      let settled = false;
      let observer = null;
      let timer = null;
      const finish = (val) => {
        if (settled) return;
        settled = true;
        if (observer) {
          try {
            observer.disconnect();
          } catch (_) {}
        }
        if (timer) clearTimeout(timer);
        resolve(val || null);
      };
      const check = () => {
        try {
          const hit = predicate();
          if (hit) finish(hit);
        } catch (_) {}
      };
      try {
        const root = document.body || document.documentElement;
        if (root && typeof MutationObserver === "function") {
          observer = new MutationObserver(check);
          observer.observe(
            root,
            observerOpts || { childList: true, subtree: true, attributes: true }
          );
        }
      } catch (_) {}
      queueMicrotask(check);
      timer = setTimeout(() => finish(null), Math.max(0, timeoutMs || 0));
    });
  }

  function isFreshChatUrl() {
    try {
      const p = window.location.pathname || "/";
      return p === "/" || p === "/new" || p === "/app" || /^\/u\/\d+\/app\/?$/.test(p);
    } catch (_) {
      return false;
    }
  }

  function setInputText(el, text) {
    el.focus();
    const tag = (el.tagName || "").toUpperCase();
    if (tag === "TEXTAREA" || tag === "INPUT") {
      const proto = tag === "TEXTAREA" ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
      if (setter) {
        setter.call(el, text);
      } else {
        el.value = text;
      }
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    } else {
      // ContentEditable (ProseMirror / Quill / ChatGPT div#prompt-textarea)
      el.textContent = "";
      try {
        document.execCommand("selectAll", false, null);
        document.execCommand("insertText", false, text);
      } catch (_) {
        el.textContent = text;
      }
      if (!el.textContent || el.textContent.trim().length === 0) {
        el.textContent = text;
      }
      el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
    }
  }

  async function attachContextFile(inputEl, promptText, adapter) {
    const file = new File([promptText], "context.txt", { type: "text/plain" });
    const dt = new DataTransfer();
    dt.items.add(file);

    // Try dedicated file input first
    const fileInput = queryFirst(adapter.fileInputSelectors);
    if (fileInput) {
      try {
        fileInput.files = dt.files;
        fileInput.dispatchEvent(new Event("change", { bubbles: true }));
      } catch (_) {}
    }

    // Also dispatch paste and drop events onto the chat input for editors that listen to Clipboard/DnD
    try {
      const pasteEvent = new ClipboardEvent("paste", {
        bubbles: true,
        cancelable: true,
        clipboardData: dt,
      });
      inputEl.dispatchEvent(pasteEvent);
    } catch (_) {}

    try {
      const dropEvent = new DragEvent("drop", {
        bubbles: true,
        cancelable: true,
        dataTransfer: dt,
      });
      inputEl.dispatchEvent(dropEvent);
    } catch (_) {}

    await waitForCondition(
      () => {
        if (
          queryFirst([
            "button[aria-label*='Remove']",
            "[data-testid*='attachment']",
            ".file-attachment",
          ])
        ) {
          return true;
        }
        const btn = queryFirst(adapter.sendButtonSelectors);
        return (
          btn &&
          isVisible(btn) &&
          !btn.disabled &&
          btn.getAttribute("aria-disabled") !== "true"
        );
      },
      450,
      {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["disabled", "aria-disabled", "class"],
      }
    );
    setInputText(
      inputEl,
      "Please read the attached context.txt file and respond strictly following all instructions inside it."
    );
  }

  async function sendPrompt(requestId, promptText, isNewChat) {
    const adapter = getAdapter();
    if (state.flushTimer) {
      clearTimeout(state.flushTimer);
      state.flushTimer = null;
    }
    state.pendingDelta = "";
    state.activeRequestId = String(requestId);
    state.lastCumulativeText = "";
    state.streamCompletedForRequest = false;

    try {
      if (isNewChat && (state.hasSentMessageInTab || !isFreshChatUrl())) {
        const newChatBtn = queryFirst(adapter.newChatSelectors);
        if (newChatBtn && isVisible(newChatBtn)) {
          const prevHref = window.location.href;
          const prevInput = queryFirst(adapter.inputSelectors);
          const hadNonFreshUrl = !isFreshChatUrl();
          newChatBtn.click();
          await waitForCondition(
            () => {
              const el = queryFirst(adapter.inputSelectors);
              if (!el || !isVisible(el)) return null;
              if (window.location.href !== prevHref || el !== prevInput) {
                return el;
              }
              return null;
            },
            hadNonFreshUrl ? 800 : 180,
            { childList: true, subtree: true }
          );
        }
      }

      const inputEl = await waitForCondition(
        () => {
          const el = queryFirst(adapter.inputSelectors);
          return el && isVisible(el) ? el : null;
        },
        8000,
        {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["style", "class", "hidden"],
        }
      );

      if (!inputEl) {
        state.lastReportedStatus = "attention_needed";
        emitBridgeEvent("attention_needed", "Chat input box not found");
        emitChunk(requestId, "", true, "AUTH_REQUIRED: Chat input box not found");
        return false;
      }

      const maxInline = Number(adapter.maxInlineChars || 15000);
      if (typeof promptText === "string" && promptText.length > maxInline) {
        await attachContextFile(inputEl, promptText, adapter);
      } else {
        setInputText(inputEl, String(promptText || ""));
      }

      const sendBtn = await waitForCondition(
        () => {
          const candidate = queryFirst(adapter.sendButtonSelectors);
          if (
            candidate &&
            isVisible(candidate) &&
            !candidate.disabled &&
            candidate.getAttribute("aria-disabled") !== "true"
          ) {
            return candidate;
          }
          return null;
        },
        1200,
        {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["disabled", "aria-disabled", "class"],
        }
      );

      state.hasSentMessageInTab = true;
      if (sendBtn) {
        sendBtn.click();
      } else {
        // Fallback: Enter key submission
        inputEl.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "Enter",
            code: "Enter",
            keyCode: 13,
            which: 13,
            bubbles: true,
            cancelable: true,
          })
        );
      }
      return true;
    } catch (err) {
      emitChunk(requestId, "", true, "BRIDGE_ERROR: " + (err && err.message ? err.message : String(err)));
      return false;
    }
  }

  function detectPageState(force) {
    const adapter = getAdapter();
    const href = String(window.location.href || "");

    // Fast string URL check before any DOM queries/reflows
    const onLoginUrl = (adapter.loginUrlPatterns || []).some((p) => p && href.includes(p));
    if (onLoginUrl) {
      if (force || state.lastReportedStatus !== "login_required") {
        state.lastReportedStatus = "login_required";
        emitBridgeEvent("login_required", "Login page detected: " + href);
      }
      return;
    }

    // Check Cloudflare Turnstile / CAPTCHA
    const captchaEl = queryFirst(adapter.captchaSelectors);
    if (captchaEl) {
      if (force || state.lastReportedStatus !== "attention_needed") {
        state.lastReportedStatus = "attention_needed";
        emitBridgeEvent("attention_needed", "CAPTCHA or Cloudflare verification detected");
      }
      return;
    }

    // Check explicit login DOM elements
    const loginDomEl = queryFirst(adapter.loginDomSelectors);
    if (loginDomEl && isVisible(loginDomEl)) {
      if (force || state.lastReportedStatus !== "login_required") {
        state.lastReportedStatus = "login_required";
        emitBridgeEvent("login_required", "Login page detected: " + href);
      }
      return;
    }

    // Check if chat input box is ready
    const inputEl = queryFirst(adapter.inputSelectors);
    if (inputEl && isVisible(inputEl)) {
      if (force || state.lastReportedStatus !== "ready") {
        state.lastReportedStatus = "ready";
        emitBridgeEvent("ready", href);
      }
    }
  }

  function startDomWatcher() {
    let debounceTimer = null;
    const scheduleDetect = () => {
      // Pause DOM layout checks (getComputedStyle/getBoundingClientRect) while streaming
      if (state.activeRequestId !== null) return;
      if (debounceTimer) return;
      debounceTimer = setTimeout(() => {
        debounceTimer = null;
        if (state.activeRequestId !== null) return;
        try {
          detectPageState();
        } catch (_) {}
      }, 350);
    };

    scheduleDetect();
    try {
      const observer = new MutationObserver(scheduleDetect);
      if (document.documentElement) {
        observer.observe(document.documentElement, {
          childList: true,
          subtree: true,
        });
      }
    } catch (_) {}
    setInterval(() => {
      if (state.activeRequestId !== null) return;
      try {
        detectPageState();
      } catch (_) {}
    }, 5000);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", startDomWatcher, { once: true });
  } else {
    startDomWatcher();
  }

  window.__EAA_BRIDGE__ = {
    sendPrompt,
    detectPageState,
    version: "1.0.1",
  };
  } catch (err) {
    console.warn("[EAA Bridge] initialization error:", err);
  }
})();
