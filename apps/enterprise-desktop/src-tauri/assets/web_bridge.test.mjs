import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BRIDGE_JS = fs.readFileSync(path.join(__dirname, "web_bridge.js"), "utf8");
const ADAPTERS_TOML = fs.readFileSync(path.join(__dirname, "web_adapters.toml"), "utf8").replace(/\r\n/g, "\n");

function parseTomlStringArray(sectionText, key) {
  const re = new RegExp(`^${key}\\s*=\\s*\\[([\\s\\S]*?)^\\]`, "m");
  const m = sectionText.match(re);
  if (!m) return [];
  const out = [];
  const itemRe = /"((?:[^"\\]|\\.)*)"/g;
  let im;
  while ((im = itemRe.exec(m[1])) !== null) {
    out.push(im[1].replace(/\\"/g, '"').replace(/\\\\/g, "\\"));
  }
  return out;
}

function loadProviderAdapterFromToml(providerKey) {
  const marker = `[providers.${providerKey}]`;
  const start = ADAPTERS_TOML.indexOf(marker);
  assert.notEqual(start, -1, `missing provider section ${marker}`);
  const rest = ADAPTERS_TOML.slice(start + marker.length);
  const nextSectionIdx = rest.search(/\n\[providers\.|\n\[\[providers\./);
  const section = nextSectionIdx === -1 ? rest : rest.slice(0, nextSectionIdx);

  const strField = (key) => {
    const m = section.match(new RegExp(`^${key}\\s*=\\s*"([^"]*)"`, "m"));
    return m ? m[1] : "";
  };
  const numField = (key, fallback) => {
    const m = section.match(new RegExp(`^${key}\\s*=\\s*(\\d+)`, "m"));
    return m ? Number(m[1]) : fallback;
  };
  const boolField = (key, fallback) => {
    const m = section.match(new RegExp(`^${key}\\s*=\\s*(true|false)`, "m"));
    return m ? m[1] === "true" : fallback;
  };

  return {
    provider: providerKey,
    streamFormat: strField("stream_format"),
    streamEndpointPatterns: parseTomlStringArray(section, "stream_endpoint_patterns"),
    inputSelectors: parseTomlStringArray(section, "input_selectors"),
    sendButtonSelectors: parseTomlStringArray(section, "send_button_selectors"),
    newChatSelectors: parseTomlStringArray(section, "new_chat_selectors"),
    fileInputSelectors: parseTomlStringArray(section, "file_input_selectors"),
    supportsFileUpload: boolField("supports_file_upload", true),
    captchaSelectors: parseTomlStringArray(section, "captcha_selectors"),
    loginDomSelectors: parseTomlStringArray(section, "login_dom_selectors"),
    loginUrlPatterns: parseTomlStringArray(section, "login_url_patterns"),
    modelPickerSelectors: parseTomlStringArray(section, "model_picker_selectors"),
    modelOptionSelectors: parseTomlStringArray(section, "model_option_selectors"),
    currentModelSelectors: parseTomlStringArray(section, "current_model_selectors"),
    knownModels: [],
    maxInlineChars: numField("max_inline_chars", 32000),
    keepAwakeWhenHidden: boolField("keep_awake_when_hidden", false),
  };
}

class FakeEvent {
  constructor(type, init = {}) {
    this.type = type;
    this.bubbles = Boolean(init.bubbles);
    this.cancelable = Boolean(init.cancelable);
    this.defaultPrevented = false;
    this.immediateStopped = false;
  }
  preventDefault() {
    if (this.cancelable) this.defaultPrevented = true;
  }
  stopPropagation() {}
  stopImmediatePropagation() {
    this.immediateStopped = true;
  }
}

class FakeInputEvent extends FakeEvent {
  constructor(type, init = {}) {
    super(type, init);
    this.inputType = init.inputType || "";
    this.data = init.data ?? null;
  }
}

class FakeKeyboardEvent extends FakeEvent {
  constructor(type, init = {}) {
    super(type, init);
    this.key = init.key || "";
    this.code = init.code || "";
    this.keyCode = init.keyCode || 0;
    this.which = init.which || 0;
  }
}

class FakeClipboardEvent extends FakeEvent {
  constructor(type, init = {}) {
    super(type, init);
    this.clipboardData = init.clipboardData || null;
  }
}

class FakeDragEvent extends FakeEvent {
  constructor(type, init = {}) {
    super(type, init);
    this.dataTransfer = init.dataTransfer || null;
  }
}

class FakeDataTransfer {
  constructor() {
    this.data = new Map();
    this.files = [];
    this.items = { add: (f) => this.files.push(f) };
  }
  setData(k, v) {
    this.data.set(k, v);
  }
  getData(k) {
    return this.data.get(k) || "";
  }
}

class FakeClassList {
  constructor(el) {
    this.el = el;
  }
  _set() {
    const raw = (this.el.attrs.get("class") || "").trim();
    return new Set(raw ? raw.split(/\s+/) : []);
  }
  contains(c) {
    return this._set().has(c);
  }
  add(...cs) {
    const s = this._set();
    for (const c of cs) s.add(c);
    this.el.attrs.set("class", [...s].join(" "));
  }
  remove(...cs) {
    const s = this._set();
    for (const c of cs) s.delete(c);
    this.el.attrs.set("class", [...s].join(" "));
  }
}

class FakeElement {
  constructor(tagName = "div", attrs = {}) {
    this.tagName = tagName.toUpperCase();
    this.attrs = new Map();
    this.children = [];
    this.parentNode = null;
    this.isConnected = true;
    this._text = "";
    this.value = "";
    this.disabled = false;
    this.hidden = false;
    this.focused = false;
    this.clickCount = 0;
    this.listeners = new Map();
    this.dispatchedEvents = [];
    this.classList = new FakeClassList(this);
    for (const [k, v] of Object.entries(attrs)) {
      if (k === "disabled") {
        this.disabled = Boolean(v);
        if (v) this.attrs.set("disabled", "");
      } else if (k === "textContent") {
        this._text = String(v);
      } else {
        this.attrs.set(k, String(v));
      }
    }
  }
  get id() {
    return this.attrs.get("id") || "";
  }
  set id(v) {
    this.attrs.set("id", String(v));
  }
  get className() {
    return this.attrs.get("class") || "";
  }
  set className(v) {
    this.attrs.set("class", String(v));
  }
  get textContent() {
    if (this.children.length > 0) {
      return this.children.map((c) => c.textContent).join("\n");
    }
    return this._text;
  }
  set textContent(v) {
    this.children = [];
    this._text = String(v ?? "");
  }
  get innerText() {
    return this.textContent;
  }
  getAttribute(name) {
    if (name === "disabled") return this.disabled ? "" : this.attrs.get("disabled") ?? null;
    return this.attrs.has(name) ? this.attrs.get(name) : null;
  }
  setAttribute(name, val) {
    this.attrs.set(name, String(val));
    if (name === "disabled") this.disabled = true;
  }
  hasAttribute(name) {
    if (name === "disabled") return this.disabled || this.attrs.has("disabled");
    return this.attrs.has(name);
  }
  appendChild(child) {
    if (child && child.__isFragment) {
      for (const c of child.children) {
        c.parentNode = this;
        this.children.push(c);
      }
      child.children = [];
      return child;
    }
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  replaceChildren(...nodes) {
    this.children = [];
    this._text = "";
    for (const n of nodes) this.appendChild(n);
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  dispatchEvent(ev) {
    this.dispatchedEvents.push(ev);
    const list = this.listeners.get(ev.type) || [];
    for (const fn of list) fn.call(this, ev);
    if (ev.bubbles && this.parentNode && typeof this.parentNode.dispatchEvent === "function") {
      this.parentNode.dispatchEvent(ev);
    }
    return !ev.defaultPrevented;
  }
  focus() {
    this.focused = true;
  }
  click() {
    this.clickCount += 1;
    this.dispatchEvent(new FakeEvent("click", { bubbles: true, cancelable: true }));
  }
  getBoundingClientRect() {
    if (this.hidden || this.attrs.get("style")?.includes("display:none")) {
      return { width: 0, height: 0, top: 0, left: 0 };
    }
    return { width: 120, height: 36, top: 10, left: 10 };
  }
  matches(selectorList) {
    const raw = String(selectorList || "").trim();
    if (!raw) return false;
    if (raw.includes(",")) {
      return raw.split(",").some((part) => this.matches(part));
    }
    const sel = raw;
    // Handle descendant combinators by splitting on spaces outside quotes/brackets
    const parts = sel.match(/(?:[^\s[\]]|\[[^\]]*\])+/g) || [];
    if (parts.length > 1) {
      if (!this.matchesSingle(parts[parts.length - 1])) return false;
      let anc = this.parentNode;
      for (let i = parts.length - 2; i >= 0; i--) {
        while (anc && !anc.matchesSingle?.(parts[i])) anc = anc.parentNode;
        if (!anc) return false;
        anc = anc.parentNode;
      }
      return true;
    }
    return this.matchesSingle(sel);
  }
  matchesSingle(tok) {
    let rem = tok;
    const attrMatches = [];
    rem = rem.replace(/\[([^\]]+)\]/g, (_, inner) => {
      attrMatches.push(inner);
      return "";
    });
    const tagMatch = rem.match(/^[a-zA-Z0-9-]+/);
    if (tagMatch) {
      if (this.tagName.toLowerCase() !== tagMatch[0].toLowerCase()) return false;
      rem = rem.slice(tagMatch[0].length);
    }
    const idMatches = rem.match(/#[a-zA-Z0-9_-]+/g) || [];
    for (const im of idMatches) {
      if (this.id !== im.slice(1)) return false;
    }
    const clsMatches = rem.match(/\.[a-zA-Z0-9_-]+/g) || [];
    for (const cm of clsMatches) {
      if (!this.classList.contains(cm.slice(1))) return false;
    }
    for (const am of attrMatches) {
      const m = am.match(/^([a-zA-Z0-9_-]+)\s*(\*=|\^=|\$=|=)\s*['"]([^'"]*)['"]$/);
      if (m) {
        const [, attr, op, val] = m;
        const actual = this.getAttribute(attr);
        if (actual === null) return false;
        if (op === "=" && actual !== val) return false;
        if (op === "*=" && !actual.includes(val)) return false;
        if (op === "^=" && !actual.startsWith(val)) return false;
        if (op === "$=" && !actual.endsWith(val)) return false;
      } else {
        if (!this.hasAttribute(am.trim())) return false;
      }
    }
    return true;
  }
}

function collectElements(root, selector) {
  const out = [];
  const visit = (node) => {
    if (!node || !Array.isArray(node.children)) return;
    for (const child of node.children) {
      if (child instanceof FakeElement) {
        if (child.matches(selector)) out.push(child);
        visit(child);
      }
    }
  };
  visit(root);
  return out;
}

function makeSseResponse(chunks, { status = 200, contentType = "text/event-stream; charset=utf-8" } = {}) {
  const encoder = new TextEncoder();
  const makeStream = () => {
    let idx = 0;
    return {
      getReader() {
        return {
          async read() {
            if (idx >= chunks.length) return { done: true, value: undefined };
            const value = encoder.encode(chunks[idx++]);
            return { done: false, value };
          },
          async cancel() {
            idx = chunks.length;
          },
        };
      },
    };
  };
  const headersMap = new Map();
  if (contentType !== null) headersMap.set("content-type", contentType);
  return {
    status,
    ok: status >= 200 && status < 300,
    headers: {
      get(k) {
        return headersMap.get(String(k).toLowerCase()) ?? null;
      },
    },
    body: makeStream(),
    clone() {
      return makeSseResponse(chunks, { status, contentType });
    },
  };
}

class FakeXMLHttpRequest {
  constructor() {
    this.readyState = 0;
    this.status = 0;
    this.responseType = "";
    this.responseText = "";
    this.listeners = new Map();
  }
  open(method, url) {
    this._method = method;
    this._url = url;
    this.readyState = 1;
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  _emit(type) {
    for (const fn of this.listeners.get(type) || []) fn.call(this);
  }
  send(body) {
    this._body = body;
    FakeXMLHttpRequest._instances.push(this);
    if (FakeXMLHttpRequest._onSend) FakeXMLHttpRequest._onSend(this);
  }
  abort() {
    this._aborted = true;
    this._emit("abort");
  }
  pushChunk(text, status = 200) {
    this.status = status;
    this.readyState = 3;
    this.responseText += text;
    this._emit("progress");
    this._emit("readystatechange");
  }
  finish(status = 200) {
    this.status = status;
    this.readyState = 4;
    this._emit("readystatechange");
  }
}
FakeXMLHttpRequest._instances = [];
FakeXMLHttpRequest._onSend = null;

function createBridgeEnv(adapter, { href = "https://example.com/", onFetch, onXhrSend, now } = {}) {
  const chunks = [];
  const bridgeEvents = [];
  const timers = [];
  let nextTimerId = 1;
  const docListeners = new Map();
  const docDispatched = [];

  const body = new FakeElement("body");
  const documentElement = new FakeElement("html");
  documentElement.appendChild(body);

  const document = {
    readyState: "complete",
    hidden: false,
    visibilityState: "visible",
    documentElement,
    body,
    activeElement: null,
    querySelector(sel) {
      return collectElements(documentElement, sel)[0] || null;
    },
    querySelectorAll(sel) {
      return collectElements(documentElement, sel);
    },
    createElement(tag) {
      return new FakeElement(tag);
    },
    createDocumentFragment() {
      return { __isFragment: true, children: [], appendChild(c) { this.children.push(c); return c; } };
    },
    createRange() {
      return { selectNodeContents() {}, collapse() {} };
    },
    execCommand() {
      return false;
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    dispatchEvent(ev) {
      docDispatched.push(ev);
      for (const fn of docListeners.get(ev.type) || []) fn(ev);
      return true;
    },
  };

  FakeXMLHttpRequest._instances = [];
  FakeXMLHttpRequest._onSend = onXhrSend || null;

  const location = { href, pathname: new URL(href).pathname };

  const windowObj = {
    __EAA_WEB_ADAPTER__: adapter,
    __TAURI__: {
      core: {
        invoke(cmd, args) {
          if (cmd === "plugin:web-bridge|on_web_stream_chunk") {
            chunks.push(args);
          } else if (cmd === "plugin:web-bridge|on_web_bridge_event") {
            bridgeEvents.push(args);
          }
          return Promise.resolve(null);
        },
      },
    },
    location,
    document,
    getComputedStyle(el) {
      return {
        display: el && el.hidden ? "none" : "block",
        visibility: "visible",
      };
    },
    getSelection() {
      return { removeAllRanges() {}, addRange() {} };
    },
    HTMLTextAreaElement: function () {},
    HTMLInputElement: function () {},
    fetch: onFetch || (async () => makeSseResponse([])),
    XMLHttpRequest: FakeXMLHttpRequest,
  };
  windowObj.HTMLTextAreaElement.prototype = { value: "" };
  windowObj.HTMLInputElement.prototype = { value: "" };

  const context = {
    window: windowObj,
    document,
    Document: function () {},
    Date: now
      ? class FakeDate extends Date {
          static now() {
            return now();
          }
        }
      : Date,
    URL,
    TextDecoder,
    atob,
    Uint8Array,
    Event: FakeEvent,
    InputEvent: FakeInputEvent,
    KeyboardEvent: FakeKeyboardEvent,
    ClipboardEvent: FakeClipboardEvent,
    DragEvent: FakeDragEvent,
    DataTransfer: FakeDataTransfer,
    File: class FakeFile {
      constructor(parts, name, opts) {
        this.parts = parts;
        this.name = name;
        this.type = opts?.type || "";
      }
    },
    MutationObserver: class FakeMutationObserver {
      constructor(cb) {
        this.cb = cb;
      }
      observe() {}
      disconnect() {}
    },
    console: { warn() {}, log() {}, error() {} },
    queueMicrotask,
    setTimeout(fn, ms) {
      const id = nextTimerId++;
      timers.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const t = timers.find((x) => x.id === id);
      if (t) t.cleared = true;
    },
    setInterval() {
      return 99999;
    },
    clearInterval() {},
  };
  context.Document.prototype = {};

  vm.createContext(context);
  vm.runInContext(BRIDGE_JS, context, { filename: "web_bridge.js" });

  const flushAsync = async (ticks = 10) => {
    for (let i = 0; i < ticks; i++) {
      await Promise.resolve();
    }
  };
  const runTimersByMs = (predicate) => {
    for (const t of [...timers]) {
      if (!t.cleared && predicate(t.ms)) {
        t.cleared = true;
        t.fn();
      }
    }
  };

  return {
    window: windowObj,
    document,
    body,
    location,
    chunks,
    bridgeEvents,
    docDispatched,
    timers,
    flushAsync,
    runTimersByMs,
    bridge: windowObj.__EAA_BRIDGE__,
  };
}

// ---------------------------------------------------------------------------
// 1. web_adapters.toml invariants
// ---------------------------------------------------------------------------
test("web_adapters.toml preserves critical invariants and tightens Claude/ChatGPT rules", () => {
  assert.match(ADAPTERS_TOML, /^version\s*=\s*1$/m);
  const claude = loadProviderAdapterFromToml("claude_web");
  const chatgpt = loadProviderAdapterFromToml("chatgpt_web");
  const gemini = loadProviderAdapterFromToml("gemini_web");

  assert.deepEqual(claude.streamEndpointPatterns, ["/chat_conversations/*/completion"]);
  assert.equal(
    claude.sendButtonSelectors.some((s) => s.includes("last-of-type")),
    false,
    "loose fieldset button[type='button']:last-of-type must be removed"
  );
  assert.equal(claude.maxInlineChars, 32000);
  assert.equal(chatgpt.maxInlineChars, 32000);
  assert.equal(gemini.maxInlineChars, 32000);
  assert.equal(gemini.keepAwakeWhenHidden, true);
  assert.equal(gemini.supportsFileUpload, true);
  assert.ok(ADAPTERS_TOML.includes("--disable-background-timer-throttling"));
  assert.ok(ADAPTERS_TOML.includes("CalculateNativeWinOcclusion"));
  assert.ok(ADAPTERS_TOML.includes('id = "4-neon"'));
  assert.ok(ADAPTERS_TOML.includes('id = "4-hydrogen"'));
  assert.ok(ADAPTERS_TOML.includes('id = "4-carbon"'));
  assert.ok(gemini.sendButtonSelectors.some((s) => s.includes("Gửi")));
  assert.ok(gemini.sendButtonSelectors.some((s) => s.includes("Send")));
  assert.ok(gemini.streamEndpointPatterns.includes("/v1/processSession"));
  assert.ok(gemini.streamEndpointPatterns.includes("StreamGenerate"));
  assert.ok(gemini.modelOptionSelectors.includes("gem-menu-item"));
  assert.ok(ADAPTERS_TOML.includes('id = "helium"'));
  assert.ok(ADAPTERS_TOML.includes('id = "auto"'));
  assert.ok(ADAPTERS_TOML.includes('"tự động"'));
});

// ---------------------------------------------------------------------------
// 2. Claude Web tests
// ---------------------------------------------------------------------------
test("Claude multi-request: metadata/title/GET/non-SSE JSON never hijack streamBoundRequestId", async () => {
  const adapter = loadProviderAdapterFromToml("claude_web");
  const env = createBridgeEnv(adapter, {
    href: "https://claude.ai/new",
    onFetch: async (url, init = {}) => {
      if (url.endsWith("/chat_conversations")) {
        return makeSseResponse(['{"uuid":"conv-1"}'], {
          contentType: "application/json",
        });
      }
      if (url.endsWith("/title")) {
        return makeSseResponse(['{"title":"ignored"}'], {
          contentType: "application/json",
        });
      }
      if (url.includes("/completion") && (init.method || "GET").toUpperCase() === "GET") {
        return makeSseResponse(['data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"WRONG_GET"}}\n\n']);
      }
      if (url.includes("/completion") && init.headers?.["x-non-sse"] === "1") {
        return makeSseResponse(['{"ok":true}'], { contentType: "application/json" });
      }
      return makeSseResponse([
        'data: {"type":"content_block_start","content_block":{"type":"thinking"}}\n\n',
        'data: {"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"secret reasoning"}}\n\n',
        'data: {"type":"content_block_delta","delta":{"type":"signature_delta","signature":"sig123"}}\n\n',
        'data: {"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{\\"bad\\":1}"}}\n\n',
        'data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}\n\n',
        'data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"Claude"}}\n\n',
        'data: {"type":"message_stop"}\n\n',
      ]);
    },
  });

  const input = new FakeElement("div", { class: "ProseMirror", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "aria-label": "Send message" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  const ok = await env.bridge.sendPrompt("req-c1", "Hi", false);
  assert.equal(ok, true);
  // Check ProseMirror <p> insertion + InputEvent("input")
  assert.equal(input.children.length, 1);
  assert.equal(input.children[0].tagName, "P");
  assert.equal(input.children[0].textContent, "Hi");
  assert.ok(input.dispatchedEvents.some((e) => e instanceof FakeInputEvent && e.type === "input"));

  // Fire non-stream / hijacking requests first
  await env.window.fetch("https://claude.ai/api/organizations/org1/chat_conversations", { method: "POST" });
  await env.window.fetch("https://claude.ai/api/organizations/org1/chat_conversations/conv-1/title", { method: "POST" });
  await env.window.fetch("https://claude.ai/api/organizations/org1/chat_conversations/conv-1/completion", { method: "GET" });
  await env.window.fetch("https://claude.ai/api/organizations/org1/chat_conversations/conv-1/completion", {
    method: "POST",
    headers: { "x-non-sse": "1" },
  });
  await env.flushAsync(12);
  assert.equal(env.chunks.length, 0, "none of the decoy requests may emit chunks or hijack the stream");

  // Now fire the real SSE completion request
  await env.window.fetch("https://claude.ai/api/organizations/org1/chat_conversations/conv-1/completion", {
    method: "POST",
  });
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  const text = env.chunks.map((c) => c.delta).join("");
  assert.equal(text, "Hello Claude");
  assert.ok(env.chunks.some((c) => c.heartbeat === true), "thinking_delta must emit heartbeat");
  assert.equal(env.chunks.at(-1).isDone, true);
  assert.equal(env.chunks.at(-1).error, null);
});

test("Claude handles message_delta stop_reason and overloaded_error / rate_limit_error / HTTP 529", async () => {
  const adapter = loadProviderAdapterFromToml("claude_web");
  const env = createBridgeEnv(adapter, {
    href: "https://claude.ai/new",
    onFetch: async (url) => {
      if (url.includes("overloaded")) {
        return makeSseResponse([
          'data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}\n\n',
        ]);
      }
      if (url.includes("http529")) {
        return makeSseResponse(['{"error":"overloaded"}'], { status: 529, contentType: "application/json" });
      }
      return makeSseResponse([
        'data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"OK"}}\n\n',
        'data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}\n\n',
      ]);
    },
  });

  const input = new FakeElement("div", { class: "ProseMirror", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "aria-label": "Send message" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-c2", "test", false);
  await env.window.fetch("https://claude.ai/api/organizations/o/chat_conversations/c1/completion", { method: "POST" });
  await env.flushAsync(20);
  assert.equal(env.chunks.map((c) => c.delta).join(""), "OK");
  assert.equal(env.chunks.at(-1).isDone, true);

  env.chunks.length = 0;
  await env.bridge.sendPrompt("req-c3", "test", false);
  await env.window.fetch("https://claude.ai/api/organizations/o/chat_conversations/overloaded/completion", { method: "POST" });
  await env.flushAsync(20);
  assert.match(env.chunks.at(-1).error || "", /^RATE_LIMITED:.*overloaded_error/);

  env.chunks.length = 0;
  await env.bridge.sendPrompt("req-c4", "test", false);
  await env.window.fetch("https://claude.ai/api/organizations/o/chat_conversations/http529/completion", { method: "POST" });
  await env.flushAsync(20);
  assert.match(env.chunks.at(-1).error || "", /^RATE_LIMITED: HTTP 529/);
});

// ---------------------------------------------------------------------------
// 3. ChatGPT Web tests
// ---------------------------------------------------------------------------
test("ChatGPT ignores GET/conversations/gen_title and intercepts POST /backend-api/f/conversation", async () => {
  const adapter = loadProviderAdapterFromToml("chatgpt_web");
  const env = createBridgeEnv(adapter, {
    href: "https://chatgpt.com/",
    onFetch: async (url) => {
      if (url.includes("/backend-api/conversations") || url.includes("gen_title") || url.includes("/prepare")) {
        return makeSseResponse([
          'data: {"message":{"author":{"role":"assistant"},"content":{"content_type":"text","parts":["WRONG"]},"status":"finished_successfully"}}\n\n',
        ]);
      }
      return makeSseResponse([
        'event: delta\n',
        'data: {"o":"add","v":{"message":{"id":"t1","author":{"role":"assistant"},"content":{"content_type":"thoughts","parts":[""]},"status":"in_progress"}}}\n\n',
        'data: {"p":"/message/content/thoughts/0/content","o":"append","v":"internal thought"}\n\n',
        'data: {"v":" more thought"}\n\n',
        'data: {"p":"/message/status","o":"replace","v":"finished_successfully"}\n\n',
        'event: delta\n',
        'data: {"o":"add","v":{"message":{"id":"a1","author":{"role":"assistant"},"content":{"content_type":"text","parts":[""]},"status":"in_progress"}}}\n\n',
        'data: {"p":"/message/content/parts/0","o":"append","v":"Hello "}\n\n',
        'data: {"o":"patch","v":[{"p":"/message/content/parts/0","o":"append","v":"ChatGPT!"},{"p":"/message/status","o":"replace","v":"finished_successfully"}]}\n\n',
      ]);
    },
  });

  const input = new FakeElement("div", { id: "prompt-textarea", contenteditable: "true" });
  const stopBtn = new FakeElement("button", { "data-testid": "stop-button", "aria-label": "Stop generating" });
  const voiceBtn = new FakeElement("button", { "data-testid": "composer-speech-button", "aria-label": "Use voice mode" });
  const realSend = new FakeElement("button", { "data-testid": "send-button", "aria-label": "Send prompt" });
  env.body.appendChild(stopBtn);
  env.body.appendChild(voiceBtn);
  env.body.appendChild(input);
  env.body.appendChild(realSend);

  await env.bridge.sendPrompt("req-g1", "Line 1\nLine 2", false);
  // Verify ProseMirror #prompt-textarea <p> paragraphs + InputEvent
  assert.equal(input.children.length, 2);
  assert.equal(input.children[0].textContent, "Line 1");
  assert.equal(input.children[1].textContent, "Line 2");
  assert.ok(input.dispatchedEvents.some((e) => e instanceof FakeInputEvent && e.type === "input"));
  assert.equal(stopBtn.clickCount, 0);
  assert.equal(voiceBtn.clickCount, 0);
  assert.equal(realSend.clickCount, 1);

  await env.window.fetch("https://chatgpt.com/backend-api/conversations?offset=0", { method: "GET" });
  await env.window.fetch("https://chatgpt.com/backend-api/conversations", { method: "POST" });
  await env.window.fetch("https://chatgpt.com/backend-api/conversation/gen_title", { method: "POST" });
  await env.window.fetch("https://chatgpt.com/backend-api/f/conversation/prepare", { method: "POST" });
  await env.flushAsync(12);
  assert.equal(env.chunks.length, 0);

  await env.window.fetch("https://chatgpt.com/backend-api/f/conversation?model=gpt-5", { method: "POST" });
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  const combined = env.chunks.map((c) => c.delta).join("");
  assert.equal(combined, "Hello ChatGPT!");
  assert.ok(env.chunks.some((c) => c.heartbeat === true), "thoughts must emit heartbeat");
  assert.equal(env.chunks.at(-1).isDone, true);
});

test("ChatGPT legacy cumulative SSE skips user/thoughts/code and completes on finished_successfully", async () => {
  const adapter = loadProviderAdapterFromToml("chatgpt_web");
  const env = createBridgeEnv(adapter, {
    href: "https://chatgpt.com/",
    onFetch: async () =>
      makeSseResponse([
        'data: {"message":{"id":"u1","author":{"role":"user"},"content":{"content_type":"text","parts":["USER_PROMPT"]},"status":"finished_successfully"}}\n\n',
        'data: {"message":{"id":"r1","author":{"role":"assistant"},"content":{"content_type":"reasoning_recap","parts":["THOUGHT"]},"status":"finished_successfully"}}\n\n',
        'data: {"message":{"id":"c1","author":{"role":"assistant"},"content":{"content_type":"code","parts":["print(1)"]},"status":"finished_successfully"}}\n\n',
        'data: {"message":{"id":"a1","author":{"role":"assistant"},"content":{"content_type":"text","parts":["Alpha"]},"status":"in_progress"}}\n\n',
        'data: {"message":{"id":"a1","author":{"role":"assistant"},"content":{"content_type":"text","parts":["Alpha Beta"]},"status":"finished_successfully"}}\n\n',
      ]),
  });

  const input = new FakeElement("div", { id: "prompt-textarea", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "data-testid": "send-button" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-g2", "hi", false);
  await env.window.fetch("https://chatgpt.com/backend-api/conversation/", { method: "POST" });
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  assert.equal(env.chunks.map((c) => c.delta).join(""), "Alpha Beta");
  assert.equal(env.chunks.at(-1).isDone, true);
});

test("selectModel always closes menu via Escape + fallback when no option matches", async () => {
  const adapter = loadProviderAdapterFromToml("chatgpt_web");
  const env = createBridgeEnv(adapter, { href: "https://chatgpt.com/" });
  const picker = new FakeElement("button", {
    "data-testid": "model-switcher-dropdown-button",
    textContent: "GPT-4o",
    "aria-expanded": "true",
  });
  const menu = new FakeElement("div", { role: "menu" });
  const opt = new FakeElement("div", { role: "menuitem", textContent: "Unrelated Option" });
  menu.appendChild(opt);
  env.body.appendChild(picker);
  env.body.appendChild(menu);

  const ok = await env.bridge.selectModel("nonexistent-model-xyz");
  assert.equal(ok, false);
  assert.ok(
    env.docDispatched.some((e) => e instanceof FakeKeyboardEvent && e.key === "Escape"),
    "Escape key must be dispatched to close menu"
  );
  assert.ok(picker.clickCount >= 2, "fallback toggle click must run when overlay menu remains open");
});

// ---------------------------------------------------------------------------
// 4. Gemini Web XHR/fetch format + RPC errors
// ---------------------------------------------------------------------------
test("Gemini XHR parses cumulative wrb.fr deltas, thinking heartbeat, and end frame", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { class: "send-button", "aria-label": "Send message" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-gem1", "hello", false);
  const xhr = new env.window.XMLHttpRequest();
  xhr.open("POST", "https://gemini.google.com/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate?bl=boq");
  xhr.send("f.req=...");

  const thinkingCandidate = Array(38).fill(null);
  thinkingCandidate[1] = [];
  thinkingCandidate[37] = ["thinking..."];
  const thinkingInner = [null, null, null, null, [thinkingCandidate]];
  const text1Inner = [null, null, null, null, [["rc_1", ["Hello "]]]];
  const text2Inner = [null, null, null, null, [["rc_1", ["Hello Gemini!"]]]];

  xhr.pushChunk(")]}'\n123\n" + JSON.stringify([["wrb.fr", null, JSON.stringify(thinkingInner)]]) + "\n");
  xhr.pushChunk("124\n" + JSON.stringify([["wrb.fr", null, JSON.stringify(text1Inner)]]) + "\n");
  xhr.pushChunk("125\n" + JSON.stringify([["wrb.fr", null, JSON.stringify(text2Inner)]]) + "\n");
  xhr.pushChunk(JSON.stringify([["e", 4]]) + "\n");
  xhr.finish(200);

  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  assert.equal(env.chunks.map((c) => c.delta).join(""), "Hello Gemini!");
  assert.ok(env.chunks.some((c) => c.heartbeat === true));
  assert.equal(env.chunks.at(-1).isDone, true);
  assert.equal(env.chunks.at(-1).error, null);
});

for (const [code, expectedPrefix, expectAttention] of [
  [8, "RATE_LIMITED:", false],
  [16, "AUTH_REQUIRED:", true],
  [7, "AUTH_REQUIRED:", true],
]) {
  test(`Gemini RPC error code ${code} maps to ${expectedPrefix}`, async () => {
    const adapter = loadProviderAdapterFromToml("gemini_web");
    const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
    const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
    const sendBtn = new FakeElement("button", { class: "send-button", "aria-label": "Send message" });
    env.body.appendChild(input);
    env.body.appendChild(sendBtn);

    await env.bridge.sendPrompt(`req-gem-err-${code}`, "hello", false);
    const xhr = new env.window.XMLHttpRequest();
    xhr.open("POST", "https://gemini.google.com/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate");
    xhr.send("f.req=...");
    xhr.pushChunk(JSON.stringify([["wrb.fr", null, null, null, null, [code]]]) + "\n");
    xhr.finish(200);
    await env.flushAsync(20);

    assert.ok(env.chunks.at(-1).error.startsWith(expectedPrefix), env.chunks.at(-1).error);
    if (expectAttention) {
      assert.ok(env.bridgeEvents.some((e) => e.event === "attention_needed"));
    }
  });
}

// ---------------------------------------------------------------------------
// 5. STREAM_START_TIMEOUT diagnostics, invalid send buttons, AUTH/RATE errors
// ---------------------------------------------------------------------------
// Minimal protobuf encoder for constructing authentic Gemini WebChannel test frames
function encodeVarint(val) {
  const out = [];
  let v = val >>> 0;
  while (v >= 0x80) {
    out.push((v & 0x7f) | 0x80);
    v >>>= 7;
  }
  out.push(v);
  return Uint8Array.from(out);
}

function concatBytes(...arrays) {
  const total = arrays.reduce((s, a) => s + a.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const a of arrays) {
    out.set(a, off);
    off += a.length;
  }
  return out;
}

function pbVarint(fieldNum, val) {
  return concatBytes(encodeVarint((fieldNum << 3) | 0), encodeVarint(val));
}

function pbBytes(fieldNum, bytes) {
  return concatBytes(encodeVarint((fieldNum << 3) | 2), encodeVarint(bytes.length), bytes);
}

function pbStr(fieldNum, str) {
  return pbBytes(fieldNum, new TextEncoder().encode(str));
}

function toBase64(bytes) {
  let bin = "";
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return Buffer.from(bin, "binary").toString("base64");
}

function webChannelFrame(seq, payloadStr) {
  const json = JSON.stringify([[seq, [payloadStr]]]);
  // Live Gemini WebChannel frames have NO trailing newline on active chunks
  return `${json.length}\n${json}`;
}

function buildGeminiCandidateProto({ text, echoedPrompt, statusFlag = 0, candDoneFlag = 1, thinkingNote = "" }) {
  const candFields = [pbStr(1, "rc_abc123")];
  if (text !== undefined && text !== null) {
    candFields.push(pbBytes(2, pbStr(1, text)));
  }
  candFields.push(pbBytes(9, pbVarint(1, candDoneFlag)));
  if (thinkingNote) {
    candFields.push(pbStr(29, thinkingNote));
  }
  const f44Fields = [pbBytes(5, concatBytes(...candFields))];
  if (echoedPrompt) {
    // 2.7.1.4.4.27.1.2.3 must NEVER be emitted as assistant text!
    f44Fields.push(pbBytes(27, pbBytes(1, pbBytes(2, pbStr(3, echoedPrompt)))));
  }
  const f271 = concatBytes(
    pbVarint(1, statusFlag),
    pbBytes(4, pbBytes(4, concatBytes(...f44Fields)))
  );
  return toBase64(pbBytes(2, pbBytes(7, pbBytes(1, f271))));
}

function buildGeminiConvIdProto(convId) {
  const f44 = pbBytes(2, pbStr(1, convId));
  const f271 = concatBytes(pbVarint(1, 0), pbBytes(4, pbBytes(4, f44)));
  return toBase64(pbBytes(2, pbBytes(7, pbBytes(1, f271))));
}

test("Gemini WebChannel ignores POST count=0 handshake, decodes GET TYPE=xmlhttp protobuf without trailing newlines, and ignores 2.7.1.4.4.27 echoed prompt", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "aria-label": "Gửi tin nhắn" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-wc-1", "SECRET_PROMPT_ECHO", false);

  // Step 1: POST count=0 handshake must NOT hijack streamBoundRequestId
  const postHandshake = new env.window.XMLHttpRequest();
  postHandshake.open("POST", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=101&CVER=22");
  postHandshake.send("count=0");
  postHandshake.pushChunk('51\n[[0,["c","SESS_SECRET",null,8,15,30000]]]\n');
  postHandshake.finish(200);
  await env.flushAsync(10);
  assert.equal(env.chunks.length, 0, "POST count=0 handshake must never bind or emit");

  // Step 2: GET TYPE=xmlhttp is THE real streaming response channel
  const getStream = new env.window.XMLHttpRequest();
  getStream.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=0&TYPE=xmlhttp&SID=REDACT");
  getStream.send(null);

  // Step 3 & 4: POST setup & prompt requests must also be ignored
  const postPrompt = new env.window.XMLHttpRequest();
  postPrompt.open("POST", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=102&CVER=22");
  postPrompt.send("count=1&ofs=1&req0___data__=abc");
  postPrompt.finish(200);

  // Push WebChannel chunks WITHOUT trailing newlines
  getStream.pushChunk(webChannelFrame(1, "noop"));
  getStream.pushChunk(webChannelFrame(2, "CgA="));
  getStream.pushChunk(webChannelFrame(3, buildGeminiConvIdProto("c_deadbeef")));
  await env.flushAsync(10);
  assert.ok(env.chunks.some((c) => c.heartbeat === true), "noop/keepalive/conv frames must emit heartbeat");
  assert.equal(env.chunks.map((c) => c.delta).join(""), "");

  // Push candidate frame with echoed prompt in 2.7.1.4.4.27.1.2.3 + Vietnamese UTF-8 text
  getStream.pushChunk(
    webChannelFrame(
      5,
      buildGeminiCandidateProto({
        text: "Xin chào ",
        echoedPrompt: "SECRET_PROMPT_ECHO",
        statusFlag: 0,
        candDoneFlag: 1,
      })
    )
  );
  getStream.pushChunk(
    webChannelFrame(
      6,
      buildGeminiCandidateProto({
        text: "Xin chào Gemini!",
        echoedPrompt: "SECRET_PROMPT_ECHO",
        statusFlag: 1,
        candDoneFlag: 2,
      })
    )
  );
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  const combined = env.chunks.map((c) => c.delta).join("");
  assert.equal(combined, "Xin chào Gemini!");
  assert.equal(combined.includes("SECRET_PROMPT_ECHO"), false, "must never emit echoed prompt 2.7.1.4.4.27");
  assert.equal(env.chunks.at(-1).isDone, true, "statusFlag=1 / 5.9.1=2 must finalize stream");
  assert.equal(env.chunks.at(-1).error, null);
});

test("Gemini DOM fallback activates only for genuinely new assistant nodes, skips user/thoughts, and aborts on auth gate", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { class: "send-button", "aria-label": "Gửi tin nhắn" });
  // Pre-existing response node must be ignored
  const oldResp = new FakeElement("model-response");
  const oldContent = new FakeElement("message-content", { textContent: "OLD_REPLY" });
  oldResp.appendChild(oldContent);
  env.body.appendChild(oldResp);
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-dom-1", "MY_USER_PROMPT", false);
  // Add a user-query node (must never be picked) and a new assistant node with model-thoughts
  const userQ = new FakeElement("user-query");
  userQ.appendChild(new FakeElement("message-content", { textContent: "MY_USER_PROMPT" }));
  env.body.appendChild(userQ);

  const newResp = new FakeElement("model-response");
  const newContent = new FakeElement("message-content");
  const thoughts = new FakeElement("model-thoughts", { textContent: "INTERNAL_THOUGHT" });
  const md = new FakeElement("div", { class: "markdown", textContent: "DOM_OK" });
  newContent.appendChild(thoughts);
  newContent.appendChild(md);
  newResp.appendChild(newContent);
  env.body.appendChild(newResp);

  // Trigger DOM fallback arm timer (3000ms) + idle finish timer (1200ms)
  env.runTimersByMs((ms) => ms === 3000);
  await env.flushAsync(15);
  env.runTimersByMs((ms) => ms === 1200);
  await env.flushAsync(15);

  const text = env.chunks.map((c) => c.delta).join("");
  assert.equal(text, "DOM_OK");
  assert.equal(text.includes("OLD_REPLY"), false);
  assert.equal(text.includes("MY_USER_PROMPT"), false);
  assert.equal(text.includes("INTERNAL_THOUGHT"), false);
  assert.equal(env.chunks.at(-1).isDone, true);
});

test("Gemini selectModel dismisses CDK overlay via activeElement Escape + backdrop click and restores focus", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const picker = new FakeElement("button", {
    "data-test-id": "bard-mode-menu-button",
    textContent: "Helium",
    "aria-expanded": "true",
  });
  const overlay = new FakeElement("div", { class: "cdk-overlay-pane" });
  const menu = new FakeElement("div", { role: "menu" });
  const item = new FakeElement("gem-menu-item", { textContent: "Helium", "data-test-id": "bard-mode-option-56fdd199312815e2" });
  menu.appendChild(item);
  overlay.appendChild(menu);
  const backdrop = new FakeElement("div", { class: "cdk-overlay-backdrop-showing" });
  backdrop.addEventListener("click", () => {
    overlay.hidden = true;
  });
  env.body.appendChild(input);
  env.body.appendChild(picker);
  env.body.appendChild(overlay);
  env.body.appendChild(backdrop);
  env.document.activeElement = item;

  const ok = await env.bridge.selectModel("4-hydrogen");
  assert.equal(ok, false);
  assert.ok(
    item.dispatchedEvents.some((e) => e instanceof FakeKeyboardEvent && e.key === "Escape"),
    "must dispatch Escape on activeElement (GEM-MENU-ITEM)"
  );
  assert.equal(backdrop.clickCount, 1, "must click CDK backdrop when Escape does not dismiss overlay");
  assert.equal(input.focused, true, "must restore focus to chat input after dismissing overlay");
});

test("STREAM_START_TIMEOUT includes rich sanitized diagnostics without leaking prompt or secrets", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app?token=SECRET123" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { class: "send-button", "aria-label": "Send message" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  const secretPrompt = "MY_SUPER_SECRET_PROMPT_TEXT";
  await env.bridge.sendPrompt("req-timeout", secretPrompt, false);
  await env.window.fetch("https://gemini.google.com/_/BardChatUi/data/batchexecute?rt=c&sid=TOP_SECRET", {
    method: "POST",
  });
  await env.window.fetch("https://geminiweb-pa.clients6.google.com/v1/other?key=API_SECRET", {
    method: "GET",
  });
  await env.flushAsync(10);

  env.runTimersByMs((ms) => ms === 15000);
  await env.flushAsync(15);

  const err = env.chunks.at(-1)?.error || "";
  assert.match(err, /^STREAM_START_TIMEOUT:/);
  assert.match(err, /send=click/);
  assert.match(err, /sel=button\.send-button/);
  assert.match(err, /btn=button\(aria=Send message,disabled=false\)/);
  assert.match(err, /input_before=/);
  assert.match(err, /input_after=/);
  assert.match(err, /overlay_open=false/);
  assert.match(err, /post_paths=\/_\/BardChatUi\/data\/batchexecute/);
  assert.match(err, /get_paths=\/v1\/other/);
  assert.equal(err.includes(secretPrompt), false, "must never leak prompt text");
  assert.equal(err.includes("TOP_SECRET"), false, "must never leak query secrets");
  assert.equal(err.includes("API_SECRET"), false, "must never leak GET query secrets");
  assert.equal(err.includes("SECRET123"), false, "must never leak URL token");
});

test("invalid send buttons (stop, voice, mic, attach, upload, menu) are strictly rejected", async () => {
  const adapter = loadProviderAdapterFromToml("chatgpt_web");
  const env = createBridgeEnv(adapter, { href: "https://chatgpt.com/" });
  const form = new FakeElement("form");
  const input = new FakeElement("div", { id: "prompt-textarea", contenteditable: "true" });
  const badButtons = [
    new FakeElement("button", { type: "submit", "aria-label": "Stop generating" }),
    new FakeElement("button", { type: "submit", "aria-label": "Use voice mode" }),
    new FakeElement("button", { type: "submit", "aria-label": "Microphone" }),
    new FakeElement("button", { type: "submit", "aria-label": "Attach file" }),
    new FakeElement("button", { type: "submit", "aria-label": "Upload image" }),
    new FakeElement("button", { type: "submit", "aria-haspopup": "menu", "aria-label": "More" }),
  ];
  form.appendChild(input);
  for (const b of badButtons) form.appendChild(b);
  env.body.appendChild(form);

  const sendPromise = env.bridge.sendPrompt("req-bad-btn", "hello", false);
  await env.flushAsync(10);
  env.runTimersByMs((ms) => ms === 2500);
  await sendPromise;
  for (const b of badButtons) {
    assert.equal(b.clickCount, 0, `invalid button '${b.getAttribute("aria-label")}' must not be clicked`);
  }
  assert.ok(
    input.dispatchedEvents.some((e) => e instanceof FakeKeyboardEvent && e.key === "Enter"),
    "must fall back to Enter when only invalid buttons exist"
  );
});

test("AUTH_REQUIRED on HTTP 401/403, login redirect, CAPTCHA, and RATE_LIMITED on HTTP 429", async () => {
  const adapter = loadProviderAdapterFromToml("chatgpt_web");

  for (const [status, prefix] of [
    [401, "AUTH_REQUIRED: HTTP 401 [auth_reason=fetch_http_401]"],
    [403, "AUTH_REQUIRED: HTTP 403 [auth_reason=fetch_http_403]"],
    [429, "RATE_LIMITED: HTTP 429"],
  ]) {
    const env = createBridgeEnv(adapter, {
      href: "https://chatgpt.com/",
      onFetch: async () => makeSseResponse([""], { status, contentType: "application/json" }),
    });
    const input = new FakeElement("div", { id: "prompt-textarea", contenteditable: "true" });
    const sendBtn = new FakeElement("button", { "data-testid": "send-button" });
    env.body.appendChild(input);
    env.body.appendChild(sendBtn);

    await env.bridge.sendPrompt(`req-http-${status}`, "hi", false);
    await env.window.fetch("https://chatgpt.com/backend-api/conversation", { method: "POST" });
    await env.flushAsync(20);
    assert.equal(env.chunks.at(-1).error, prefix);
  }

  // Login redirect
  const loginEnv = createBridgeEnv(adapter, { href: "https://auth.openai.com/u/login" });
  const loginOk = await loginEnv.bridge.sendPrompt("req-login", "hi", false);
  assert.equal(loginOk, false);
  assert.match(loginEnv.chunks.at(-1).error, /^AUTH_REQUIRED:/);

  // CAPTCHA element
  const capEnv = createBridgeEnv(adapter, { href: "https://chatgpt.com/" });
  capEnv.body.appendChild(new FakeElement("div", { id: "cf-turnstile" }));
  const capOk = await capEnv.bridge.sendPrompt("req-cap", "hi", false);
  assert.equal(capOk, false);
  assert.match(capEnv.chunks.at(-1).error, /^AUTH_REQUIRED:/);
});

// ---------------------------------------------------------------------------
// 6. S18-01: Gemini WebChannel 60s GET rotation, post-delta heartbeats, vi stop
// ---------------------------------------------------------------------------
test("Gemini WebChannel overlapping GET #1 -> GET #2 rotation preserves cumulative text, emits post-delta noop heartbeats, and ignores GET #1 non-terminal close/error", async () => {
  let fakeNow = Date.now();
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, {
    href: "https://gemini.google.com/app",
    now: () => fakeNow,
  });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "aria-label": "Gửi tin nhắn" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-wc-rot-overlap", "hi", false);

  // GET #1 opens and emits pre-delta noop + partial text
  const get1 = new env.window.XMLHttpRequest();
  get1.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=0&TYPE=xmlhttp");
  get1.send(null);
  get1.pushChunk(webChannelFrame(1, "noop"));
  get1.pushChunk(
    webChannelFrame(
      2,
      buildGeminiCandidateProto({ text: "Xin chào ", statusFlag: 0, candDoneFlag: 1 })
    )
  );
  await env.flushAsync(15);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(10);

  // GET #2 opens while GET #1 is still open (60s overlapping rotation)
  const get2 = new env.window.XMLHttpRequest();
  get2.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=1&TYPE=xmlhttp");
  get2.send(null);
  await env.flushAsync(10);

  // GET #1 closes non-terminally (HTTP 200 without done/stop/close) and fires error afterwards
  get1.finish(200);
  get1._emit("error");
  await env.flushAsync(15);

  assert.equal(
    env.chunks.some((c) => c.isDone === true || c.error !== null),
    false,
    "non-terminal GET #1 close/error must not finalize request while GET #2 is active"
  );

  // Advance past 3000ms heartbeat throttle and verify POST-DELTA noop emits a heartbeat
  fakeNow += 3500;
  const hbCountBefore = env.chunks.filter((c) => c.heartbeat === true).length;
  get2.pushChunk(webChannelFrame(3, "noop"));
  await env.flushAsync(10);
  const hbCountAfter = env.chunks.filter((c) => c.heartbeat === true).length;
  assert.ok(
    hbCountAfter > hbCountBefore,
    "noop frame after first extracted text must emit a post-delta heartbeat"
  );

  // GET #2 finishes with cumulative text (must NOT duplicate 'Xin chào ')
  get2.pushChunk(
    webChannelFrame(
      4,
      buildGeminiCandidateProto({ text: "Xin chào Gemini!", statusFlag: 1, candDoneFlag: 2 })
    )
  );
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  assert.equal(env.chunks.map((c) => c.delta).join(""), "Xin chào Gemini!");
  assert.equal(env.chunks.at(-1).isDone, true);
  assert.equal(env.chunks.at(-1).error, null);
});

test("Gemini WebChannel gap rotation keeps request alive during 20ms gap before GET #2 opens (no EMPTY_STREAM_RESPONSE)", async () => {
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, { href: "https://gemini.google.com/app" });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const sendBtn = new FakeElement("button", { "aria-label": "Gửi tin nhắn" });
  env.body.appendChild(input);
  env.body.appendChild(sendBtn);

  await env.bridge.sendPrompt("req-wc-rot-gap", "hi", false);

  const get1 = new env.window.XMLHttpRequest();
  get1.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=0&TYPE=xmlhttp");
  get1.send(null);
  get1.pushChunk(webChannelFrame(1, "noop"));
  const preCloseTimerIds = new Set(env.timers.map((t) => t.id));
  // Close GET #1 non-terminally BEFORE GET #2 opens (with zero text emitted yet)
  get1.finish(200);
  await env.flushAsync(10);

  assert.equal(
    env.chunks.some((c) => c.isDone === true || c.error !== null),
    false,
    "non-terminal GET #1 close must enter 3000ms grace window instead of emitting EMPTY_STREAM_RESPONSE"
  );
  const graceTimersBefore = env.timers.filter(
    (t) => t.ms === 3000 && !t.cleared && !preCloseTimerIds.has(t.id)
  );
  assert.equal(graceTimersBefore.length, 1, "3000ms WebChannel grace timer must be armed");

  // Simulate 20ms rotation gap before GET #2 opens
  await new Promise((resolve) => setTimeout(resolve, 20));
  const get2 = new env.window.XMLHttpRequest();
  get2.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=1&TYPE=xmlhttp");
  get2.send(null);
  await env.flushAsync(10);

  assert.equal(
    graceTimersBefore[0].cleared,
    true,
    "attaching rotated GET #2 must cancel the pending grace timer"
  );

  get2.pushChunk(
    webChannelFrame(
      2,
      buildGeminiCandidateProto({ text: "Gap OK!", statusFlag: 1, candDoneFlag: 2 })
    )
  );
  await env.flushAsync(25);
  env.runTimersByMs((ms) => ms === 16);
  await env.flushAsync(15);

  assert.equal(env.chunks.map((c) => c.delta).join(""), "Gap OK!");
  assert.equal(
    env.chunks.some((c) => String(c.error || "").includes("EMPTY_STREAM_RESPONSE")),
    false
  );
  assert.equal(env.chunks.at(-1).isDone, true);
  assert.equal(env.chunks.at(-1).error, null);
});

test("Vietnamese stop label 'Ngừng tạo câu trả lời' extends WebChannel grace via isGeminiStopButtonVisible and is rejected by isInvalidSendButton", async () => {
  let fakeNow = Date.now();
  const adapter = loadProviderAdapterFromToml("gemini_web");
  const env = createBridgeEnv(adapter, {
    href: "https://gemini.google.com/app",
    now: () => fakeNow,
  });
  const input = new FakeElement("div", { class: "ql-editor", contenteditable: "true" });
  const viStopBtn = new FakeElement("button", {
    class: "send-button",
    "aria-label": "Ngừng tạo câu trả lời",
  });
  env.body.appendChild(input);
  env.body.appendChild(viStopBtn);

  // sendPrompt must reject 'Ngừng tạo câu trả lời' as an invalid send button
  const sendPromise = env.bridge.sendPrompt("req-vi-stop", "hello", false);
  await env.flushAsync(10);
  env.runTimersByMs((ms) => ms === 2500);
  await sendPromise;

  assert.equal(
    viStopBtn.clickCount,
    0,
    "isInvalidSendButton must reject Vietnamese 'Ngừng tạo câu trả lời' button"
  );
  assert.ok(
    input.dispatchedEvents.some((e) => e instanceof FakeKeyboardEvent && e.key === "Enter"),
    "must fall back to Enter when only Vietnamese stop button exists"
  );

  // Open WebChannel GET #1 and close non-terminally while Vietnamese stop button is visible
  const get1 = new env.window.XMLHttpRequest();
  get1.open("GET", "https://geminiweb-pa.clients6.google.com/v1/processSession?VER=8&RID=rpc&CI=0&TYPE=xmlhttp");
  get1.send(null);
  get1.pushChunk(webChannelFrame(1, "noop"));
  get1.finish(200);
  await env.flushAsync(10);

  // First 3000ms grace check sees visible 'Ngừng tạo câu trả lời' -> emits heartbeat & re-arms
  const hbBefore = env.chunks.filter((c) => c.heartbeat === true).length;
  fakeNow += 3000;
  env.runTimersByMs((ms) => ms === 3000);
  await env.flushAsync(10);

  assert.equal(
    env.chunks.some((c) => c.isDone === true || c.error !== null),
    false,
    "visible Vietnamese stop button must keep WebChannel grace window alive"
  );
  assert.ok(
    env.chunks.filter((c) => c.heartbeat === true).length > hbBefore,
    "extended grace check must emit a heartbeat"
  );

  // Advance past max 12000ms grace window -> terminates cleanly instead of hanging forever
  fakeNow += 12000;
  env.runTimersByMs((ms) => ms === 3000);
  await env.flushAsync(10);
  assert.match(env.chunks.at(-1).error || "", /^EMPTY_STREAM_RESPONSE:/);
});
