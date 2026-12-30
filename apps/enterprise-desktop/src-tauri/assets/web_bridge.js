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
    keepAwakeWhenHidden: false,
  };

  const BRIDGE_VERSION = "1.4.0";

  // Capture native Document.prototype visibility getters before any keep-awake override.
  const nativeHiddenGetter = (() => {
    try {
      const desc =
        typeof Document !== "undefined" && Document.prototype
          ? Object.getOwnPropertyDescriptor(Document.prototype, "hidden")
          : null;
      return desc && typeof desc.get === "function" ? desc.get : null;
    } catch (_) {
      return null;
    }
  })();

  const nativeVisibilityStateGetter = (() => {
    try {
      const desc =
        typeof Document !== "undefined" && Document.prototype
          ? Object.getOwnPropertyDescriptor(Document.prototype, "visibilityState")
          : null;
      return desc && typeof desc.get === "function" ? desc.get : null;
    } catch (_) {
      return null;
    }
  })();

  function isNativeDocumentHidden() {
    try {
      if (nativeHiddenGetter) {
        if (nativeHiddenGetter.call(document)) return true;
      } else if (document.hidden) {
        return true;
      }
      if (nativeVisibilityStateGetter) {
        return nativeVisibilityStateGetter.call(document) === "hidden";
      }
      return document.visibilityState === "hidden";
    } catch (_) {
      return false;
    }
  }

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

  function installKeepAwakeShield() {
    try {
      if (!getAdapter().keepAwakeWhenHidden) return;
      try {
        Object.defineProperty(document, "hidden", {
          configurable: true,
          enumerable: true,
          get: () => false,
        });
      } catch (_) {}
      try {
        Object.defineProperty(document, "visibilityState", {
          configurable: true,
          enumerable: true,
          get: () => "visible",
        });
      } catch (_) {}
      if (typeof document.addEventListener === "function") {
        document.addEventListener(
          "visibilitychange",
          (ev) => {
            if (typeof syncDomWatcherVisibility === "function") {
              syncDomWatcherVisibility();
            }
            if (isNativeDocumentHidden()) {
              ev.stopImmediatePropagation();
            }
          },
          true
        );
      }
    } catch (_) {}
  }
  installKeepAwakeShield();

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
    webChannelRequestId: null,
    webChannelCtx: null,
    webChannelActiveXhrs: new Set(),
    webChannelRotateTimer: null,
    webChannelGraceStartedAt: 0,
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
    recentUnmatchedPostPaths: [],
    recentUnmatchedGetPaths: [],
    lastSubmitDiag: null,
    domFallbackObserver: null,
    domFallbackArmTimer: null,
    domFallbackPollTimer: null,
    domFallbackIdleTimer: null,
    domFallbackActiveRequestId: null,
  };

  function clearDomFallback() {
    if (state.domFallbackArmTimer) {
      clearTimeout(state.domFallbackArmTimer);
      state.domFallbackArmTimer = null;
    }
    if (state.domFallbackPollTimer) {
      clearInterval(state.domFallbackPollTimer);
      state.domFallbackPollTimer = null;
    }
    if (state.domFallbackIdleTimer) {
      clearTimeout(state.domFallbackIdleTimer);
      state.domFallbackIdleTimer = null;
    }
    if (state.domFallbackObserver) {
      try {
        state.domFallbackObserver.disconnect();
      } catch (_) {}
      state.domFallbackObserver = null;
    }
    state.domFallbackActiveRequestId = null;
  }

  function clearWebChannelRotateTimer() {
    if (state.webChannelRotateTimer) {
      clearTimeout(state.webChannelRotateTimer);
      state.webChannelRotateTimer = null;
    }
  }

  function resetWebChannelState(reqId, abortActive) {
    if (reqId && state.webChannelRequestId && state.webChannelRequestId !== reqId) {
      return;
    }
    clearWebChannelRotateTimer();
    const xhrsToAbort = abortActive ? Array.from(state.webChannelActiveXhrs) : [];
    state.webChannelActiveXhrs.clear();
    state.webChannelCtx = null;
    state.webChannelRequestId = null;
    state.webChannelGraceStartedAt = 0;
    for (const x of xhrsToAbort) {
      try {
        x.abort();
      } catch (_) {}
    }
  }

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
    clearDomFallback();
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
    let xhrToAbort = null;
    if (state.activeXhr && (!reqId || state.activeXhrRequestId === reqId)) {
      xhrToAbort = state.activeXhr;
      state.activeXhr = null;
      state.activeXhrRequestId = null;
    }
    if (!reqId || state.activeRequestId === reqId) {
      state.activeRequestId = null;
    }
    if (!reqId || state.streamBoundRequestId === reqId) {
      state.streamBoundRequestId = null;
    }
    resetWebChannelState(reqId, true);
    if (xhrToAbort) {
      try {
        xhrToAbort.abort();
      } catch (_) {}
    }
    // Break any stalled promise chain so uncollected payloads cannot stay pinned across turns.
    state.ipcChain = Promise.resolve();
    if (typeof syncDomWatcherVisibility === "function") {
      syncDomWatcherVisibility();
    }
    return true;
  }

  function enqueueInvokeChunk(requestId, delta, isDone, error, replace) {
    const payload = {
      requestId: String(requestId),
      delta: delta || "",
      isDone: Boolean(isDone),
      error: error ? String(error) : null,
    };
    if (replace) {
      payload.replace = true;
    }
    state.ipcChain = state.ipcChain
      .then(() => tauriInvoke(CMD_WEB_STREAM_CHUNK, payload))
      .catch(() => {});
  }

  function emitReplace(requestId, fullText) {
    if (!requestId || typeof fullText !== "string") return;
    const reqId = String(requestId);
    if (state.activeRequestId !== reqId) return;
    if (state.flushTimer) {
      clearTimeout(state.flushTimer);
      state.flushTimer = null;
    }
    state.pendingDelta = "";
    state.hasEmittedFirstDelta = true;
    enqueueInvokeChunk(reqId, fullText, false, null, true);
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
      clearDomFallback();
      flushChunkBuffer(reqId, isDone, error);
      const wasActive = state.activeRequestId === reqId;
      if (wasActive) {
        state.streamCompletedForRequest = true;
        state.activeRequestId = null;
        if (typeof syncDomWatcherVisibility === "function") {
          syncDomWatcherVisibility();
        }
      }
      if (state.streamBoundRequestId === reqId) {
        state.streamBoundRequestId = null;
      }
      if (state.webChannelRequestId === reqId) {
        resetWebChannelState(reqId, true);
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

  function emitHeartbeat(requestId, streamCtx, force) {
    if (!requestId) return;
    const reqId = String(requestId);
    if (state.activeRequestId !== reqId) return;
    const now = Date.now();
    if (!force && streamCtx && streamCtx.lastHeartbeatAt && now - streamCtx.lastHeartbeatAt < 3000) {
      return;
    }
    if (streamCtx) {
      streamCtx.lastHeartbeatAt = now;
    }
    const payload = {
      requestId: reqId,
      delta: "",
      isDone: false,
      error: null,
      heartbeat: true,
    };
    state.ipcChain = state.ipcChain
      .then(() => tauriInvoke(CMD_WEB_STREAM_CHUNK, payload))
      .catch(() => {});
  }

  function emitBridgeEvent(eventName, detail) {
    const adapter = getAdapter();
    tauriInvoke(CMD_WEB_BRIDGE_EVENT, {
      provider: adapter.provider,
      event: eventName,
      detail: detail ? String(detail) : null,
    });
  }

  function getUrlPathname(urlStr) {
    try {
      const u = new URL(urlStr, window.location.href);
      return u.pathname || "/";
    } catch (_) {
      return String(urlStr || "").split("?")[0].split("#")[0].replace(/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/]+/, "") || "/";
    }
  }

  function escapeRegexLiteral(str) {
    return String(str || "").replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  }

  function patternToWildcardRegexBody(pattern) {
    return String(pattern || "")
      .split("*")
      .map(escapeRegexLiteral)
      .join("[^/?#]+");
  }

  function matchesStreamUrl(urlStr, method) {
    if (!urlStr) return false;
    const adapter = getAdapter();
    const patterns = Array.isArray(adapter.streamEndpointPatterns)
      ? adapter.streamEndpointPatterns
      : [];
    const upperMethod = method ? String(method).toUpperCase() : "";
    const pathname = getUrlPathname(urlStr);

    if (adapter.streamFormat === "claude_sse") {
      if (upperMethod !== "POST") return false;
      if (/\/chat_conversations\/[^/?#]+\/completion(?:$|[/?#])/.test(pathname)) {
        return true;
      }
      if (adapter.streamFormat === "gemini_batch") {
      if (/\/v1\/processSession(?:$|[/?#])/.test(pathname)) {
        if (upperMethod !== "GET") return false;
        try {
          const u = new URL(urlStr, window.location.href);
          const typeParam = (u.searchParams.get("TYPE") || u.searchParams.get("type") || "").toLowerCase();
          return typeParam === "xmlhttp";
        } catch (_) {
          return /[?&]TYPE=xmlhttp(?:&|$)/i.test(urlStr);
        }
      }
      if (upperMethod && upperMethod !== "POST") return false;
      return patterns.some((p) => {
        if (!p || p.includes("/v1/processSession")) return false;
        if (p.includes("*")) {
          try {
            const re = new RegExp(patternToWildcardRegexBody(p));
            return re.test(urlStr);
          } catch (_) {
            return false;
          }
        }
        return urlStr.includes(p);
      });
    }

    return patterns.some((p) => {
        if (!p || !p.includes("*")) return false;
        try {
          const re = new RegExp(patternToWildcardRegexBody(p) + "(?:$|[/?#])");
          return re.test(pathname);
        } catch (_) {
          return false;
        }
      });
    }

    if (adapter.streamFormat === "chatgpt_sse") {
      if (upperMethod !== "POST") return false;
      const effectivePatterns =
        patterns.length > 0
          ? patterns
          : ["/backend-api/conversation", "/backend-api/f/conversation"];
      return effectivePatterns.some((p) => {
        if (!p) return false;
        try {
          const cleanPat = String(p).replace(/\/+$/, "");
          const re = new RegExp("^" + patternToWildcardRegexBody(cleanPat) + "\\/?$");
          return re.test(pathname);
        } catch (_) {
          return false;
        }
      });
    }

    if (adapter.streamFormat === "gemini_batch") {
      if (/\/v1\/processSession(?:$|[/?#])/.test(pathname)) {
        if (upperMethod !== "GET") return false;
        try {
          const u = new URL(urlStr, window.location.href);
          const typeParam = (u.searchParams.get("TYPE") || u.searchParams.get("type") || "").toLowerCase();
          return typeParam === "xmlhttp";
        } catch (_) {
          return /[?&]TYPE=xmlhttp(?:&|$)/i.test(urlStr);
        }
      }
      if (upperMethod && upperMethod !== "POST") return false;
      return patterns.some((p) => {
        if (!p || p.includes("/v1/processSession")) return false;
        if (p.includes("*")) {
          try {
            const re = new RegExp(patternToWildcardRegexBody(p));
            return re.test(urlStr);
          } catch (_) {
            return false;
          }
        }
        return urlStr.includes(p);
      });
    }

    return patterns.some((p) => {
      if (!p) return false;
      if (p.includes("*")) {
        try {
          const re = new RegExp(patternToWildcardRegexBody(p));
          return re.test(urlStr);
        } catch (_) {
          return false;
        }
      }
      return urlStr.includes(p);
    });
  }

  function computeCumulativeUpdate(fullText, streamCtx) {
    if (typeof fullText !== "string" || !fullText) {
      return { kind: "none", text: "" };
    }
    const prev = (streamCtx && streamCtx.lastCumulativeText) || "";
    if (fullText === prev) return { kind: "none", text: "" };
    if (!prev) {
      if (streamCtx) streamCtx.lastCumulativeText = fullText;
      return { kind: "delta", text: fullText };
    }
    if (fullText.length < prev.length && prev.startsWith(fullText)) {
      return { kind: "none", text: "" };
    }
    if (fullText.startsWith(prev)) {
      const delta = fullText.slice(prev.length);
      if (streamCtx) streamCtx.lastCumulativeText = fullText;
      return { kind: "delta", text: delta };
    }
    // Prefix mutated mid-stream (e.g. Gemini auto-linked/unlinked a partial URL):
    // emit an authoritative full-snapshot replacement so downstream parsers never
    // concatenate corrupted duplicate suffixes onto the previously emitted prefix.
    if (streamCtx) streamCtx.lastCumulativeText = fullText;
    return { kind: "replace", text: fullText };
  }

  function emitCumulativeUpdate(requestId, fullText, streamCtx) {
    const upd = computeCumulativeUpdate(fullText, streamCtx);
    if (upd.kind === "delta" && upd.text) {
      emitChunk(requestId, upd.text, false, null);
      return true;
    }
    if (upd.kind === "replace" && upd.text) {
      emitReplace(requestId, upd.text);
      return true;
    }
    return false;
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
    if (typeof pointer !== "string" || !pointer) return false;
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

  function isChatGptReasoningPointer(pointer) {
    if (typeof pointer !== "string" || !pointer) return false;
    return (
      pointer.startsWith("/message/content/thoughts") ||
      pointer.startsWith("/message/content/reasoning")
    );
  }

  function isChatGptReasoningType(contentType) {
    return contentType === "thoughts" || contentType === "reasoning_recap";
  }

  function isChatGptAllowedTextMessage(streamCtx) {
    const role = streamCtx ? streamCtx.chatGptRole : "";
    const contentType = streamCtx ? streamCtx.chatGptContentType : "";
    if (role && role !== "assistant") return false;
    if (contentType && contentType !== "text" && contentType !== "multimodal_text") {
      return false;
    }
    return true;
  }

  function updateChatGptMessageMeta(msg, streamCtx) {
    if (!msg || typeof msg !== "object" || !streamCtx) return;
    if (typeof msg.id === "string" && msg.id && msg.id !== streamCtx.chatGptMessageId) {
      streamCtx.chatGptMessageId = msg.id;
      streamCtx.lastCumulativeText = "";
      streamCtx.chatGptRole = "";
      streamCtx.chatGptContentType = "";
    }
    if (msg.author && typeof msg.author.role === "string") {
      streamCtx.chatGptRole = msg.author.role;
    }
    if (msg.content && typeof msg.content.content_type === "string") {
      streamCtx.chatGptContentType = msg.content.content_type;
    }
  }

  function applyChatGptPatchOp(patch, inheritedPointer, streamCtx, stateOut, depth) {
    if (!patch || typeof patch !== "object" || depth > 4) return;
    const patchPtr = typeof patch.p === "string" ? patch.p : inheritedPointer;
    const op = patch.o || "";

    if (patchPtr === "/message/author/role" && typeof patch.v === "string" && streamCtx) {
      streamCtx.chatGptRole = patch.v;
      return;
    }
    if (patchPtr === "/message/content/content_type" && typeof patch.v === "string" && streamCtx) {
      streamCtx.chatGptContentType = patch.v;
      if (isChatGptReasoningType(patch.v)) stateOut.heartbeat = true;
      return;
    }
    if (patchPtr === "/message/id" && typeof patch.v === "string" && streamCtx) {
      if (patch.v && patch.v !== streamCtx.chatGptMessageId) {
        streamCtx.chatGptMessageId = patch.v;
        streamCtx.lastCumulativeText = "";
      }
      return;
    }
    if (patchPtr === "/message/status" && patch.v === "finished_successfully") {
      if (isChatGptAllowedTextMessage(streamCtx)) {
        stateOut.done = true;
      } else if (streamCtx && isChatGptReasoningType(streamCtx.chatGptContentType)) {
        stateOut.heartbeat = true;
      }
      return;
    }
    if (isChatGptReasoningPointer(patchPtr)) {
      stateOut.heartbeat = true;
      return;
    }
    if (op === "patch" && Array.isArray(patch.v)) {
      for (const child of patch.v) {
        applyChatGptPatchOp(child, patchPtr, streamCtx, stateOut, depth + 1);
      }
      return;
    }
    if (patch.v && typeof patch.v === "object" && !Array.isArray(patch.v) && patch.v.message) {
      const msg = patch.v.message;
      updateChatGptMessageMeta(msg, streamCtx);
      if (streamCtx) streamCtx.lastChatGptPointer = "";
      const role = msg.author && msg.author.role;
      const contentType = msg.content && msg.content.content_type;
      if (isChatGptReasoningType(contentType)) {
        stateOut.heartbeat = true;
        return;
      }
      if (role === "assistant" && (!contentType || contentType === "text" || contentType === "multimodal_text")) {
        const parts = msg.content && Array.isArray(msg.content.parts) ? msg.content.parts : null;
        if (parts && parts.length > 0 && typeof parts[0] === "string" && parts[0]) {
          stateOut.delta += computeCumulativeDelta(parts[0], streamCtx);
        }
        if (msg.status === "finished_successfully") {
          stateOut.done = true;
        }
      }
      return;
    }
    if (
      patchPtr === "/message/content/parts" &&
      Array.isArray(patch.v) &&
      (!op || op === "append" || op === "add" || op === "replace")
    ) {
      if (isChatGptAllowedTextMessage(streamCtx)) {
        for (const item of patch.v) {
          if (typeof item === "string") stateOut.delta += item;
        }
      } else if (streamCtx && isChatGptReasoningType(streamCtx.chatGptContentType)) {
        stateOut.heartbeat = true;
      }
      return;
    }
    if (
      typeof patch.v === "string" &&
      (!op || op === "append" || op === "add") &&
      isChatGptContentPointer(patchPtr)
    ) {
      if (isChatGptAllowedTextMessage(streamCtx)) {
        stateOut.delta += patch.v;
      } else if (streamCtx && isChatGptReasoningType(streamCtx.chatGptContentType)) {
        stateOut.heartbeat = true;
      }
    }
  }

  function parseChatGptPayload(rawJson, streamCtx) {
    try {
      const data = JSON.parse(rawJson);
      if (!data || typeof data !== "object") {
        return { delta: "", done: false };
      }
      if (data.error) {
        const errMsg =
          typeof data.error === "string"
            ? data.error
            : data.error.message
              ? data.error.message
              : JSON.stringify(data.error);
        if (/rate[_\s-]?limit|too many requests|429/i.test(errMsg)) {
          return { error: "RATE_LIMITED: " + errMsg };
        }
        return { error: errMsg };
      }
      if (data.type === "message_stream_complete") {
        return { delta: "", done: true };
      }

      if (typeof data.p === "string" && streamCtx) {
        streamCtx.lastChatGptPointer = data.p;
      }
      const effectivePointer =
        typeof data.p === "string"
          ? data.p
          : streamCtx
            ? streamCtx.lastChatGptPointer
            : "";

      // Classic ChatGPT SSE format: { message: { author: { role: "assistant" }, content: { content_type, parts: [...] }, status: "..." } }
      if (data.message && typeof data.message === "object") {
        const msg = data.message;
        updateChatGptMessageMeta(msg, streamCtx);
        const role = msg.author && msg.author.role;
        const contentType = msg.content && msg.content.content_type;
        if (isChatGptReasoningType(contentType)) {
          return { delta: "", done: false, heartbeat: true };
        }
        if (
          role === "assistant" &&
          (!contentType || contentType === "text" || contentType === "multimodal_text")
        ) {
          const parts = msg.content && Array.isArray(msg.content.parts) ? msg.content.parts : null;
          let delta = "";
          if (parts && parts.length > 0 && typeof parts[0] === "string") {
            delta = computeCumulativeDelta(parts[0], streamCtx);
          }
          const done = msg.status === "finished_successfully";
          return { delta, done };
        }
        return { delta: "", done: false };
      }

      // Newer ChatGPT delta-encoding format: { o: "add" | "append" | "patch", p: "...", v: ... }
      const stateOut = { delta: "", done: false, heartbeat: false };
      if (Object.prototype.hasOwnProperty.call(data, "v")) {
        if (data.v && typeof data.v === "object" && !Array.isArray(data.v) && data.v.message) {
          applyChatGptPatchOp(data, effectivePointer, streamCtx, stateOut, 0);
          return stateOut;
        }
        if (Array.isArray(data.v) && (!data.o || data.o === "patch" || data.o === "append" || data.o === "add")) {
          if (effectivePointer === "/message/content/parts" && (!data.o || data.o === "append" || data.o === "add")) {
            applyChatGptPatchOp(data, effectivePointer, streamCtx, stateOut, 0);
          } else {
            for (const patch of data.v) {
              applyChatGptPatchOp(patch, effectivePointer, streamCtx, stateOut, 1);
            }
          }
          return stateOut;
        }
        if (typeof data.v === "string") {
          if (effectivePointer) {
            applyChatGptPatchOp(data, effectivePointer, streamCtx, stateOut, 0);
            return stateOut;
          }
          // Implicit continuation with no prior pointer: only emit if assistant text is allowed
          if ((!data.o || data.o === "append") && isChatGptAllowedTextMessage(streamCtx)) {
            if (!streamCtx || !streamCtx.lastSseEvent || streamCtx.lastSseEvent === "delta") {
              return { delta: data.v, done: false };
            }
          } else if (streamCtx && isChatGptReasoningType(streamCtx.chatGptContentType)) {
            return { delta: "", done: false, heartbeat: true };
          }
        }
      }
    } catch (_) {
      // Ignore non-JSON keepalives or delta_encoding strings
    }
    return { delta: "", done: false };
  }

  function parseClaudePayload(rawJson) {
    try {
      const data = JSON.parse(rawJson);
      if (!data || typeof data !== "object") {
        return { delta: "", done: false };
      }
      if (data.type === "error" || data.error) {
        const errObj = data.error && typeof data.error === "object" ? data.error : null;
        const errType = errObj && typeof errObj.type === "string" ? errObj.type : "";
        const errMsg =
          errObj && errObj.message
            ? String(errObj.message)
            : typeof data.error === "string"
              ? data.error
              : JSON.stringify(data.error || data);
        if (
          errType === "overloaded_error" ||
          errType === "rate_limit_error" ||
          /overloaded|rate[_\s-]?limit/i.test(errMsg)
        ) {
          return {
            error: "RATE_LIMITED: " + (errType ? errType + " - " : "") + errMsg,
          };
        }
        if (errType === "authentication_error" || errType === "permission_error") {
          return {
            error: "AUTH_REQUIRED: " + errType + " - " + errMsg,
          };
        }
        return { error: errMsg };
      }
      if (data.type === "content_block_start") {
        if (data.content_block && data.content_block.type === "thinking") {
          return { delta: "", done: false, heartbeat: true };
        }
        return { delta: "", done: false };
      }
      if (data.type === "content_block_delta" && data.delta) {
        const deltaType = data.delta.type;
        if (deltaType === "thinking_delta" || deltaType === "signature_delta" || deltaType === "input_json_delta") {
          return { delta: "", done: false, heartbeat: true };
        }
        if (
          (deltaType === "text_delta" || !deltaType) &&
          typeof data.delta.text === "string"
        ) {
          return { delta: data.delta.text, done: false };
        }
        return { delta: "", done: false };
      }
      if (data.type === "message_delta") {
        if ((data.delta && data.delta.stop_reason) || data.stop_reason) {
          return { delta: "", done: true };
        }
        return { delta: "", done: false };
      }
      if (data.type === "message_stop") {
        return { delta: "", done: true };
      }
      if (typeof data.completion === "string") {
        return { delta: data.completion, done: Boolean(data.stop_reason) };
      }
      if (data.stop_reason) {
        return { delta: "", done: true };
      }
    } catch (_) {
      // Ignore non-JSON events
    }
    return { delta: "", done: false };
  }

  function sanitizeUrlPath(urlStr) {
    try {
      const u = new URL(urlStr, window.location.href);
      return (u.pathname || "/").slice(0, 120);
    } catch (_) {
      return String(urlStr || "").split("?")[0].split("#")[0].slice(0, 120);
    }
  }

  function recordUnmatchedPostUrl(urlStr, method) {
    if (!state.activeRequestId || !urlStr) return;
    const upper = method ? String(method).toUpperCase() : "GET";
    const p = sanitizeUrlPath(urlStr);
    if (!p) return;
    if (upper === "POST") {
      if (state.recentUnmatchedPostPaths.length >= 5) {
        state.recentUnmatchedPostPaths.shift();
      }
      state.recentUnmatchedPostPaths.push(p);
    } else if (upper === "GET") {
      const list = state.recentUnmatchedGetPaths;
      if (list[list.length - 1] !== p) {
        if (list.length >= 5) list.shift();
        list.push(p);
      }
    }
  }

  function isAuthOrConsentUrl(href, adapter) {
    const lower = String(href || "").toLowerCase();
    if (!lower) return null;
    if (lower.includes("/sorry/") || lower.includes("challenges.cloudflare.com")) {
      return "attention_needed";
    }
    if (lower.includes("consent.google.com")) {
      return "login_required";
    }
    const onLoginUrl = (adapter.loginUrlPatterns || []).some(
      (p) => p && lower.includes(String(p).toLowerCase())
    );
    return onLoginUrl ? "login_required" : null;
  }

  function classifyGeminiRpcError(code) {
    if (code === 8) return "RATE_LIMITED: Gemini RPC error code 8 (RESOURCE_EXHAUSTED)";
    if (code === 16) return "AUTH_REQUIRED: Gemini RPC error code 16 (UNAUTHENTICATED)";
    if (code === 7) return "AUTH_REQUIRED: Gemini RPC error code 7 (PERMISSION_DENIED)";
    return "GEMINI_RPC_ERROR: code " + String(code);
  }

  function extractGeminiCandidateText(candidate) {
    if (!Array.isArray(candidate)) return "";
    if (Array.isArray(candidate[1])) {
      const parts = candidate[1].filter((p) => typeof p === "string");
      return parts.length > 0 ? parts.join("") : "";
    }
    if (typeof candidate[1] === "string") {
      return candidate[1];
    }
    return "";
  }

  function hasNonEmptyThinkingField(candidate) {
    if (!Array.isArray(candidate) || candidate.length <= 37) return false;
    const val = candidate[37];
    if (val === null || val === undefined || val === false || val === "") return false;
    if (Array.isArray(val)) return val.length > 0;
    return true;
  }

  const sharedUtf8Decoder = (() => {
    try {
      return typeof TextDecoder === "function"
        ? new TextDecoder("utf-8", { fatal: false })
        : null;
    } catch (_) {
      return null;
    }
  })();

  function decodeUtf8Slice(bytes, start, end) {
    const sub = bytes.subarray(start, end);
    if (sharedUtf8Decoder) {
      try {
        return sharedUtf8Decoder.decode(sub);
      } catch (_) {}
    }
    let out = "";
    for (let i = 0; i < sub.length; i++) {
      out += String.fromCharCode(sub[i]);
    }
    return out;
  }

  function base64ToBytes(b64) {
    if (typeof b64 !== "string" || !b64) return null;
    let normalized = b64.replace(/-/g, "+").replace(/_/g, "/").replace(/\s+/g, "");
    const rem = normalized.length % 4;
    if (rem === 2) normalized += "==";
    else if (rem === 3) normalized += "=";
    else if (rem === 1) return null;
    try {
      if (typeof atob === "function") {
        const bin = atob(normalized);
        const out = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) {
          out[i] = bin.charCodeAt(i);
        }
        return out;
      }
    } catch (_) {
      return null;
    }
    return null;
  }

  function readProtoVarint(bytes, pos, end) {
    let result = 0;
    let shift = 0;
    let cur = pos;
    for (let i = 0; i < 10; i++) {
      if (cur >= end) return null;
      const b = bytes[cur++];
      if (shift < 49) {
        result += (b & 0x7f) * Math.pow(2, shift);
      }
      if ((b & 0x80) === 0) {
        return { value: result, next: cur };
      }
      shift += 7;
    }
    return null;
  }

  function parseProtoMap(bytes, start, end) {
    const fields = Object.create(null);
    let pos = start;
    while (pos < end) {
      const tagRes = readProtoVarint(bytes, pos, end);
      if (!tagRes) return null;
      pos = tagRes.next;
      const tag = tagRes.value;
      const fieldNum = Math.floor(tag / 8);
      const wireType = tag & 7;
      if (fieldNum <= 0) return null;

      let entry = null;
      if (wireType === 0) {
        const valRes = readProtoVarint(bytes, pos, end);
        if (!valRes) return null;
        pos = valRes.next;
        entry = { wireType: 0, value: valRes.value };
      } else if (wireType === 1) {
        if (pos + 8 > end) return null;
        entry = { wireType: 1, start: pos, end: pos + 8 };
        pos += 8;
      } else if (wireType === 2) {
        const lenRes = readProtoVarint(bytes, pos, end);
        if (!lenRes || lenRes.value < 0 || lenRes.next + lenRes.value > end) return null;
        pos = lenRes.next;
        entry = { wireType: 2, start: pos, end: pos + lenRes.value };
        pos += lenRes.value;
      } else if (wireType === 5) {
        if (pos + 4 > end) return null;
        entry = { wireType: 5, start: pos, end: pos + 4 };
        pos += 4;
      } else {
        return null;
      }

      if (!fields[fieldNum]) fields[fieldNum] = [];
      fields[fieldNum].push(entry);
    }
    return fields;
  }

  function decodeGeminiWebChannelProto(b64) {
    const result = { text: null, thinking: false, done: false };
    const bytes = base64ToBytes(b64);
    if (!bytes || bytes.length === 0) return result;
    const root = parseProtoMap(bytes, 0, bytes.length);
    if (!root || !root[2]) return result;

    let hasCandidate5 = false;
    let statusFlag = null;
    let candDoneFlag = null;

    // Live Gemini WebChannel path (verified via CDP):
    //   2.7.1.1 = status varint (0 streaming, 1 final candidate frame)
    //   2.7.1.4.4.5 = candidate message:
    //     5.2.1 = visible cumulative assistant text
    //     5.9.1 = varint (1 streaming, 2 final candidate frame)
    //     5.29 / 5.38 = non-empty on reasoning frames (empty on non-thinking)
    //   NEVER read 2.7.1.4.4.27 (echoed user prompt / follow-up metadata).
    for (const f2 of root[2]) {
      if (f2.wireType !== 2) continue;
      const m2 = parseProtoMap(bytes, f2.start, f2.end);
      if (!m2 || !m2[7]) continue;
      for (const f7 of m2[7]) {
        if (f7.wireType !== 2) continue;
        const m7 = parseProtoMap(bytes, f7.start, f7.end);
        if (!m7 || !m7[1]) continue;
        for (const f1 of m7[1]) {
          if (f1.wireType !== 2) continue;
          const m271 = parseProtoMap(bytes, f1.start, f1.end);
          if (!m271) continue;
          if (m271[1]) {
            for (const sf of m271[1]) {
              if (sf.wireType === 0) statusFlag = sf.value;
            }
          }
          if (!m271[4]) continue;
          for (const f4 of m271[4]) {
            if (f4.wireType !== 2) continue;
            const m4 = parseProtoMap(bytes, f4.start, f4.end);
            if (!m4 || !m4[4]) continue;
            for (const f44 of m4[4]) {
              if (f44.wireType !== 2) continue;
              const m44 = parseProtoMap(bytes, f44.start, f44.end);
              if (!m44) continue;
              if (m44[5]) {
                for (const f5 of m44[5]) {
                  if (f5.wireType !== 2) continue;
                  hasCandidate5 = true;
                  const mc = parseProtoMap(bytes, f5.start, f5.end);
                  if (!mc) continue;
                  if (mc[2]) {
                    for (const fc2 of mc[2]) {
                      if (fc2.wireType !== 2) continue;
                      const mc2 = parseProtoMap(bytes, fc2.start, fc2.end);
                      if (!mc2 || !mc2[1]) continue;
                      for (const ft of mc2[1]) {
                        if (ft.wireType === 2) {
                          const txt = decodeUtf8Slice(bytes, ft.start, ft.end);
                          if (txt.length > 0) {
                            result.text = txt;
                          }
                        }
                      }
                    }
                  }
                  if (mc[9]) {
                    for (const f9 of mc[9]) {
                      if (f9.wireType !== 2) continue;
                      const m9 = parseProtoMap(bytes, f9.start, f9.end);
                      if (m9 && m9[1]) {
                        for (const fd of m9[1]) {
                          if (fd.wireType === 0) candDoneFlag = fd.value;
                        }
                      }
                    }
                  }
                  if (!result.text) {
                    if (
                      (mc[29] && mc[29].some((e) => e.wireType === 2 && e.end > e.start)) ||
                      (mc[38] && mc[38].some((e) => e.wireType === 2 && e.end > e.start))
                    ) {
                      result.thinking = true;
                    }
                  }
                }
              } else if (m44[2]) {
                result.thinking = true;
              }
            }
          }
        }
      }
    }

    if (hasCandidate5 && (statusFlag === 1 || candDoneFlag === 2)) {
      result.done = true;
    } else if (!hasCandidate5 && statusFlag === 1) {
      result.trailingDone = true;
    }
    if (!result.text) {
      result.thinking = true;
    }
    return result;
  }

  function processGeminiWebChannelFrame(frame, requestId, streamCtx) {
    if (!Array.isArray(frame)) return false;
    for (const entry of frame) {
      if (!Array.isArray(entry) || entry.length < 2) continue;
      const payload = entry[1];
      if (!Array.isArray(payload) || payload.length === 0) continue;
      const first = payload[0];
      if (first === "stop" || first === "close") {
        if (streamCtx && streamCtx.hasExtractedText) {
          emitChunk(requestId, "", true, null);
          return true;
        }
        return false;
      }
      if (first === "noop" || first === "CgA=") {
        emitHeartbeat(requestId, streamCtx);
        continue;
      }
      if (first === "er") {
        const code = payload[1];
        const err =
          typeof code === "number"
            ? classifyGeminiRpcError(code)
            : "GEMINI_RPC_ERROR: " + JSON.stringify(payload);
        if (err.startsWith("AUTH_REQUIRED")) {
          emitBridgeEvent("attention_needed", err);
        }
        emitChunk(requestId, "", true, err);
        return true;
      }
      if (typeof first !== "string" || first.length < 4) continue;
      // Ignore WebChannel handshake frames ["c", "<session>", ...]
      if (first === "c") {
        emitHeartbeat(requestId, streamCtx);
        continue;
      }

      const decoded = decodeGeminiWebChannelProto(first);
      if (decoded.text !== null && decoded.text.length > 0) {
        clearDomFallback();
        if (streamCtx) streamCtx.hasExtractedText = true;
        emitCumulativeUpdate(requestId, decoded.text, streamCtx);
      }
      if (decoded.done || (decoded.trailingDone && streamCtx && streamCtx.hasExtractedText)) {
        emitChunk(requestId, "", true, null);
        return true;
      }
      if (decoded.thinking) {
        emitHeartbeat(requestId, streamCtx);
      }
    }
    return false;
  }

  function drainWebChannelFrames(buffer, onFrame) {
    let cur = buffer;
    let stopped = false;
    while (cur.length > 0) {
      let i = 0;
      while (i < cur.length && (cur[i] === "\n" || cur[i] === "\r" || cur[i] === " ")) {
        i++;
      }
      if (i > 0) cur = cur.slice(i);
      if (!cur) break;

      const nlIdx = cur.indexOf("\n");
      if (nlIdx === -1) break;

      const header = cur.slice(0, nlIdx).trim();
      if (/^\d+$/.test(header)) {
        const frameLen = parseInt(header, 10);
        const payloadStart = nlIdx + 1;
        if (cur.length - payloadStart < frameLen) {
          break;
        }
        const candidate = cur.slice(payloadStart, payloadStart + frameLen);
        let parsed = null;
        try {
          parsed = JSON.parse(candidate);
        } catch (_) {
          // Fallback if frameLen was UTF-8 bytes rather than UTF-16 code units
          const nextNl = cur.indexOf("\n", payloadStart);
          if (nextNl === -1) break;
          const lineCandidate = cur.slice(payloadStart, nextNl).trim();
          try {
            parsed = JSON.parse(lineCandidate);
            cur = cur.slice(nextNl + 1);
          } catch (_) {
            cur = cur.slice(nextNl + 1);
            continue;
          }
          if (onFrame(parsed)) {
            stopped = true;
            cur = "";
            break;
          }
          continue;
        }
        cur = cur.slice(payloadStart + frameLen);
        if (onFrame(parsed)) {
          stopped = true;
          cur = "";
          break;
        }
      } else if (header === ")]}'") {
        cur = cur.slice(nlIdx + 1);
      } else {
        try {
          const parsed = JSON.parse(header);
          cur = cur.slice(nlIdx + 1);
          if (onFrame(parsed)) {
            stopped = true;
            cur = "";
            break;
          }
        } catch (_) {
          cur = cur.slice(nlIdx + 1);
        }
      }
    }
    return { remainder: cur, stopped };
  }

  function parseGeminiEnvelope(line) {
    // Gemini StreamGenerate returns lines starting with `[[` containing:
    // - `["wrb.fr", null, "<inner_json>"]` (cumulative response)
    // - `["wrb.fr", null, null, null, null, [code, ...]]` (RPC error)
    // - `["er", ...]` (transport/RPC error)
    // - `["e", ...]` (end-of-stream summary frame)
    const result = { text: null, thinking: false, done: false, error: null };
    try {
      const outer = JSON.parse(line);
      if (!Array.isArray(outer)) return result;
      for (const item of outer) {
        if (!Array.isArray(item) || item.length === 0) continue;
        const tag = item[0];
        if (tag === "er") {
          const code = item.length > 5 && item[5] !== null ? item[5] : item[1];
          result.error =
            typeof code === "number"
              ? classifyGeminiRpcError(code)
              : "GEMINI_RPC_ERROR: " + JSON.stringify(code || item);
          result.done = true;
        } else if (tag === "e") {
          result.done = true;
        } else if (tag === "wrb.fr") {
          if (typeof item[2] === "string") {
            const inner = JSON.parse(item[2]);
            if (Array.isArray(inner)) {
              let extractedText = null;
              let hasThinkingPayload = false;
              // Primary path: inner[4][0][1], with fallback scan across inner[4] candidates
              if (Array.isArray(inner[4])) {
                for (let i = 0; i < inner[4].length; i++) {
                  const candidate = inner[4][i];
                  if (!Array.isArray(candidate)) continue;
                  if (hasNonEmptyThinkingField(candidate)) {
                    hasThinkingPayload = true;
                  }
                  if (extractedText === null || extractedText.length === 0) {
                    const text = extractGeminiCandidateText(candidate);
                    if (text.length > 0) {
                      extractedText = text;
                    }
                  }
                }
              }
              if (extractedText !== null) {
                result.text = extractedText;
              }
              if (hasThinkingPayload || !result.text) {
                result.thinking = true;
              }
            }
          } else if (item[2] === null && Array.isArray(item[5]) && item[5].length > 0) {
            const code = item[5][0];
            result.error =
              typeof code === "number"
                ? classifyGeminiRpcError(code)
                : "GEMINI_RPC_ERROR: " + JSON.stringify(item[5]);
            result.done = true;
          }
        }
      }
    } catch (_) {
      // Ignore length prefixes or non-JSON lines
    }
    return result;
  }

  function processStreamLine(rawLine, requestId, adapter, streamCtx) {
    const line = rawLine.trim();
    if (!line) {
      if (streamCtx) streamCtx.lastSseEvent = "";
      return false;
    }

    if (adapter.streamFormat === "gemini_batch") {
      if (line === ")]}'" || /^\d+$/.test(line)) return false;
      const env = parseGeminiEnvelope(line);
      if (env.text !== null) {
        if (env.text.length > 0) {
          clearDomFallback();
          if (streamCtx) streamCtx.hasExtractedText = true;
        }
        emitCumulativeUpdate(requestId, env.text, streamCtx);
      }
      if (env.error) {
        if (env.error.startsWith("AUTH_REQUIRED")) {
          emitBridgeEvent("attention_needed", env.error);
        }
        emitChunk(requestId, "", true, env.error);
        return true;
      }
      if (env.done) {
        if (streamCtx && !streamCtx.hasExtractedText) {
          const pageStatus = detectPageState(true);
          if (pageStatus === "login_required" || pageStatus === "attention_needed") {
            emitChunk(requestId, "", true, "AUTH_REQUIRED: Gemini session requires attention");
          } else {
            emitChunk(
              requestId,
              "",
              true,
              "EMPTY_STREAM_RESPONSE: Gemini StreamGenerate completed with no parseable assistant text"
            );
          }
        } else {
          emitChunk(requestId, "", true, null);
        }
        return true;
      }
      if (env.thinking && (!streamCtx || !streamCtx.hasExtractedText)) {
        emitHeartbeat(requestId, streamCtx);
      }
      return false;
    }

    // SSE formats (ChatGPT & Claude)
    if (line.startsWith("event:")) {
      if (streamCtx) streamCtx.lastSseEvent = line.slice(6).trim();
      return false;
    }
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
      if (parsed.error.startsWith("AUTH_REQUIRED")) {
        emitBridgeEvent("attention_needed", parsed.error);
      }
      emitChunk(requestId, "", true, parsed.error);
      return true;
    }
    if (parsed.delta) {
      if (streamCtx) streamCtx.hasExtractedText = true;
      emitChunk(requestId, parsed.delta, false, null);
    }
    if (parsed.heartbeat && !parsed.delta) {
      emitHeartbeat(requestId, streamCtx);
    }
    if (parsed.done) {
      emitChunk(requestId, "", true, null);
      return true;
    }
    return false;
  }

  function createStreamContext() {
    return {
      lastCumulativeText: "",
      lastChatGptPointer: "",
      lastSseEvent: "",
      chatGptMessageId: "",
      chatGptRole: "",
      chatGptContentType: "",
      sawResponseBytes: false,
      hasExtractedText: false,
      lastHeartbeatAt: 0,
    };
  }

  async function consumeClonedStream(response, requestId) {
    const adapter = getAdapter();
    const status = response.status;
    const streamCtx = createStreamContext();
    clearStreamStartWatchdog();

    if (status === 429) {
      emitChunk(requestId, "", true, "RATE_LIMITED: HTTP 429");
      return;
    }
    if (status === 529) {
      emitChunk(requestId, "", true, "RATE_LIMITED: HTTP 529 overloaded_error");
      return;
    }
    if (status === 401 || status === 403) {
      emitBridgeEvent("attention_needed", "HTTP " + status + " auth required");
      emitChunk(requestId, "", true, "AUTH_REQUIRED: HTTP " + status);
      return;
    }
    if (status >= 400) {
      emitChunk(requestId, "", true, "HTTP_ERROR: HTTP " + status);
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
        if (value && value.byteLength > 0) {
          streamCtx.sawResponseBytes = true;
        }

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
        if (
          adapter.streamFormat === "gemini_batch" &&
          streamCtx.sawResponseBytes &&
          !streamCtx.hasExtractedText
        ) {
          const pageStatus = detectPageState(true);
          if (pageStatus === "login_required" || pageStatus === "attention_needed") {
            emitChunk(requestId, "", true, "AUTH_REQUIRED: Gemini session requires attention");
          } else {
            emitChunk(
              requestId,
              "",
              true,
              "EMPTY_STREAM_RESPONSE: Gemini fetch stream completed with no parseable assistant text"
            );
          }
        } else {
          emitChunk(requestId, "", true, null);
        }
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
      let method = "GET";
      try {
        urlStr = typeof input === "string" ? input : input && input.url ? input.url : "";
      } catch (_) {}
      try {
        method = String((init && init.method) || (input && input.method) || "GET").toUpperCase();
      } catch (_) {}

      const reqId = state.activeRequestId;
      if (!reqId || state.streamBoundRequestId === reqId || !matchesStreamUrl(urlStr, method)) {
        if (reqId && !matchesStreamUrl(urlStr, method)) {
          recordUnmatchedPostUrl(urlStr, method);
        }
        return originalFetch(input, init);
      }

      const adapter = getAdapter();
      return originalFetch(input, init)
        .then((response) => {
          if (state.activeRequestId !== reqId || state.streamBoundRequestId === reqId) {
            return response;
          }
          // Verify SSE content-type when headers are present on 2xx responses for Claude
          // so non-SSE metadata/title responses never hijack streamBoundRequestId.
          let contentType = "";
          try {
            if (response && response.headers && typeof response.headers.get === "function") {
              contentType = String(response.headers.get("content-type") || "").toLowerCase();
            }
          } catch (_) {}
          const status = response && typeof response.status === "number" ? response.status : 0;
          if (
            adapter.streamFormat === "claude_sse" &&
            status >= 200 &&
            status < 300 &&
            contentType &&
            !contentType.includes("text/event-stream")
          ) {
            return response;
          }

          state.streamBoundRequestId = reqId;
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
          if (state.activeRequestId === reqId && !state.streamCompletedForRequest) {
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
        this.__eaaMethod = typeof method === "string" ? method.toUpperCase() : "";
        this.__eaaUrl = typeof url === "string" ? url : String(url || "");
      } catch (_) {
        this.__eaaMethod = "";
        this.__eaaUrl = "";
      }
      return origXhrOpen.apply(this, arguments);
    };

    const WEBCHANNEL_ROTATE_GRACE_MS = 3000;
    const WEBCHANNEL_MAX_GRACE_MS = 12000;

    const scheduleWebChannelGraceCheck = (reqId, streamCtx) => {
      clearWebChannelRotateTimer();
      if (!state.webChannelGraceStartedAt) {
        state.webChannelGraceStartedAt = Date.now();
      }
      state.webChannelRotateTimer = setTimeout(() => {
        state.webChannelRotateTimer = null;
        if (
          state.activeRequestId !== reqId ||
          state.streamCompletedForRequest ||
          state.webChannelRequestId !== reqId
        ) {
          return;
        }
        if (state.webChannelActiveXhrs.size > 0) {
          return;
        }
        const elapsed = Date.now() - (state.webChannelGraceStartedAt || Date.now());
        if (isGeminiStopButtonVisible() && elapsed < WEBCHANNEL_MAX_GRACE_MS) {
          emitHeartbeat(reqId, streamCtx, true);
          scheduleWebChannelGraceCheck(reqId, streamCtx);
          return;
        }
        if (streamCtx && streamCtx.hasExtractedText) {
          emitChunk(reqId, "", true, null);
          return;
        }
        if (state.domFallbackActiveRequestId === reqId) {
          return;
        }
        const pageStatus = detectPageState(true);
        if (pageStatus === "login_required" || pageStatus === "attention_needed") {
          emitChunk(reqId, "", true, "AUTH_REQUIRED: Gemini session requires attention");
        } else {
          emitChunk(
            reqId,
            "",
            true,
            "EMPTY_STREAM_RESPONSE: Gemini XHR completed with no parseable assistant text"
          );
        }
      }, WEBCHANNEL_ROTATE_GRACE_MS);
    };

    window.XMLHttpRequest.prototype.send = function () {
      const urlStr = this.__eaaUrl || "";
      const method = this.__eaaMethod || "";
      const reqId = state.activeRequestId;
      if (!reqId || state.streamCompletedForRequest || !matchesStreamUrl(urlStr, method)) {
        if (reqId && !matchesStreamUrl(urlStr, method)) {
          recordUnmatchedPostUrl(urlStr, method);
        }
        return origXhrSend.apply(this, arguments);
      }

      const xhr = this;
      const adapter = getAdapter();
      const isWebChannel =
        adapter.streamFormat === "gemini_batch" &&
        /\/v1\/processSession(?:$|[/?#])/.test(getUrlPathname(urlStr));

      if (!isWebChannel && state.streamBoundRequestId === reqId) {
        return origXhrSend.apply(this, arguments);
      }
      if (
        isWebChannel &&
        state.streamBoundRequestId === reqId &&
        state.webChannelRequestId !== reqId
      ) {
        return origXhrSend.apply(this, arguments);
      }

      const isRotation =
        isWebChannel && state.webChannelRequestId === reqId && Boolean(state.webChannelCtx);
      if (isWebChannel) {
        clearWebChannelRotateTimer();
        state.webChannelGraceStartedAt = 0;
        if (!isRotation) {
          state.webChannelRequestId = reqId;
          state.webChannelCtx = createStreamContext();
          state.webChannelActiveXhrs.clear();
        }
        state.webChannelActiveXhrs.add(xhr);
      }

      state.streamBoundRequestId = reqId;
      state.activeXhr = xhr;
      state.activeXhrRequestId = reqId;
      clearStreamStartWatchdog();

      const streamCtx = isWebChannel ? state.webChannelCtx : createStreamContext();
      if (isRotation) {
        emitHeartbeat(reqId, streamCtx, true);
      }
      let processedLen = 0;
      let lineBuffer = "";
      let finished = false;
      let checkedStatus = false;

      const detachWebChannelXhr = () => {
        state.webChannelActiveXhrs.delete(xhr);
        if (state.activeXhr === xhr) {
          const nextXhr = state.webChannelActiveXhrs.values().next().value || null;
          state.activeXhr = nextXhr;
          state.activeXhrRequestId = nextXhr ? reqId : null;
        }
      };

      const cleanupXhr = () => {
        if (isWebChannel) {
          resetWebChannelState(reqId, true);
        }
        if (state.activeXhr === xhr) {
          state.activeXhr = null;
          state.activeXhrRequestId = null;
        }
        if (state.streamBoundRequestId === reqId) {
          state.streamBoundRequestId = null;
        }
        state.streamCompletedForRequest = true;
      };

      const handleXhrFailure = (errMsg) => {
        if (finished || state.activeRequestId !== reqId || state.streamCompletedForRequest) {
          return;
        }
        finished = true;
        if (isWebChannel) {
          detachWebChannelXhr();
          if (state.webChannelActiveXhrs.size > 0) {
            emitHeartbeat(reqId, streamCtx, true);
            return;
          }
        }
        emitChunk(reqId, "", true, errMsg);
        cleanupXhr();
      };

      const drainAvailableText = (flushTail) => {
        if (finished || state.activeRequestId !== reqId || state.streamCompletedForRequest) return;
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
          if (xhr.status >= 400) {
            finished = true;
            emitChunk(reqId, "", true, "HTTP_ERROR: HTTP " + xhr.status);
            cleanupXhr();
            return;
          }
        }
        if (xhr.responseType && xhr.responseType !== "text") {
          finished = true;
          emitChunk(
            reqId,
            "",
            true,
            "XHR_UNSUPPORTED_RESPONSE_TYPE: " + String(xhr.responseType)
          );
          cleanupXhr();
          return;
        }
        let text = "";
        try {
          text = xhr.responseText || "";
        } catch (_) {
          return;
        }
        if (text.length > processedLen) {
          streamCtx.sawResponseBytes = true;
          lineBuffer += text.slice(processedLen);
          processedLen = text.length;
          if (isWebChannel) {
            const drained = drainWebChannelFrames(lineBuffer, (frame) =>
              processGeminiWebChannelFrame(frame, reqId, streamCtx)
            );
            lineBuffer = drained.remainder;
            if (drained.stopped) {
              finished = true;
              cleanupXhr();
            }
          } else {
            let nlIdx = lineBuffer.indexOf("\n");
            if (nlIdx !== -1) {
              let start = 0;
              while (nlIdx !== -1) {
                if (processStreamLine(lineBuffer.slice(start, nlIdx), reqId, adapter, streamCtx)) {
                  finished = true;
                  cleanupXhr();
                  break;
                }
                start = nlIdx + 1;
                nlIdx = lineBuffer.indexOf("\n", start);
              }
              lineBuffer = finished ? "" : lineBuffer.slice(start);
            }
          }
        }
        if (
          flushTail &&
          !finished &&
          state.activeRequestId === reqId &&
          !state.streamCompletedForRequest
        ) {
          if (lineBuffer.trim()) {
            if (isWebChannel) {
              const drained = drainWebChannelFrames(lineBuffer + "\n", (frame) =>
                processGeminiWebChannelFrame(frame, reqId, streamCtx)
              );
              if (drained.stopped) finished = true;
            } else if (processStreamLine(lineBuffer, reqId, adapter, streamCtx)) {
              finished = true;
            }
            lineBuffer = "";
          }
          if (
            !finished &&
            state.activeRequestId === reqId &&
            !state.streamCompletedForRequest
          ) {
            finished = true;
            if (isWebChannel) {
              // Non-terminal WebChannel GET close (60s rotation): hand off to GET #2 or grace timer.
              detachWebChannelXhr();
              emitHeartbeat(reqId, streamCtx, true);
              if (state.webChannelActiveXhrs.size === 0) {
                scheduleWebChannelGraceCheck(reqId, streamCtx);
              }
              return;
            }
            if (
              adapter.streamFormat === "gemini_batch" &&
              streamCtx.sawResponseBytes &&
              !streamCtx.hasExtractedText
            ) {
              const pageStatus = detectPageState(true);
              if (pageStatus === "login_required" || pageStatus === "attention_needed") {
                emitChunk(reqId, "", true, "AUTH_REQUIRED: Gemini session requires attention");
              } else {
                emitChunk(
                  reqId,
                  "",
                  true,
                  "EMPTY_STREAM_RESPONSE: Gemini XHR completed with no parseable assistant text"
                );
              }
            } else {
              emitChunk(reqId, "", true, null);
            }
          }
          cleanupXhr();
        }
      };

      xhr.addEventListener("progress", () => drainAvailableText(false));
      xhr.addEventListener("readystatechange", () => {
        if (xhr.readyState === 3) {
          drainAvailableText(false);
        } else if (xhr.readyState === 4) {
          if (xhr.status === 0) {
            handleXhrFailure("XHR_NETWORK_ERROR: status 0");
          } else {
            drainAvailableText(true);
          }
        }
      });
      xhr.addEventListener("error", () => {
        handleXhrFailure("XHR_ERROR: network request failed");
      });
      xhr.addEventListener("abort", () => {
        handleXhrFailure("XHR_ABORTED");
      });
      xhr.addEventListener("timeout", () => {
        handleXhrFailure("XHR_TIMEOUT");
      });

      try {
        return origXhrSend.apply(this, arguments);
      } catch (err) {
        handleXhrFailure(
          "XHR_SEND_ERROR: " + (err && err.message ? err.message : String(err))
        );
        throw err;
      }
    };
  }

  const INVALID_SEND_TESTID_RE = /(?:^|[-_\s])(stop|voice|speech|mic|micro|microphone|dictat\w*|attach|attachment|upload|file|menu|model|mode|cancel|abort|plus|add-file)(?:$|[-_\s])/i;
  const INVALID_SEND_TEXT_RE = /\b(stop|stopping|dừng|ngừng(?:\s+tạo\s+câu\s+trả\s+lời)?|cancel|abort|interrupt|voice|speech|mic|micro|microphone|dictat\w*|listen|ghi\s*âm|giọng\s*nói|audio|speak|attach|attachment|upload|file|paperclip|đính\s*kèm|tải\s*lên|thêm\s*tệp|menu|more\s+options|settings|model\s*picker|mode\s*picker|chọn\s*mô\s*hình|dropdown)\b/i;

  function isInvalidSendButton(el) {
    if (!el || typeof el.getAttribute !== "function") return true;
    if (el.getAttribute("aria-haspopup") === "menu") return true;
    const testId = (
      (el.getAttribute("data-testid") || "") +
      " " +
      (el.getAttribute("data-test-id") || "")
    )
      .trim()
      .toLowerCase();
    if (testId && INVALID_SEND_TESTID_RE.test(testId)) {
      return true;
    }
    const labelMeta = [
      el.getAttribute("aria-label") || "",
      el.getAttribute("title") || "",
      el.getAttribute("mattooltip") || "",
    ]
      .join(" ")
      .trim()
      .toLowerCase();
    if (labelMeta && INVALID_SEND_TEXT_RE.test(labelMeta)) {
      return true;
    }
    const cls = typeof el.className === "string" ? el.className.toLowerCase() : "";
    if (cls && INVALID_SEND_TESTID_RE.test(cls)) {
      return true;
    }
    return false;
  }

  function findValidSendButton(selectors) {
    if (!Array.isArray(selectors)) return { el: null, selector: null, candidateDiag: null };
    let firstCandidateDiag = null;
    for (const sel of selectors) {
      let nodes = [];
      try {
        nodes = document.querySelectorAll(sel);
      } catch (_) {
        continue;
      }
      for (const el of nodes) {
        if (!el) continue;
        const visible = isVisible(el);
        const disabled = Boolean(el.disabled) || el.getAttribute("aria-disabled") === "true";
        const invalid = isInvalidSendButton(el);
        if (!firstCandidateDiag) {
          firstCandidateDiag = {
            selector: sel,
            tag: String(el.tagName || "").toLowerCase(),
            ariaLabel: String(el.getAttribute("aria-label") || "").slice(0, 60),
            disabled,
            invalid,
            visible,
          };
        }
        if (visible && !disabled && !invalid) {
          return {
            el,
            selector: sel,
            candidateDiag: {
              selector: sel,
              tag: String(el.tagName || "").toLowerCase(),
              ariaLabel: String(el.getAttribute("aria-label") || "").slice(0, 60),
              disabled: false,
              invalid: false,
              visible: true,
            },
          };
        }
      }
    }
    return { el: null, selector: null, candidateDiag: firstCandidateDiag };
  }

  function isAnyOverlayMenuOpen() {
    try {
      const overlays = document.querySelectorAll(
        ".cdk-overlay-pane, [role='menu'], [role='listbox'], .mat-mdc-menu-panel"
      );
      for (const node of overlays) {
        if (!isVisible(node)) continue;
        const cls = typeof node.className === "string" ? node.className : "";
        if (cls.includes("cdk-overlay-pane")) {
          const text = String(node.textContent || "").trim();
          const hasMenu =
            node.querySelector &&
            Boolean(
              node.querySelector(
                "[role='menu'], [role='menuitem'], [role='menuitemradio'], gem-menu-item, .mat-mdc-menu-panel"
              )
            );
          if (hasMenu || text.length > 0) return true;
        } else {
          return true;
        }
      }
    } catch (_) {}
    return false;
  }

  function closeMenuSafely(picker, restoreFocusEl) {
    const dispatchEsc = (target) => {
      if (!target || typeof target.dispatchEvent !== "function") return;
      try {
        target.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "Escape",
            code: "Escape",
            keyCode: 27,
            which: 27,
            bubbles: true,
            cancelable: true,
          })
        );
      } catch (_) {}
    };

    try {
      if (document.activeElement && document.activeElement !== document) {
        dispatchEsc(document.activeElement);
      }
      const openOverlay = document.querySelector(
        ".cdk-overlay-pane, [role='menu'], .mat-mdc-menu-panel"
      );
      if (openOverlay) dispatchEsc(openOverlay);
      dispatchEsc(document);
    } catch (_) {}

    try {
      if (isAnyOverlayMenuOpen()) {
        const backdrop = document.querySelector(
          ".cdk-overlay-backdrop-showing, .cdk-overlay-backdrop"
        );
        if (backdrop && typeof backdrop.click === "function") {
          backdrop.click();
        }
      }
    } catch (_) {}

    try {
      if (isAnyOverlayMenuOpen()) {
        if (
          picker &&
          typeof picker.getAttribute === "function" &&
          picker.getAttribute("aria-expanded") !== "false"
        ) {
          picker.click();
        } else if (document.body && typeof document.body.click === "function") {
          document.body.click();
        }
      }
    } catch (_) {}

    try {
      const target =
        restoreFocusEl && restoreFocusEl.isConnected
          ? restoreFocusEl
          : queryFirst(getAdapter().inputSelectors);
      if (target && typeof target.focus === "function" && isVisible(target)) {
        target.focus();
      }
    } catch (_) {}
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
    if (isNativeDocumentHidden()) {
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
          closeMenuSafely(picker);
        } catch (_) {
          closeMenuSafely(picker);
        }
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

    let menuOpened = false;
    let optionClicked = false;
    try {
      picker.click();
      menuOpened = true;
      const options = await waitForCondition(
        () => {
          const found = queryAllModelOptions(adapter);
          return found.length > 0 ? found : null;
        },
        650,
        { childList: true, subtree: true, attributes: true }
      );
      if (!Array.isArray(options) || options.length === 0) {
        closeMenuSafely(picker);
        menuOpened = false;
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
        optionClicked = true;
        bestOpt.el.click();
        await waitForCondition(
          () => {
            const updated = readCurrentModelLabel(adapter);
            return updated && updated !== currentLabel ? updated : null;
          },
          350,
          { childList: true, subtree: true, characterData: true }
        );
        if (isAnyOverlayMenuOpen()) {
          closeMenuSafely(picker);
        }
        menuOpened = false;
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

      closeMenuSafely(picker);
      menuOpened = false;
      if (!silentIfAlreadySelected) emitSelected(currentLabel, []);
      return false;
    } catch (_) {
      if (menuOpened && !optionClicked) {
        closeMenuSafely(picker);
      }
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
      const isQuill = Boolean(el.classList && el.classList.contains("ql-editor"));
      const isProseMirror = Boolean(
        (el.classList && el.classList.contains("ProseMirror")) ||
          el.id === "prompt-textarea" ||
          (el.getAttribute && el.getAttribute("data-testid") === "prompt-textarea")
      );
      const populateParagraphFragment = (str, inputType) => {
        const frag = document.createDocumentFragment();
        const lines = String(str || "").split("\n");
        for (let i = 0; i < lines.length; i++) {
          const p = document.createElement("p");
          if (lines[i].length > 0) {
            p.textContent = lines[i];
          } else {
            p.appendChild(document.createElement("br"));
          }
          frag.appendChild(p);
        }
        if (typeof el.replaceChildren === "function") {
          el.replaceChildren(frag);
        } else {
          el.textContent = "";
          el.appendChild(frag);
        }
        if (isQuill && el.classList && el.classList.contains("ql-blank")) {
          el.classList.remove("ql-blank");
        }
        try {
          el.dispatchEvent(
            new InputEvent("input", { bubbles: true, inputType: inputType || "insertText", data: str })
          );
        } catch (_) {
          try {
            el.dispatchEvent(new Event("input", { bubbles: true }));
          } catch (_) {}
        }
        try {
          el.dispatchEvent(new Event("change", { bubbles: true }));
          el.dispatchEvent(new KeyboardEvent("keyup", { key: " ", bubbles: true }));
        } catch (_) {}
      };
      const populateQuillFragment = (str) => populateParagraphFragment(str, "insertFromPaste");

      if (isQuill && text.length > 8000) {
        populateQuillFragment(text);
        return;
      }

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
        if (isQuill) {
          populateQuillFragment(text);
        } else if (isProseMirror) {
          populateParagraphFragment(text, "insertText");
        } else {
          el.textContent = text;
          try {
            el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
          } catch (_) {
            try {
              el.dispatchEvent(new Event("input", { bubbles: true }));
            } catch (_) {}
          }
          try {
            el.dispatchEvent(new Event("change", { bubbles: true }));
            el.dispatchEvent(new KeyboardEvent("keyup", { key: " ", bubbles: true }));
          } catch (_) {}
        }
      } else {
        if (isQuill && el.classList && el.classList.contains("ql-blank")) {
          el.classList.remove("ql-blank");
        }
        try {
          el.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
        } catch (_) {
          try {
            el.dispatchEvent(new Event("input", { bubbles: true }));
          } catch (_) {}
        }
      }
    }
  }

  const ATTACHMENT_SELECTORS = [
    "uploader-file-preview",
    "file-preview-chip",
    "[data-test-id*='file-preview']",
    ".file-preview-container",
    "button[aria-label*='Remove']",
    "[data-testid*='attachment']",
    ".file-attachment",
    ".attachment-chip",
    "[aria-label*='context.txt']",
  ];

  function queryAllAttachments() {
    const out = [];
    for (const sel of ATTACHMENT_SELECTORS) {
      try {
        const nodes = document.querySelectorAll(sel);
        for (const node of nodes) {
          out.push(node);
        }
      } catch (_) {}
    }
    return out;
  }

  async function attachContextFile(inputEl, promptText, adapter) {
    const file = new File([promptText], "context.txt", { type: "text/plain" });
    const dt = new DataTransfer();
    dt.items.add(file);

    // Snapshot existing attachment nodes before upload so we only trust genuinely new nodes.
    const existingNodes = new WeakSet();
    for (const node of queryAllAttachments()) {
      existingNodes.add(node);
    }

    // Dispatch ONLY a single primary upload mechanism to avoid duplicate attachments:
    // fileInput change -> paste -> drop fallback.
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
      try {
        const dropEvent = new DragEvent("drop", {
          bubbles: true,
          cancelable: true,
          dataTransfer: dt,
        });
        inputEl.dispatchEvent(dropEvent);
        dispatched = true;
      } catch (_) {}
    }

    if (!dispatched) {
      setInputText(inputEl, promptText);
      return;
    }

    const findNewAttachment = () => {
      for (const node of queryAllAttachments()) {
        if (!existingNodes.has(node)) {
          return node;
        }
        const aria = (node.getAttribute && node.getAttribute("aria-label")) || "";
        const txt = node.textContent || "";
        if (aria.includes("context.txt") || txt.includes("context.txt")) {
          return node;
        }
      }
      return null;
    };

    const attached = await waitForCondition(
      () => Boolean(findNewAttachment()),
      1200,
      {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["disabled", "aria-disabled", "class", "aria-label"],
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

  const GEMINI_RESPONSE_NODE_SELECTORS = [
    "model-response message-content",
    "message-content .markdown",
    "model-response .markdown",
    "message-content",
  ];

  function queryGeminiResponseNodes() {
    const seen = new Set();
    const out = [];
    for (const sel of GEMINI_RESPONSE_NODE_SELECTORS) {
      let nodes = [];
      try {
        nodes = document.querySelectorAll(sel);
      } catch (_) {
        continue;
      }
      for (const node of nodes) {
        if (!node || seen.has(node)) continue;
        // Never pick user prompt nodes
        let cur = node;
        let isUser = false;
        while (cur) {
          const t = String(cur.tagName || "").toLowerCase();
          const dt = (cur.getAttribute && (cur.getAttribute("data-test-id") || "")) || "";
          if (t === "user-query" || t === "query-content" || dt.includes("user-query")) {
            isUser = true;
            break;
          }
          cur = cur.parentNode;
        }
        if (isUser) continue;
        seen.add(node);
        out.push(node);
      }
    }
    return out;
  }

  function extractVisibleAssistantText(node) {
    if (!node) return "";
    // Clone-free traversal skipping thought/reasoning containers
    const collect = (el) => {
      if (!el) return "";
      if (el.tagName) {
        const tag = String(el.tagName).toLowerCase();
        const cls = typeof el.className === "string" ? el.className.toLowerCase() : "";
        const dt = (el.getAttribute && (el.getAttribute("data-test-id") || "").toLowerCase()) || "";
        if (
          tag === "model-thoughts" ||
          tag === "mat-icon" ||
          cls.includes("thoughts-container") ||
          cls.includes("thinking-indicator") ||
          dt.includes("thought")
        ) {
          return "";
        }
      }
      if (Array.isArray(el.children) && el.children.length > 0) {
        const parts = [];
        for (const child of el.children) {
          const t = collect(child);
          if (t) parts.push(t);
        }
        return parts.join("\n").trim();
      }
      return String(el.innerText || el.textContent || "").trim();
    };
    return collect(node).trim();
  }

  function isGeminiStopButtonVisible() {
    try {
      const stop = document.querySelector(
        "button[aria-label*='Stop'], button[aria-label*='Dừng'], button[aria-label*='Ngừng'], button[mattooltip*='Stop'], button[mattooltip*='Dừng'], button[mattooltip*='Ngừng'], .stop-icon, button[data-test-id='stop-button']"
      );
      return Boolean(stop && isVisible(stop));
    } catch (_) {
      return false;
    }
  }

  function armGeminiDomFallback(reqId, promptStr, preSendNodes, adapter) {
    clearDomFallback();
    const domCtx = createStreamContext();
    const trimmedPrompt = String(promptStr || "").trim();
    let lastChangeAt = 0;

    const findNewResponseNode = () => {
      const candidates = queryGeminiResponseNodes();
      for (let i = candidates.length - 1; i >= 0; i--) {
        const node = candidates[i];
        if (preSendNodes.has(node)) continue;
        const txt = extractVisibleAssistantText(node);
        if (!txt) continue;
        if (trimmedPrompt && txt === trimmedPrompt) continue;
        return { node, text: txt };
      }
      return null;
    };

    const checkAndStream = () => {
      if (state.activeRequestId !== reqId || state.streamCompletedForRequest) {
        clearDomFallback();
        return;
      }
      if (state.hasEmittedFirstDelta && state.domFallbackActiveRequestId !== reqId) {
        clearDomFallback();
        return;
      }
      // Never fire on auth/CAPTCHA/error pages
      const urlGate = isAuthOrConsentUrl(window.location.href, adapter);
      if (urlGate || queryFirst(adapter.captchaSelectors) || queryFirst(adapter.loginDomSelectors)) {
        clearDomFallback();
        emitBridgeEvent(urlGate || "attention_needed", "Auth/CAPTCHA gate during DOM fallback");
        emitChunk(reqId, "", true, "AUTH_REQUIRED: Gemini session requires attention");
        return;
      }

      const found = findNewResponseNode();
      if (!found) return;

      // Only activate DOM fallback if network stream has not bound OR bound stream has produced zero text
      if (state.domFallbackActiveRequestId !== reqId) {
        if (state.streamBoundRequestId === reqId && state.hasEmittedFirstDelta) {
          clearDomFallback();
          return;
        }
        state.domFallbackActiveRequestId = reqId;
        clearStreamStartWatchdog();
      }

      if (emitCumulativeUpdate(reqId, found.text, domCtx)) {
        lastChangeAt = Date.now();
        if (state.domFallbackIdleTimer) clearTimeout(state.domFallbackIdleTimer);
        state.domFallbackIdleTimer = setTimeout(() => {
          if (state.domFallbackActiveRequestId !== reqId || state.activeRequestId !== reqId) return;
          if (!isGeminiStopButtonVisible()) {
            clearDomFallback();
            state.streamCompletedForRequest = true;
            emitChunk(reqId, "", true, null);
          }
        }, 1200);
      } else if (
        lastChangeAt > 0 &&
        Date.now() - lastChangeAt >= 1200 &&
        !isGeminiStopButtonVisible()
      ) {
        clearDomFallback();
        state.streamCompletedForRequest = true;
        emitChunk(reqId, "", true, null);
      }
    };

    // Wait briefly so XHR/fetch interception always takes priority when active.
    state.domFallbackArmTimer = setTimeout(() => {
      state.domFallbackArmTimer = null;
      if (state.activeRequestId !== reqId || state.streamCompletedForRequest) return;
      if (state.streamBoundRequestId === reqId && state.hasEmittedFirstDelta) return;
      checkAndStream();
      if (state.activeRequestId !== reqId || state.streamCompletedForRequest) return;
      try {
        const root = document.body || document.documentElement;
        if (root && typeof MutationObserver === "function") {
          state.domFallbackObserver = new MutationObserver(checkAndStream);
          state.domFallbackObserver.observe(root, {
            childList: true,
            subtree: true,
            characterData: true,
          });
        }
      } catch (_) {}
      state.domFallbackPollTimer = setInterval(checkAndStream, 250);
    }, 3000);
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
    state.recentUnmatchedPostPaths = [];
    state.recentUnmatchedGetPaths = [];
    state.lastSubmitDiag = null;
    if (typeof syncDomWatcherVisibility === "function") {
      syncDomWatcherVisibility();
    }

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
          const authOrCaptcha = isAuthOrConsentUrl(window.location.href, adapter);
          if (authOrCaptcha) {
            return { __eaaGate: authOrCaptcha };
          }
          if (queryFirst(adapter.captchaSelectors)) {
            return { __eaaGate: "attention_needed" };
          }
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

      if (!inputEl || inputEl.__eaaGate) {
        const gateReason =
          inputEl && inputEl.__eaaGate === "login_required"
            ? "Login or consent page detected: " + String(window.location.href || "")
            : inputEl && inputEl.__eaaGate === "attention_needed"
              ? "CAPTCHA or verification detected: " + String(window.location.href || "")
              : "Chat input box not found";
        state.lastReportedStatus =
          inputEl && inputEl.__eaaGate ? inputEl.__eaaGate : "attention_needed";
        emitBridgeEvent(state.lastReportedStatus, gateReason);
        emitChunk(requestId, "", true, "AUTH_REQUIRED: " + gateReason);
        return false;
      }

      const maxInline = Number(adapter.maxInlineChars || 32000);
      const supportsUpload = adapter.supportsFileUpload !== false;
      const promptStr = String(promptText || "");
      const readInputText = (el) => {
        const tag = (el.tagName || "").toUpperCase();
        return tag === "TEXTAREA" || tag === "INPUT"
          ? String(el.value || "")
          : String(el.textContent || "");
      };
      if (supportsUpload && typeof promptText === "string" && promptText.length > maxInline) {
        await attachContextFile(inputEl, promptText, adapter);
      } else {
        setInputText(inputEl, promptStr);
      }

      if (promptStr.trim().length > 0 && readInputText(inputEl).trim().length === 0) {
        setInputText(inputEl, promptStr);
        if (readInputText(inputEl).trim().length === 0) {
          emitChunk(
            requestId,
            "",
            true,
            "BRIDGE_ERROR: Failed to insert prompt into chat input (" + adapter.provider + ")"
          );
          return false;
        }
      }

      const inputLenBeforeClick = readInputText(inputEl).trim().length;
      const overlayOpenBeforeClick = isAnyOverlayMenuOpen();
      const sendLookup = await waitForCondition(
        () => {
          const found = findValidSendButton(adapter.sendButtonSelectors);
          return found.el ? found : null;
        },
        2500,
        {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["disabled", "aria-disabled", "class", "aria-label"],
        }
      );
      const finalSendLookup = sendLookup || findValidSendButton(adapter.sendButtonSelectors);
      const sendBtn = sendLookup ? sendLookup.el : null;
      const candidateDiag = finalSendLookup ? finalSendLookup.candidateDiag : null;

      state.lastSubmitDiag = {
        sendBtnFound: Boolean(sendBtn),
        usedEnterFallback: !sendBtn,
        href: sanitizeUrlPath(window.location.href || ""),
        matchedSelector: candidateDiag ? candidateDiag.selector : null,
        btnTag: candidateDiag ? candidateDiag.tag : null,
        btnAriaLabel: candidateDiag ? candidateDiag.ariaLabel : null,
        btnDisabled: candidateDiag ? candidateDiag.disabled : null,
        inputLenBefore: inputLenBeforeClick,
        overlayOpen: overlayOpenBeforeClick,
      };
      const preSendGeminiNodes = new WeakSet();
      if (adapter.provider === "gemini_web") {
        for (const node of queryGeminiResponseNodes()) {
          preSendGeminiNodes.add(node);
        }
      }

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

      // Safe DOM fallback for Gemini ONLY if a genuinely new assistant response node renders
      // and fetch/XHR interception did not capture any text.
      const submittedReqId = String(requestId);
      if (adapter.provider === "gemini_web") {
        armGeminiDomFallback(submittedReqId, promptStr, preSendGeminiNodes, adapter);
      }

      // Event-driven stream-start watchdog: if no fetch/XHR stream endpoint matched within
      // 15s after submit, inspect page state and fail fast with diagnostics instead of hanging
      // until the gateway's 90s first-token timeout.
      clearStreamStartWatchdog();
      state.streamStartWatchdog = setTimeout(() => {
        state.streamStartWatchdog = null;
        if (
          state.activeRequestId === submittedReqId &&
          state.streamBoundRequestId !== submittedReqId &&
          state.domFallbackActiveRequestId !== submittedReqId &&
          !state.streamCompletedForRequest
        ) {
          let detected = null;
          try {
            detected = detectPageState(true);
          } catch (_) {}
          if (detected === "login_required" || detected === "attention_needed") {
            emitChunk(
              submittedReqId,
              "",
              true,
              "AUTH_REQUIRED: " +
                adapter.provider +
                " redirected to " +
                detected +
                " (" +
                sanitizeUrlPath(window.location.href || "") +
                ")"
            );
            return;
          }
          const diagParts = [];
          if (state.lastSubmitDiag) {
            diagParts.push(
              state.lastSubmitDiag.sendBtnFound ? "send=click" : "send=enter_fallback"
            );
            if (state.lastSubmitDiag.matchedSelector) {
              diagParts.push("sel=" + state.lastSubmitDiag.matchedSelector);
            }
            if (state.lastSubmitDiag.btnTag) {
              diagParts.push(
                "btn=" +
                  state.lastSubmitDiag.btnTag +
                  "(aria=" +
                  (state.lastSubmitDiag.btnAriaLabel || "none") +
                  ",disabled=" +
                  String(Boolean(state.lastSubmitDiag.btnDisabled)) +
                  ")"
              );
            }
            diagParts.push("input_before=" + String(state.lastSubmitDiag.inputLenBefore));
            diagParts.push("overlay_open=" + String(Boolean(state.lastSubmitDiag.overlayOpen)));
            diagParts.push("path=" + state.lastSubmitDiag.href);
          }
          try {
            const curInput = queryFirst(adapter.inputSelectors);
            if (curInput) {
              const remainingLen = readInputText(curInput).trim().length;
              diagParts.push("input_after=" + remainingLen);
            }
          } catch (_) {}
          if (state.recentUnmatchedPostPaths.length > 0) {
            diagParts.push("post_paths=" + state.recentUnmatchedPostPaths.join(","));
          }
          if (state.recentUnmatchedGetPaths.length > 0) {
            diagParts.push("get_paths=" + state.recentUnmatchedGetPaths.join(","));
          }
          emitChunk(
            submittedReqId,
            "",
            true,
            "STREAM_START_TIMEOUT: No matching " +
              adapter.provider +
              " stream started within 15s" +
              (diagParts.length > 0 ? " [" + diagParts.join("; ") + "]" : "")
          );
        }
      }, 15000);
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
    const urlGate = isAuthOrConsentUrl(href, adapter);
    if (urlGate === "attention_needed") {
      if (force || state.lastReportedStatus !== "attention_needed") {
        state.lastReportedStatus = "attention_needed";
        emitBridgeEvent("attention_needed", "Verification/CAPTCHA page detected: " + href);
      }
      return "attention_needed";
    }
    if (urlGate === "login_required") {
      if (force || state.lastReportedStatus !== "login_required") {
        state.lastReportedStatus = "login_required";
        emitBridgeEvent("login_required", "Login or consent page detected: " + href);
      }
      return "login_required";
    }

    // Check Cloudflare Turnstile / CAPTCHA
    const captchaEl = queryFirst(adapter.captchaSelectors);
    if (captchaEl) {
      if (force || state.lastReportedStatus !== "attention_needed") {
        state.lastReportedStatus = "attention_needed";
        emitBridgeEvent("attention_needed", "CAPTCHA or Cloudflare verification detected");
      }
      return "attention_needed";
    }

    // Check explicit login DOM elements
    const loginDomEl = queryFirst(adapter.loginDomSelectors);
    if (loginDomEl && isVisible(loginDomEl)) {
      if (force || state.lastReportedStatus !== "login_required") {
        state.lastReportedStatus = "login_required";
        emitBridgeEvent("login_required", "Login page detected: " + href);
      }
      return "login_required";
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
        return "ready";
      }
    }
    return null;
  }

  let domWatcherObserver = null;
  let domWatcherInterval = null;
  let domWatcherDebounceTimer = null;

  function stopDomWatcher() {
    if (domWatcherDebounceTimer) {
      clearTimeout(domWatcherDebounceTimer);
      domWatcherDebounceTimer = null;
    }
    if (domWatcherObserver) {
      try {
        domWatcherObserver.disconnect();
      } catch (_) {}
      domWatcherObserver = null;
    }
    if (domWatcherInterval) {
      clearInterval(domWatcherInterval);
      domWatcherInterval = null;
    }
  }

  function startDomWatcher() {
    if (domWatcherObserver || domWatcherInterval) return;
    if (isNativeDocumentHidden() && state.activeRequestId === null) {
      return;
    }
    const scheduleDetect = () => {
      // Pause DOM layout checks (getComputedStyle/getBoundingClientRect) while streaming
      if (state.activeRequestId !== null) return;
      if (isNativeDocumentHidden()) {
        stopDomWatcher();
        return;
      }
      if (domWatcherDebounceTimer) return;
      domWatcherDebounceTimer = setTimeout(() => {
        domWatcherDebounceTimer = null;
        if (state.activeRequestId !== null) return;
        if (isNativeDocumentHidden()) {
          stopDomWatcher();
          return;
        }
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
        domWatcherObserver = observer;
      }
    } catch (_) {}
    domWatcherInterval = setInterval(() => {
      if (state.activeRequestId !== null) return;
      if (isNativeDocumentHidden()) {
        stopDomWatcher();
        return;
      }
      try {
        detectPageState();
      } catch (_) {}
    }, 5000);
  }

  function syncDomWatcherVisibility() {
    if (isNativeDocumentHidden() && state.activeRequestId === null) {
      stopDomWatcher();
    } else if (document.readyState !== "loading") {
      startDomWatcher();
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", startDomWatcher, { once: true });
  } else {
    startDomWatcher();
  }

  function ping() {
    const adapter = getAdapter();
    return {
      ok: true,
      provider: adapter.provider,
      href: String(window.location.href || ""),
      status: state.lastReportedStatus,
      activeModel: readCurrentModelLabel(adapter),
      version: BRIDGE_VERSION,
    };
  }

  window.__EAA_BRIDGE__ = {
    ping,
    sendPrompt,
    abortRequest,
    detectPageState,
    discoverModels,
    selectModel,
    getActiveModel: () => readCurrentModelLabel(getAdapter()),
    version: BRIDGE_VERSION,
  };
  } catch (err) {
    console.warn("[EAA Bridge] initialization error:", err);
  }
})();
