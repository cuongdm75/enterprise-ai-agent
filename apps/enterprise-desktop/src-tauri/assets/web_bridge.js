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
    supportsFileUpload: true,
    captchaSelectors: ["iframe[src*='challenges.cloudflare.com']", "#cf-turnstile", ".cf-turnstile"],
    loginDomSelectors: [],
    loginUrlPatterns: ["/login", "accounts.google.com"],
    modelPickerSelectors: [],
    modelOptionSelectors: ["[role='menuitemradio']", "[role='menuitem']", "[role='option']"],
    currentModelSelectors: [],
    knownModels: [],
    maxInlineChars: 32000,
  };

  let cachedAdapter = null;
  let cachedRawAdapter = undefined;

  function getAdapter() {
    const raw = window.__EAA_WEB_ADAPTER__;
    if (cachedAdapter && cachedRawAdapter === raw) {
      return cachedAdapter;
    }
    cachedRawAdapter = raw;
    cachedAdapter = Object.assign({}, DEFAULT_ADAPTER, raw || {});
    return cachedAdapter;
  }

  const CMD_WEB_STREAM_CHUNK = "plugin:web-bridge|on_web_stream_chunk";
  const CMD_WEB_BRIDGE_EVENT = "plugin:web-bridge|on_web_bridge_event";

  function tauriInvoke(cmd, args) {
    try {
      let promise = null;
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
        promise = window.__TAURI__.core.invoke(cmd, args);
      } else if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {
        promise = window.__TAURI_INTERNALS__.invoke(cmd, args);
      }
      if (promise && typeof promise.catch === "function") {
        return promise.catch((err) => {
          console.warn("[EAA Bridge] invoke rejected:", cmd, err);
          return null;
        });
      }
      return Promise.resolve(promise);
    } catch (err) {
      console.warn("[EAA Bridge] invoke failed:", cmd, err);
    }
    return Promise.resolve(null);
  }

  const state = {
    activeRequestId: null,
    streamBoundRequestId: null,
    activeReader: null,
    activeReaderRequestId: null,
    activeXhr: null,
    activeXhrRequestId: null,
    streamStartWatchdog: null,
    lastReportedStatus: null,
    streamCompletedForRequest: false,
    hasSentMessageInTab: false,
    hasEmittedFirstDelta: false,
    lastDiscoveredActiveModel: null,
    lastSelectedModelKey: null,
    pendingDelta: "",
    flushTimer: null,
    ipcChain: Promise.resolve(),
  };

  function clearStreamStartWatchdog() {
    if (state.streamStartWatchdog) {
      clearTimeout(state.streamStartWatchdog);
      state.streamStartWatchdog = null;
    }
  }

  function abortRequest(requestId) {
    const reqId = requestId ? String(requestId) : null;
    if (reqId && state.activeRequestId && state.activeRequestId !== reqId) {
      return false;
    }
    clearStreamStartWatchdog();
    if (state.flushTimer) {
      clearTimeout(state.flushTimer);
      state.flushTimer = null;
    }
    state.pendingDelta = "";
    if (state.activeReader && (!reqId || state.activeReaderRequestId === reqId)) {
      const readerToCancel = state.activeReader;
      state.activeReader = null;
      state.activeReaderRequestId = null;
      try {
        readerToCancel.cancel().catch(() => {});
      } catch (_) {}
    }
    if (state.activeXhr && (!reqId || state.activeXhrRequestId === reqId)) {
      state.activeXhr = null;
      state.activeXhrRequestId = null;
    }
    if (!reqId || state.activeRequestId === reqId) {
      state.activeRequestId = null;
    }
    if (!reqId || state.streamBoundRequestId === reqId) {
      state.streamBoundRequestId = null;
    }
    return true;
  }

  function enqueueInvokeChunk(requestId, delta, isDone, error) {
    const payload = {
      requestId: String(requestId),
      delta: delta || "",
      isDone: Boolean(isDone),
      error: error ? String(error) : null,
    };
    state.ipcChain = state.ipcChain
      .then(() => tauriInvoke(CMD_WEB_STREAM_CHUNK, payload))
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
    // Ignore stale chunks from an already-superseded or aborted request
    if (state.activeRequestId !== reqId && !isDone && !error) {
      return;
    }
    if (delta) {
      state.pendingDelta += delta;
    }
    if (isDone || error) {
      flushChunkBuffer(reqId, isDone, error);
      if (state.activeRequestId === reqId) {
        state.activeRequestId = null;
      }
      if (state.streamBoundRequestId === reqId) {
        state.streamBoundRequestId = null;
      }
      return;
    }
    // Adaptive batching: flush first non-empty token immediately for minimum TTFT,
    // then flush when >= 128 chars accumulate or after a 16ms (~60fps) tick.
    if (!state.hasEmittedFirstDelta && state.pendingDelta) {
      state.hasEmittedFirstDelta = true;
      flushChunkBuffer(reqId, false, null);
      return;
    }
    if (state.pendingDelta.length >= 128) {
      flushChunkBuffer(reqId, false, null);
      return;
    }
    if (!state.flushTimer) {
      state.flushTimer = setTimeout(() => {
        state.flushTimer = null;
        if (state.activeRequestId === reqId) {
          flushChunkBuffer(reqId, false, null);
        }
      }, 16);
    }
  }

  function emitBridgeEvent(eventName, detail) {
    const adapter = getAdapter();
    tauriInvoke(CMD_WEB_BRIDGE_EVENT, {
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

  function computeCumulativeDelta(fullText, streamCtx) {
    if (typeof fullText !== "string" || !fullText) return "";
    const prev = (streamCtx && streamCtx.lastCumulativeText) || "";
    if (fullText === prev) return "";
    if (!prev) {
      if (streamCtx) streamCtx.lastCumulativeText = fullText;
      return fullText;
    }
    if (fullText.length < prev.length && prev.startsWith(fullText)) {
      return "";
    }
    if (fullText.startsWith(prev)) {
      const delta = fullText.slice(prev.length);
      if (streamCtx) streamCtx.lastCumulativeText = fullText;
      return delta;
    }
    // Find longest common prefix in case of minor formatting normalization
    let i = 0;
    const minLen = Math.min(prev.length, fullText.length);
    while (i < minLen && prev.charCodeAt(i) === fullText.charCodeAt(i)) {
      i++;
    }
    const delta = fullText.slice(i);
    if (streamCtx) streamCtx.lastCumulativeText = fullText;
    return delta;
  }

  const CHATGPT_PARTS_PREFIX = "/message/content/parts/";

  function isChatGptContentPointer(pointer) {
    if (typeof pointer !== "string" || !pointer) return true;
    if (pointer === "/message/content/parts/0") return true;
    if (!pointer.startsWith(CHATGPT_PARTS_PREFIX)) return false;
    const len = pointer.length;
    if (len === CHATGPT_PARTS_PREFIX.length) return false;
    for (let i = CHATGPT_PARTS_PREFIX.length; i < len; i++) {
      const c = pointer.charCodeAt(i);
      if (c < 48 || c > 57) return false;
    }
    return true;
  }

  function parseChatGptPayload(rawJson, streamCtx) {
    try {
      const data = JSON.parse(rawJson);
      if (typeof data.p === "string" && streamCtx) {
        streamCtx.lastChatGptPointer = data.p;
      }
      const effectivePointer =
        typeof data.p === "string"
          ? data.p
          : streamCtx
            ? streamCtx.lastChatGptPointer
            : "";

      // Newer ChatGPT delta patch format: { o: "append", p: "/message/content/parts/0", v: "text" } or { v: "text" }
      if (typeof data.v === "string" && (!data.o || data.o === "append")) {
        if (effectivePointer === "/message/status" && data.v === "finished_successfully") {
          return { delta: "", done: true };
        }
        if (isChatGptContentPointer(effectivePointer)) {
          return { delta: data.v, done: false };
        }
        return { delta: "", done: false };
      }
      if (Array.isArray(data.v)) {
        let combined = "";
        let done = false;
        for (const patch of data.v) {
          if (!patch) continue;
          const patchPtr = typeof patch.p === "string" ? patch.p : effectivePointer;
          if (patchPtr === "/message/status" && patch.v === "finished_successfully") {
            done = true;
            continue;
          }
          if (
            typeof patch.v === "string" &&
            (!patch.o || patch.o === "append") &&
            isChatGptContentPointer(patchPtr)
          ) {
            combined += patch.v;
          }
        }
        if (combined || done) {
          return { delta: combined, done };
        }
      }
      // Classic ChatGPT SSE format: { message: { author: { role: "assistant" }, content: { parts: [...] }, status: "..." } }
      const msg = data.message;
      if (msg && msg.author && msg.author.role === "assistant") {
        const parts = msg.content && Array.isArray(msg.content.parts) ? msg.content.parts : null;
        if (parts && parts.length > 0 && typeof parts[0] === "string") {
          const delta = computeCumulativeDelta(parts[0], streamCtx);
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
      let latestText = null;
      for (const item of outer) {
        if (Array.isArray(item) && item[0] === "wrb.fr" && typeof item[2] === "string") {
          const inner = JSON.parse(item[2]);
          // Common path: inner[4][0][1][0] holds the cumulative assistant response string
          if (Array.isArray(inner) && Array.isArray(inner[4]) && Array.isArray(inner[4][0])) {
            const candidate = inner[4][0];
            if (Array.isArray(candidate[1])) {
              const parts = candidate[1].filter((p) => typeof p === "string");
              if (parts.length > 0) {
                latestText = parts.join("");
              }
            } else if (typeof candidate[1] === "string") {
              latestText = candidate[1];
            }
          }
        }
      }
      return latestText;
    } catch (_) {
      // Ignore length prefixes or non-JSON lines
    }
    return null;
  }

  function processStreamLine(rawLine, requestId, adapter, streamCtx) {
    const line = rawLine.trim();
    if (!line) return false;

    if (adapter.streamFormat === "gemini_batch") {
      if (line === ")]}'" || /^\d+$/.test(line)) return false;
      const fullText = extractGeminiTextFromEnvelope(line);
      if (fullText !== null) {
        const delta = computeCumulativeDelta(fullText, streamCtx);
        if (delta) {
          emitChunk(requestId, delta, false, null);
        }
      }
      return false;
    }

    // SSE formats (ChatGPT & Claude)
    if (!line.startsWith("data:")) return false;
    const payload = line.slice(5).trim();
    if (!payload) return false;

    if (payload === "[DONE]") {
      emitChunk(requestId, "", true, null);
      return true;
    }

    const parsed =
      adapter.streamFormat === "claude_sse"
        ? parseClaudePayload(payload)
        : parseChatGptPayload(payload, streamCtx);

    if (parsed.error) {
      emitChunk(requestId, "", true, parsed.error);
      return true;
    }
    if (parsed.delta) {
      emitChunk(requestId, parsed.delta, false, null);
    }
    if (parsed.done) {
      emitChunk(requestId, "", true, null);
      return true;
    }
    return false;
  }

  async function consumeClonedStream(response, requestId) {
    const adapter = getAdapter();
    const status = response.status;
    const streamCtx = {
      lastCumulativeText: "",
      lastChatGptPointer: "",
    };
    clearStreamStartWatchdog();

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
    state.activeReader = reader;
    state.activeReaderRequestId = requestId;
    const decoder = new TextDecoder("utf-8");
    let buffer = "";
    let finished = false;

    const processLine = (rawLine) => {
      if (processStreamLine(rawLine, requestId, adapter, streamCtx)) {
        finished = true;
      }
    };

    try {
      while (true) {
        if (state.activeRequestId !== requestId) {
          finished = true;
          try {
            await reader.cancel();
          } catch (_) {}
          break;
        }
        const { value, done } = await reader.read();
        if (done) break;
        if (state.activeRequestId !== requestId) {
          finished = true;
          try {
            await reader.cancel();
          } catch (_) {}
          break;
        }
        buffer += decoder.decode(value, { stream: true });

        let nlIdx = buffer.indexOf("\n");
        if (nlIdx !== -1) {
          let start = 0;
          while (nlIdx !== -1) {
            const rawLine = buffer.slice(start, nlIdx);
            processLine(rawLine);
            if (finished) break;
            start = nlIdx + 1;
            nlIdx = buffer.indexOf("\n", start);
          }
          buffer = finished ? "" : buffer.slice(start);
        }
        if (finished) break;
      }

      // Flush remaining UTF-8 bytes and any trailing line lacking a final newline
      if (!finished && state.activeRequestId === requestId) {
        buffer += decoder.decode();
        if (buffer.trim()) {
          let start = 0;
          let nlIdx = buffer.indexOf("\n");
          while (nlIdx !== -1) {
            processLine(buffer.slice(start, nlIdx));
            if (finished) break;
            start = nlIdx + 1;
            nlIdx = buffer.indexOf("\n", start);
          }
          if (!finished && start < buffer.length) {
            processLine(buffer.slice(start));
          }
        }
      }

      if (!finished && state.activeRequestId === requestId) {
        emitChunk(requestId, "", true, null);
      }
    } catch (err) {
      if (!finished && state.activeRequestId === requestId) {
        emitChunk(requestId, "", true, "STREAM_ERROR: " + (err && err.message ? err.message : String(err)));
      }
    } finally {
      if (state.activeReader === reader) {
        state.activeReader = null;
        state.activeReaderRequestId = null;
      }
      if (state.streamBoundRequestId === requestId) {
        state.streamBoundRequestId = null;
      }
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
      if (!reqId || state.streamBoundRequestId === reqId || !matchesStreamUrl(urlStr)) {
        return originalFetch(input, init);
      }
      state.streamBoundRequestId = reqId;

      return originalFetch(input, init)
        .then((response) => {
          try {
            const cloned = response.clone();
            consumeClonedStream(cloned, reqId);
          } catch (err) {
            if (state.streamBoundRequestId === reqId) {
              state.streamBoundRequestId = null;
            }
            emitChunk(reqId, "", true, "CLONE_ERROR: " + String(err));
          }
          return response;
        })
        .catch((err) => {
          if (state.streamBoundRequestId === reqId) {
            state.streamBoundRequestId = null;
          }
          if (state.activeRequestId === reqId) {
            emitChunk(
              reqId,
              "",
              true,
              "FETCH_ERROR: " + (err && err.message ? err.message : String(err))
            );
          }
          throw err;
        });
    };
  }

  // Also intercept XMLHttpRequest for providers (notably Google Gemini / Wiz `StreamGenerate`)
  // that stream responses over XHR `onprogress` rather than `window.fetch`.
  // Fast-path: zero overhead when no EAA request is active or URL does not match.
  if (typeof window.XMLHttpRequest === "function" && window.XMLHttpRequest.prototype) {
    const origXhrOpen = window.XMLHttpRequest.prototype.open;
    const origXhrSend = window.XMLHttpRequest.prototype.send;

    window.XMLHttpRequest.prototype.open = function (method, url) {
      try {
        this.__eaaUrl = typeof url === "string" ? url : String(url || "");
      } catch (_) {
        this.__eaaUrl = "";
      }
      return origXhrOpen.apply(this, arguments);
    };

    window.XMLHttpRequest.prototype.send = function () {
      const urlStr = this.__eaaUrl || "";
      const reqId = state.activeRequestId;
      if (!reqId || state.streamBoundRequestId === reqId || !matchesStreamUrl(urlStr)) {
        return origXhrSend.apply(this, arguments);
      }

      const xhr = this;
      const adapter = getAdapter();
      state.streamBoundRequestId = reqId;
      state.activeXhr = xhr;
      state.activeXhrRequestId = reqId;
      clearStreamStartWatchdog();

      const streamCtx = {
        lastCumulativeText: "",
        lastChatGptPointer: "",
      };
      let processedLen = 0;
      let lineBuffer = "";
      let finished = false;
      let checkedStatus = false;

      const cleanupXhr = () => {
        if (state.activeXhr === xhr) {
          state.activeXhr = null;
          state.activeXhrRequestId = null;
        }
        if (state.streamBoundRequestId === reqId) {
          state.streamBoundRequestId = null;
        }
        state.streamCompletedForRequest = true;
      };

      const drainAvailableText = (flushTail) => {
        if (finished || state.activeRequestId !== reqId) return;
        if (!checkedStatus && xhr.readyState >= 2 && xhr.status > 0) {
          checkedStatus = true;
          if (xhr.status === 429) {
            finished = true;
            emitChunk(reqId, "", true, "RATE_LIMITED: HTTP 429");
            cleanupXhr();
            return;
          }
          if (xhr.status === 401 || xhr.status === 403) {
            finished = true;
            emitBridgeEvent("attention_needed", "HTTP " + xhr.status + " auth required");
            emitChunk(reqId, "", true, "AUTH_REQUIRED: HTTP " + xhr.status);
            cleanupXhr();
            return;
          }
        }
        let text = "";
        try {
          if (xhr.responseType === "" || xhr.responseType === "text") {
            text = xhr.responseText || "";
          }
        } catch (_) {
          return;
        }
        if (text.length > processedLen) {
          lineBuffer += text.slice(processedLen);
          processedLen = text.length;
          let nlIdx = lineBuffer.indexOf("\n");
          if (nlIdx !== -1) {
            let start = 0;
            while (nlIdx !== -1) {
              if (processStreamLine(lineBuffer.slice(start, nlIdx), reqId, adapter, streamCtx)) {
                finished = true;
                break;
              }
              start = nlIdx + 1;
              nlIdx = lineBuffer.indexOf("\n", start);
            }
            lineBuffer = finished ? "" : lineBuffer.slice(start);
          }
        }
        if (flushTail && !finished && state.activeRequestId === reqId) {
          if (lineBuffer.trim()) {
            if (processStreamLine(lineBuffer, reqId, adapter, streamCtx)) {
              finished = true;
            }
            lineBuffer = "";
          }
          if (!finished && state.activeRequestId === reqId) {
            finished = true;
            emitChunk(reqId, "", true, null);
          }
          cleanupXhr();
        }
      };

      xhr.addEventListener("progress", () => drainAvailableText(false));
      xhr.addEventListener("readystatechange", () => {
        if (xhr.readyState === 3) {
          drainAvailableText(false);
        } else if (xhr.readyState === 4) {
          if (xhr.status === 0 && !finished && state.activeRequestId === reqId) {
            finished = true;
            emitChunk(reqId, "", true, "XHR_NETWORK_ERROR: status 0");
            cleanupXhr();
          } else {
            drainAvailableText(true);
          }
        }
      });
      xhr.addEventListener("error", () => {
        if (!finished && state.activeRequestId === reqId) {
          finished = true;
          emitChunk(reqId, "", true, "XHR_ERROR: network request failed");
          cleanupXhr();
        }
      });
      xhr.addEventListener("abort", () => {
        if (!finished && state.activeRequestId === reqId) {
          finished = true;
          emitChunk(reqId, "", true, "XHR_ABORTED");
          cleanupXhr();
        }
      });
      xhr.addEventListener("timeout", () => {
        if (!finished && state.activeRequestId === reqId) {
          finished = true;
          emitChunk(reqId, "", true, "XHR_TIMEOUT");
          cleanupXhr();
        }
      });

      return origXhrSend.apply(this, arguments);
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
    if (!el || !el.isConnected) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === "none" || style.visibility === "hidden") return false;
    // Hidden background WebViews on Windows WebView2 can report 0x0 bounding rects
    // even when the SPA chat input is mounted and interactive.
    if (document.hidden || document.visibilityState === "hidden") {
      return !el.hasAttribute("hidden");
    }
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  }

  function normalizeModelToken(str) {
    return String(str || "")
      .toLowerCase()
      .replace(/[^a-z0-9.]+/g, " ")
      .trim();
  }

  function slugifyModelLabel(str) {
    return String(str || "")
      .toLowerCase()
      .replace(/[^a-z0-9.]+/g, "-")
      .replace(/^-+|-+$/g, "");
  }

  function extractCleanLabel(el) {
    if (!el) return "";
    const aria = (el.getAttribute("aria-label") || "").trim();
    const raw = (el.innerText || el.textContent || "").trim();
    const firstLine = raw
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean)[0];
    const candidate = firstLine || aria;
    return candidate.replace(/\s+/g, " ").trim().slice(0, 80);
  }

  function readCurrentModelLabel(adapter) {
    const el = queryFirst(adapter.currentModelSelectors || adapter.modelPickerSelectors);
    if (!el) return null;
    const label = extractCleanLabel(el);
    return label || null;
  }

  function patternsForTargetModel(targetModel, adapter) {
    const raw = String(targetModel || "").trim();
    if (!raw) return [];
    const normTarget = normalizeModelToken(raw);
    const patterns = [normTarget];
    const known = Array.isArray(adapter.knownModels) ? adapter.knownModels : [];
    for (const km of known) {
      if (!km) continue;
      const kmId = normalizeModelToken(km.id);
      const kmLabel = normalizeModelToken(km.label);
      if (kmId === normTarget || kmLabel === normTarget || normTarget.includes(kmId)) {
        if (kmLabel) patterns.push(kmLabel);
        if (Array.isArray(km.matchPatterns)) {
          for (const p of km.matchPatterns) {
            const np = normalizeModelToken(p);
            if (np) patterns.push(np);
          }
        }
      }
    }
    return Array.from(new Set(patterns.filter(Boolean)));
  }

  function scoreModelCandidate(candidateText, patterns) {
    const norm = normalizeModelToken(candidateText);
    if (!norm) return 0;
    let best = 0;
    for (const pat of patterns) {
      if (!pat) continue;
      if (norm === pat) {
        best = Math.max(best, 100);
      } else if (norm.includes(pat)) {
        best = Math.max(best, 70 + Math.min(20, pat.length));
      } else {
        const patTokens = pat.split(" ").filter(Boolean);
        if (patTokens.length > 0 && patTokens.every((t) => norm.includes(t))) {
          best = Math.max(best, 55 + patTokens.length * 5);
        }
      }
    }
    return best;
  }

  function queryAllModelOptions(adapter) {
    const selectors = adapter.modelOptionSelectors || [
      "[role='menuitemradio']",
      "[role='menuitem']",
      "[role='option']",
    ];
    const seen = new Set();
    const out = [];
    for (const sel of selectors) {
      try {
        const nodes = document.querySelectorAll(sel);
        for (const node of nodes) {
          if (!seen.has(node) && isVisible(node)) {
            seen.add(node);
            const label = extractCleanLabel(node);
            if (label && label.length >= 2) {
              out.push({ el: node, label });
            }
          }
        }
      } catch (_) {}
    }
    return out;
  }

  async function discoverModels(openMenu) {
    const adapter = getAdapter();
    const activeModel = readCurrentModelLabel(adapter);
    const models = [];

    if (openMenu && state.activeRequestId === null) {
      const picker = queryFirst(adapter.modelPickerSelectors);
      if (picker && isVisible(picker)) {
        try {
          picker.click();
          const options = await waitForCondition(
            () => {
              const found = queryAllModelOptions(adapter);
              return found.length > 0 ? found : null;
            },
            550,
            { childList: true, subtree: true, attributes: true }
          );
          if (Array.isArray(options)) {
            const seenIds = new Set();
            for (const opt of options) {
              const id = slugifyModelLabel(opt.label);
              if (!id || seenIds.has(id)) continue;
              seenIds.add(id);
              const isSelected =
                opt.el.getAttribute("aria-checked") === "true" ||
                opt.el.getAttribute("aria-selected") === "true" ||
                (activeModel && normalizeModelToken(opt.label) === normalizeModelToken(activeModel));
              models.push({
                id,
                label: opt.label,
                isActive: Boolean(isSelected),
              });
            }
          }
          // Close menu cleanly without triggering submission
          document.dispatchEvent(
            new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true })
          );
        } catch (_) {}
      }
    }

    state.lastDiscoveredActiveModel = activeModel;
    emitBridgeEvent(
      "models_discovered",
      JSON.stringify({ activeModel, models })
    );
    return { activeModel, models };
  }

  async function selectModel(targetModel, opts) {
    const adapter = getAdapter();
    const silentIfAlreadySelected = Boolean(opts && opts.silentIfAlreadySelected);
    const emitSelected = (activeLabel, models) => {
      emitBridgeEvent(
        "model_selected",
        JSON.stringify({
          activeModel: activeLabel || readCurrentModelLabel(adapter),
          models: Array.isArray(models) ? models : [],
        })
      );
    };
    const raw = String(targetModel || "").trim();
    if (!raw || raw.toLowerCase() === "default") {
      if (!silentIfAlreadySelected) emitSelected(null, []);
      return true;
    }
    const normRaw = normalizeModelToken(raw);
    const patterns = patternsForTargetModel(raw, adapter);
    if (patterns.length === 0) {
      if (!silentIfAlreadySelected) emitSelected(null, []);
      return true;
    }

    const currentLabel = readCurrentModelLabel(adapter);
    if (currentLabel && scoreModelCandidate(currentLabel, patterns) >= 70) {
      state.lastSelectedModelKey = normRaw;
      if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
      return true;
    }

    const picker = queryFirst(adapter.modelPickerSelectors);
    if (!picker || !isVisible(picker)) {
      if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
      return false;
    }

    try {
      picker.click();
      const options = await waitForCondition(
        () => {
          const found = queryAllModelOptions(adapter);
          return found.length > 0 ? found : null;
        },
        650,
        { childList: true, subtree: true, attributes: true }
      );
      if (!Array.isArray(options) || options.length === 0) {
        document.dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true })
        );
        if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
        return false;
      }

      let bestOpt = null;
      let bestScore = 0;
      for (const opt of options) {
        const s = scoreModelCandidate(opt.label, patterns);
        if (s > bestScore) {
          bestScore = s;
          bestOpt = opt;
        }
      }

      if (bestOpt && bestScore >= 55) {
        bestOpt.el.click();
        await waitForCondition(
          () => {
            const updated = readCurrentModelLabel(adapter);
            return updated && updated !== currentLabel ? updated : null;
          },
          350,
          { childList: true, subtree: true, characterData: true }
        );
        const afterLabel = readCurrentModelLabel(adapter) || bestOpt.label;
        state.lastDiscoveredActiveModel = afterLabel;
        state.lastSelectedModelKey = normRaw;
        emitSelected(
          afterLabel,
          options.map((o) => ({
            id: slugifyModelLabel(o.label),
            label: o.label,
            isActive: o === bestOpt,
          }))
        );
        return true;
      }

      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true })
      );
      if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
      return false;
    } catch (_) {
      if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
      return false;
    }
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
      // ContentEditable (ProseMirror / Quill / ChatGPT div#prompt-textarea):
      // Place selection inside `el` before dispatching paste/insertText so Angular/Quill
      // (Gemini) and React/ProseMirror (ChatGPT/Claude) register the text change immediately.
      el.textContent = "";
      try {
        const sel = window.getSelection && window.getSelection();
        if (sel) {
          const range = document.createRange();
          range.selectNodeContents(el);
          range.collapse(false);
          sel.removeAllRanges();
          sel.addRange(range);
        }
      } catch (_) {}
      let inserted = false;
      try {
        const dt = new DataTransfer();
        dt.setData("text/plain", text);
        const pasteEvent = new ClipboardEvent("paste", {
          bubbles: true,
          cancelable: true,
          clipboardData: dt,
        });
        el.dispatchEvent(pasteEvent);
        if (el.textContent && el.textContent.trim().length > 0) {
          inserted = true;
        }
      } catch (_) {}

      if (!inserted) {
        try {
          document.execCommand("selectAll", false, null);
          document.execCommand("insertText", false, text);
          if (el.textContent && el.textContent.trim().length > 0) {
            inserted = true;
          }
        } catch (_) {}
      }

      if (!inserted) {
        el.textContent = text;
        el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
      } else {
        try {
          el.dispatchEvent(new Event("input", { bubbles: true }));
        } catch (_) {}
      }
    }
  }

  const ATTACHMENT_SELECTORS = [
    "button[aria-label*='Remove']",
    "[data-testid*='attachment']",
    ".file-attachment",
    ".attachment-chip",
    "[aria-label*='context.txt']",
  ];

  async function attachContextFile(inputEl, promptText, adapter) {
    const file = new File([promptText], "context.txt", { type: "text/plain" });
    const dt = new DataTransfer();
    dt.items.add(file);

    // Dispatch ONLY a single primary upload mechanism to avoid duplicate attachments:
    // dedicated file input if present, otherwise a single paste event onto the editor.
    let dispatched = false;
    const fileInput = queryFirst(adapter.fileInputSelectors);
    if (fileInput) {
      try {
        fileInput.files = dt.files;
        fileInput.dispatchEvent(new Event("change", { bubbles: true }));
        dispatched = true;
      } catch (_) {}
    }

    if (!dispatched) {
      try {
        const pasteEvent = new ClipboardEvent("paste", {
          bubbles: true,
          cancelable: true,
          clipboardData: dt,
        });
        inputEl.dispatchEvent(pasteEvent);
        dispatched = true;
      } catch (_) {}
    }

    if (!dispatched) {
      setInputText(inputEl, promptText);
      return;
    }

    const attached = await waitForCondition(
      () => Boolean(queryFirst(ATTACHMENT_SELECTORS)),
      600,
      {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["disabled", "aria-disabled", "class"],
      }
    );
    if (attached) {
      setInputText(
        inputEl,
        "Please read the attached context.txt file and respond strictly following all instructions inside it."
      );
    } else {
      // Fallback: if the web UI did not accept programmatic file upload,
      // inject the full prompt inline so skill & tool instructions are never silently dropped.
      setInputText(inputEl, promptText);
    }
  }

  async function sendPrompt(requestId, promptText, isNewChat, targetModel) {
    const adapter = getAdapter();
    // Abort any stale reader from a previous request before starting a new one
    abortRequest(null);
    state.pendingDelta = "";
    state.activeRequestId = String(requestId);
    state.streamBoundRequestId = null;
    state.streamCompletedForRequest = false;
    state.hasEmittedFirstDelta = false;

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
            hadNonFreshUrl ? 700 : 160,
            { childList: true, subtree: true }
          );
        }
      }

      if (targetModel && typeof targetModel === "string") {
        const trimmedTarget = targetModel.trim();
        if (trimmedTarget) {
          const normTarget = normalizeModelToken(trimmedTarget);
          if (isNewChat || state.lastSelectedModelKey !== normTarget) {
            await selectModel(trimmedTarget, { silentIfAlreadySelected: true });
          }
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

      const maxInline = Number(adapter.maxInlineChars || 32000);
      const supportsUpload =
        adapter.supportsFileUpload !== false &&
        adapter.provider !== "gemini_web";
      if (supportsUpload && typeof promptText === "string" && promptText.length > maxInline) {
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

      // Event-driven stream-start watchdog: if no fetch/XHR stream endpoint matched within
      // 12s after submit, inspect page state once to surface login/CAPTCHA redirects early.
      const submittedReqId = String(requestId);
      clearStreamStartWatchdog();
      state.streamStartWatchdog = setTimeout(() => {
        state.streamStartWatchdog = null;
        if (
          state.activeRequestId === submittedReqId &&
          state.streamBoundRequestId !== submittedReqId &&
          !state.streamCompletedForRequest
        ) {
          try {
            detectPageState(true);
          } catch (_) {}
        }
      }, 12000);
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
    if (inputEl) {
      // Avoid forced layout reflows (getComputedStyle/getBoundingClientRect) on periodic
      // idle checks when already reported ready and the input remains connected.
      const readyNow =
        (!force && state.lastReportedStatus === "ready" && inputEl.isConnected) ||
        isVisible(inputEl);
      if (readyNow) {
        if (force || state.lastReportedStatus !== "ready") {
          state.lastReportedStatus = "ready";
          emitBridgeEvent("ready", href);
        }
        if (force || !state.lastDiscoveredActiveModel) {
          const activeModel = readCurrentModelLabel(adapter);
          if (activeModel && activeModel !== state.lastDiscoveredActiveModel) {
            state.lastDiscoveredActiveModel = activeModel;
            emitBridgeEvent(
              "models_discovered",
              JSON.stringify({ activeModel, models: [] })
            );
          }
        }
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

    // Run an immediate detection pass on startup to avoid a 350ms cold-start delay.
    try {
      detectPageState();
    } catch (_) {}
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
    abortRequest,
    detectPageState,
    discoverModels,
    selectModel,
    getActiveModel: () => readCurrentModelLabel(getAdapter()),
    version: "1.2.0",
  };
  } catch (err) {
    console.warn("[EAA Bridge] initialization error:", err);
  }
})();
