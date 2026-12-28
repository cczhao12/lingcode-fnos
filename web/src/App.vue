<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { api, wsUrl } from "./api";
import { copyText, renderMarkdown } from "./markdown";
import SettingsDrawer from "./components/SettingsDrawer.vue";
import ToolCardView from "./components/ToolCard.vue";
import type {
  AgentMessage,
  ApprovalItem,
  ConfigPayload,
  ContentBlock,
  PermissionMode,
  SessionMeta,
  ToolCard,
} from "./types";

const MODE_LABELS: Record<PermissionMode, string> = {
  off: "关闭模式（默认）",
  auto: "自动（仅规则命中审批）",
  smart: "智能（中高危审批）",
  strict: "严格（每次工具调用都审批）",
};

// ---------- core state ----------
const me = ref<any>(null);
const configPayload = ref<ConfigPayload | null>(null);
const settingsOpen = ref(false);
const sessions = ref<SessionMeta[]>([]);
const currentSessionId = ref("");
const currentMeta = ref<SessionMeta | null>(null);
const messages = ref<AgentMessage[]>([]);
const toolCards = reactive<Record<string, ToolCard>>({});
const approvals = ref<ApprovalItem[]>([]);
const running = ref(false);
const busy = ref(false);
const permissionMode = ref<PermissionMode>("off");
const connected = ref(false);
const connState = ref<"connecting" | "connected" | "reconnecting" | "offline">("connecting");
const input = ref("");
const steer = ref(false);
const toasts = ref<{ id: number; text: string; type: "info" | "error" | "ok" }[]>([]);
const nowMs = ref(Date.now());
const runningSince = ref(0);
const lastHeartbeat = ref(0);
const atBottom = ref(true);
const scrollEl = ref<HTMLElement | null>(null);
const inputEl = ref<HTMLTextAreaElement | null>(null);

let ws: WebSocket | null = null;
let reconnectTimer: number | null = null;
let reconnectAttempt = 0;
let keySeq = 0;
let streamingKey: number | null = null;
let toastSeq = 0;
let clockTimer: number | null = null;
let closingIntentionally = false;

const currentModel = computed(() => configPayload.value?.config.model || "未配置模型");
const pendingApprovals = computed(() => approvals.value.filter((a) => a.status === "pending"));
const isActive = computed(() => running.value || busy.value);
const connLabel = computed(() => {
  if (connState.value === "connected") return "已连接";
  if (connState.value === "connecting") return "连接中";
  if (connState.value === "reconnecting") return "重连中";
  return "未连接";
});

const renderedToolIds = computed(() => {
  const ids = new Set<string>();
  for (const m of messages.value) {
    if (m.role !== "assistant" || !Array.isArray(m.content)) continue;
    for (const b of m.content) {
      if (b && b.type === "toolCall" && b.id) ids.add(String(b.id));
    }
  }
  return ids;
});

const floatingCards = computed<ToolCard[]>(() =>
  Object.values(toolCards).filter((c) => c.toolCallId && !renderedToolIds.value.has(c.toolCallId))
);

const activeElapsed = computed(() => {
  if (!isActive.value || !runningSince.value) return "";
  const s = Math.max(0, Math.floor((nowMs.value - runningSince.value) / 1000));
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m${s % 60}s`;
});

// ---------- toasts ----------
function toast(text: string, type: "info" | "error" | "ok" = "info") {
  const id = ++toastSeq;
  toasts.value.push({ id, text, type });
  window.setTimeout(() => {
    toasts.value = toasts.value.filter((t) => t.id !== id);
  }, type === "error" ? 6000 : 3500);
}

// ---------- helpers ----------
function normalizeContent(content: any): ContentBlock[] {
  if (typeof content === "string") return content ? [{ type: "text", text: content }] : [];
  if (Array.isArray(content)) return content as ContentBlock[];
  return [];
}

function normalizeMessages(list: any[]): AgentMessage[] {
  const out: AgentMessage[] = [];
  for (const raw of list || []) {
    if (!raw || typeof raw !== "object") continue;
    out.push({
      ...raw,
      content: normalizeContent(raw.content),
      _localKey: ++keySeq,
      _streaming: false,
    } as AgentMessage);
  }
  return out;
}

function extractText(obj: any): string {
  if (obj === null || obj === undefined) return "";
  if (typeof obj === "string") return obj;
  if (Array.isArray(obj)) {
    return obj
      .map((x) => (x && typeof x === "object" ? extractText(x) : String(x)))
      .filter((s) => s !== "")
      .join("\n");
  }
  if (typeof obj === "object") {
    if (Array.isArray(obj.content)) {
      const parts = obj.content
        .map((c: any) => {
          if (c && typeof c === "object") {
            if (typeof c.text === "string") return c.text;
            if (typeof c.thinking === "string") return c.thinking;
            return JSON.stringify(c);
          }
          return String(c);
        })
        .filter((s: string) => s !== "");
      if (parts.length) return parts.join("\n");
    }
    if (typeof obj.text === "string") return obj.text;
    if (typeof obj.content === "string") return obj.content;
    try {
      return JSON.stringify(obj, null, 2);
    } catch {
      return String(obj);
    }
  }
  return String(obj);
}

function argsToText(args: any): string {
  if (!args) return "";
  if (typeof args === "string") return args;
  if (typeof args.command === "string") return args.command;
  if (typeof args.path === "string") return args.path;
  try {
    return JSON.stringify(args, null, 2);
  } catch {
    return String(args);
  }
}

function clearToolCards() {
  for (const k of Object.keys(toolCards)) delete toolCards[k];
}

function rebuildToolCardsFromMessages() {
  clearToolCards();
  let lastAssistantTs = 0;
  for (const m of messages.value) {
    if (m.role === "assistant") {
      if (typeof m.timestamp === "number") lastAssistantTs = m.timestamp;
      if (Array.isArray(m.content)) {
        for (const b of m.content) {
          if (b && b.type === "toolCall" && b.id) {
            const id = String(b.id);
            toolCards[id] = {
              toolCallId: id,
              toolName: String(b.name || "工具"),
              args: b.arguments || {},
              argsText: argsToText(b.arguments),
              partial: "",
              output: "",
              status: "running",
              isError: false,
              startedAt: lastAssistantTs || Date.now(),
            };
          }
        }
      }
    } else if (m.role === "toolResult") {
      const id = String(m.toolCallId || "");
      if (!id) continue;
      let card = toolCards[id];
      if (!card) {
        card = {
          toolCallId: id,
          toolName: String(m.toolName || "工具"),
          args: {},
          argsText: "",
          partial: "",
          output: "",
          status: "running",
          isError: false,
          startedAt: 0,
        };
        toolCards[id] = card;
      }
      card.output = extractText({ content: m.content });
      card.status = m.isError ? "error" : "done";
      card.isError = !!m.isError;
      if (typeof m.durationMs === "number") card.durationMs = m.durationMs;
    }
  }
}

function maybeScroll(force = false) {
  if (!force && !atBottom.value) return;
  nextTick(() => {
    const el = scrollEl.value;
    if (el) el.scrollTop = el.scrollHeight;
  });
}

function onScroll() {
  const el = scrollEl.value;
  if (!el) return;
  atBottom.value = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
}

function formatClock(ts?: number): string {
  if (!ts) return "";
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function cardFor(id: string): ToolCard {
  if (toolCards[id]) return toolCards[id];
  return {
    toolCallId: id,
    toolName: "工具",
    args: {},
    argsText: "",
    partial: "",
    output: "",
    status: "done",
    isError: false,
    startedAt: 0,
  };
}

// ---------- data loading ----------
async function loadConfig() {
  try {
    configPayload.value = await api<ConfigPayload>("/api/config");
  } catch (e: any) {
    toast("读取配置失败：" + (e?.message || e), "error");
  }
}

async function loadSessions() {
  const res = await api<{ sessions: SessionMeta[] }>("/api/sessions");
  sessions.value = res.sessions || [];
}

async function loadAll() {
  try {
    me.value = await api("/api/me");
  } catch (e: any) {
    toast(e?.message || "无法连接后端", "error");
  }
  await loadConfig();
  try {
    await loadSessions();
  } catch (e: any) {
    toast("读取会话列表失败：" + (e?.message || e), "error");
  }
  if (sessions.value.length === 0) {
    try {
      const res = await api<{ session: SessionMeta }>("/api/sessions", { method: "POST", body: {} });
      sessions.value = [res.session];
    } catch (e: any) {
      toast("创建会话失败：" + (e?.message || e), "error");
      return;
    }
  }
  const saved = sessionStorage.getItem("ling_active_session") || localStorage.getItem("ling_active_session");
  const pick = sessions.value.find((s) => s.id === saved) || sessions.value[0];
  if (pick) switchSession(pick.id);
}

// ---------- session management ----------
function resetViewState() {
  messages.value = [];
  approvals.value = [];
  running.value = false;
  busy.value = false;
  runningSince.value = 0;
  streamingKey = null;
  steer.value = false;
  clearToolCards();
}

function closeWs() {
  if (reconnectTimer !== null) {
    window.clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  closingIntentionally = true;
  if (ws) {
    try {
      ws.close();
    } catch {
      /* ignore */
    }
    ws = null;
  }
  closingIntentionally = false;
}

function switchSession(id: string) {
  if (!id) return;
  closeWs();
  resetViewState();
  currentSessionId.value = id;
  localStorage.setItem("ling_active_session", id);
  sessionStorage.setItem("ling_active_session", id);
  currentMeta.value = sessions.value.find((s) => s.id === id) || null;
  reconnectAttempt = 0;
  connState.value = "connecting";
  connectWs();
}

function connectWs() {
  if (!currentSessionId.value) return;
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  connState.value = reconnectAttempt === 0 ? "connecting" : "reconnecting";
  let sock: WebSocket;
  try {
    sock = new WebSocket(wsUrl(currentSessionId.value));
  } catch (e) {
    scheduleReconnect();
    return;
  }
  ws = sock;
  sock.onopen = () => {
    if (ws !== sock) return;
    connected.value = true;
    connState.value = "connected";
    reconnectAttempt = 0;
    lastHeartbeat.value = Date.now();
  };
  sock.onmessage = (ev) => {
    if (ws !== sock) return;
    lastHeartbeat.value = Date.now();
    let v: any;
    try {
      v = JSON.parse(ev.data);
    } catch {
      return;
    }
    handleEnvelope(v);
  };
  sock.onclose = () => {
    if (ws !== sock) return;
    connected.value = false;
    ws = null;
    if (!closingIntentionally && currentSessionId.value) {
      scheduleReconnect();
    }
  };
  sock.onerror = () => {
    // onclose will handle reconnection.
  };
}

function scheduleReconnect() {
  if (reconnectTimer !== null) return;
  connState.value = "reconnecting";
  const delay = Math.min(15000, 800 * Math.pow(1.8, reconnectAttempt));
  reconnectAttempt += 1;
  reconnectTimer = window.setTimeout(() => {
    reconnectTimer = null;
    connectWs();
  }, delay);
}

async function createNewSession() {
  try {
    const res = await api<{ session: SessionMeta }>("/api/sessions", { method: "POST", body: {} });
    await loadSessions();
    switchSession(res.session.id);
    toast("已新建会话", "ok");
  } catch (e: any) {
    toast("新建会话失败：" + (e?.message || e), "error");
  }
}

async function deleteCurrentSession() {
  if (!currentSessionId.value) return;
  if (!confirm("确定删除当前会话及其历史记录？此操作不可恢复。")) return;
  try {
    await api(`/api/sessions/${encodeURIComponent(currentSessionId.value)}`, { method: "DELETE" });
    closeWs();
    resetViewState();
    const old = currentSessionId.value;
    await loadSessions();
    if (sessions.value.length === 0) {
      const res = await api<{ session: SessionMeta }>("/api/sessions", { method: "POST", body: {} });
      sessions.value = [res.session];
    }
    const next = sessions.value.find((s) => s.id !== old) || sessions.value[0];
    switchSession(next.id);
    toast("会话已删除", "ok");
  } catch (e: any) {
    toast("删除失败：" + (e?.message || e), "error");
  }
}

// ---------- WS message handling ----------
function handleEnvelope(v: any) {
  switch (v.type) {
    case "hello": {
      if (v.session) {
        currentMeta.value = v.session;
        upsertSessionMeta(v.session);
      }
      if (v.permission_mode) permissionMode.value = v.permission_mode;
      break;
    }
    case "snapshot": {
      messages.value = normalizeMessages(v.messages || []);
      streamingKey = null;
      rebuildToolCardsFromMessages();
      running.value = !!v.running;
      busy.value = !!v.busy;
      if (isActive.value && !runningSince.value) runningSince.value = Date.now();
      if (!isActive.value) runningSince.value = 0;
      approvals.value = ((v.pending_approvals || []) as ApprovalItem[]).map((a) => ({
        ...a,
        status: "pending" as const,
      }));
      if (v.permission_mode) permissionMode.value = v.permission_mode;
      if (v.meta) {
        currentMeta.value = v.meta;
        upsertSessionMeta(v.meta);
      }
      maybeScroll(true);
      break;
    }
    case "rpc":
      if (v.event) handleRpcEvent(v.event);
      break;
    case "approval_request": {
      const item = v as ApprovalItem;
      if (!approvals.value.some((a) => a.id === item.id)) {
        approvals.value.push({ ...item, status: "pending" });
      }
      toast("有新的操作等待审批", "info");
      break;
    }
    case "approval_resolved": {
      const target = approvals.value.find((a) => a.id === v.id || a.id === v.request_id);
      if (target) {
        target.resolution = v.resolution;
        target.status =
          v.resolution === "allowed"
            ? "allowed"
            : v.resolution === "rejected"
              ? "rejected"
              : v.resolution === "timeout"
                ? "timeout"
                : "cancelled";
      }
      break;
    }
    case "permission_mode": {
      permissionMode.value = v.mode;
      toast("权限模式已切换：" + (MODE_LABELS[v.mode as PermissionMode] || v.mode), "info");
      break;
    }
    case "session_meta": {
      if (v.meta) {
        currentMeta.value = v.meta;
        upsertSessionMeta(v.meta);
      }
      break;
    }
    case "heartbeat": {
      if (typeof v.running === "boolean") running.value = v.running;
      if (typeof v.busy === "boolean") busy.value = v.busy;
      if (!isActive.value) runningSince.value = 0;
      break;
    }
    case "process_exit": {
      busy.value = false;
      running.value = false;
      runningSince.value = 0;
      streamingKey = null;
      for (const m of messages.value) m._streaming = false;
      break;
    }
    case "ui_notify": {
      toast(String(v.message || ""), v.notifyType === "error" ? "error" : "info");
      break;
    }
    case "error": {
      toast(String(v.message || "发生错误"), "error");
      break;
    }
    default:
      break;
  }
}

function upsertSessionMeta(meta: SessionMeta) {
  const idx = sessions.value.findIndex((s) => s.id === meta.id);
  if (idx >= 0) {
    sessions.value[idx] = { ...sessions.value[idx], ...meta };
  } else {
    sessions.value.unshift(meta);
  }
  sessions.value.sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));
}

function setActive(active: boolean) {
  const was = isActive.value;
  running.value = active;
  if (active && !was && !runningSince.value) runningSince.value = Date.now();
  if (!active) {
    busy.value = false;
    runningSince.value = 0;
  }
}

function handleRpcEvent(ev: any) {
  const t = ev?.type;
  switch (t) {
    case "agent_start": {
      setActive(true);
      break;
    }
    case "agent_settled": {
      finalizeStreaming();
      setActive(false);
      maybeScroll();
      break;
    }
    case "message_start": {
      const m = ev.message;
      if (m && m.role === "assistant") {
        streamingKey = ++keySeq;
        messages.value.push({
          role: "assistant",
          content: [],
          timestamp: m.timestamp || Date.now(),
          _streaming: true,
          _localKey: streamingKey,
        });
        maybeScroll();
      }
      break;
    }
    case "message_update": {
      const a = ev.assistantMessageEvent;
      if (!a) break;
      const msg = streamingKey !== null ? messages.value.find((m) => m._localKey === streamingKey) : null;
      if (!msg) break;
      const arr = msg.content as ContentBlock[];
      const ci = typeof a.contentIndex === "number" ? a.contentIndex : 0;
      while (arr.length <= ci) arr.push({ type: "text", text: "" });
      const block = arr[ci];
      switch (a.type) {
        case "text_start":
          arr[ci] = { type: "text", text: block.type === "text" ? block.text || "" : "" };
          break;
        case "text_delta":
          arr[ci] = { type: "text", text: (block.type === "text" ? block.text || "" : "") + (a.delta || "") };
          maybeScroll();
          break;
        case "text_end":
          arr[ci] = { type: "text", text: typeof a.content === "string" ? a.content : block.text || "" };
          break;
        case "thinking_start":
          arr[ci] = { type: "thinking", thinking: "" };
          break;
        case "thinking_delta":
          arr[ci] = {
            type: "thinking",
            thinking: (block.type === "thinking" ? block.thinking || "" : "") + (a.delta || ""),
          };
          break;
        case "thinking_end":
          arr[ci] = {
            type: "thinking",
            thinking: typeof a.content === "string" ? a.content : block.thinking || "",
          };
          break;
        default:
          break;
      }
      maybeScroll();
      break;
    }
    case "message_end": {
      const m = ev.message;
      if (!m) break;
      if (m.role === "assistant") {
        const content = normalizeContent(m.content);
        if (streamingKey !== null) {
          const msg = messages.value.find((x) => x._localKey === streamingKey);
          if (msg) {
            msg.content = content;
            msg.stopReason = m.stopReason;
            msg.errorMessage = m.errorMessage;
            msg._streaming = false;
            streamingKey = null;
          } else {
            messages.value.push({ role: "assistant", content, timestamp: m.timestamp, stopReason: m.stopReason, errorMessage: m.errorMessage, _localKey: ++keySeq });
            streamingKey = null;
          }
        } else if (content.length > 0 || m.errorMessage) {
          messages.value.push({
            role: "assistant",
            content,
            timestamp: m.timestamp,
            stopReason: m.stopReason,
            errorMessage: m.errorMessage,
            _localKey: ++keySeq,
          });
        }
        maybeScroll();
      } else if (m.role === "user") {
        messages.value.push({
          role: "user",
          content: normalizeContent(m.content),
          timestamp: m.timestamp,
          _localKey: ++keySeq,
        });
        maybeScroll();
      }
      break;
    }
    case "tool_execution_start": {
      const id = String(ev.toolCallId || "");
      if (!id) break;
      const args = ev.args || {};
      toolCards[id] = {
        toolCallId: id,
        toolName: String(ev.toolName || "工具"),
        args,
        argsText: argsToText(args),
        partial: "",
        output: "",
        status: "running",
        isError: false,
        startedAt: Date.now(),
      };
      maybeScroll();
      break;
    }
    case "tool_execution_update": {
      const id = String(ev.toolCallId || "");
      if (!id) break;
      const card = toolCards[id];
      if (card) card.partial = extractText(ev.partialResult);
      break;
    }
    case "tool_execution_end": {
      const id = String(ev.toolCallId || "");
      if (!id) break;
      let card = toolCards[id];
      const now = Date.now();
      if (!card) {
        const args = ev.args || {};
        card = toolCards[id] = {
          toolCallId: id,
          toolName: String(ev.toolName || "工具"),
          args,
          argsText: argsToText(args),
          partial: "",
          output: "",
          status: "running",
          isError: false,
          startedAt: now,
        };
      }
      card.output = extractText(ev.result);
      card.isError = !!ev.isError;
      card.status = ev.isError ? "error" : "done";
      card.endedAt = now;
      card.durationMs = card.startedAt ? now - card.startedAt : undefined;
      maybeScroll();
      break;
    }
    case "extension_error": {
      toast("扩展错误：" + JSON.stringify(ev).slice(0, 300), "error");
      break;
    }
    case "auto_retry_start": {
      toast(`模型请求失败，正在自动重试（第 ${ev.attempt ?? "?"} 次）…`, "info");
      break;
    }
    case "compaction_start": {
      toast("正在压缩上下文…", "info");
      break;
    }
    default:
      break;
  }
}

function finalizeStreaming() {
  if (streamingKey !== null) {
    const msg = messages.value.find((x) => x._localKey === streamingKey);
    if (msg) msg._streaming = false;
    streamingKey = null;
  }
}

// ---------- user actions ----------
function sendPrompt() {
  const text = input.value;
  if (!text.trim()) return;
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    toast("连接已断开，正在重连，请稍后再试", "error");
    return;
  }
  const payload: any = { type: "prompt", message: text };
  if (isActive.value && steer.value) payload.behavior = "steer";
  try {
    ws.send(JSON.stringify(payload));
  } catch (e: any) {
    toast("发送失败：" + (e?.message || e), "error");
    return;
  }
  input.value = "";
  atBottom.value = true;
  nextTick(() => {
    if (inputEl.value) {
      inputEl.value.style.height = "auto";
    }
    maybeScroll(true);
  });
}

function onInputKeydown(e: KeyboardEvent) {
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    sendPrompt();
  }
}

function autoGrow() {
  const el = inputEl.value;
  if (!el) return;
  el.style.height = "auto";
  el.style.height = Math.min(200, el.scrollHeight) + "px";
}

function stopTurn() {
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    toast("连接已断开", "error");
    return;
  }
  ws.send(JSON.stringify({ type: "abort" }));
  toast("已请求停止当前回合", "info");
}

async function changeMode(e: Event) {
  const mode = (e.target as HTMLSelectElement).value as PermissionMode;
  try {
    const res = await api<{ mode: PermissionMode }>("/api/permission-mode", {
      method: "PUT",
      body: { mode },
    });
    permissionMode.value = res.mode;
    toast("权限模式已切换：" + (MODE_LABELS[res.mode] || res.mode), "ok");
  } catch (err: any) {
    toast("切换模式失败：" + (err?.message || err), "error");
    if (configPayload.value) permissionMode.value = configPayload.value.permission_mode;
  }
}

function respondApproval(a: ApprovalItem, allow: boolean, whitelist = false) {
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    toast("连接已断开，无法提交审批", "error");
    return;
  }
  ws.send(
    JSON.stringify({
      type: "approval_response",
      request_id: a.id,
      allow,
      whitelist: allow && whitelist,
    })
  );
}

function dismissApproval(id: string) {
  approvals.value = approvals.value.filter((a) => a.id !== id);
}

function remainingMs(a: ApprovalItem): number {
  return Math.max(0, (a.deadline || 0) - nowMs.value);
}

function remainingText(a: ApprovalItem): string {
  return Math.ceil(remainingMs(a) / 1000) + "s";
}

function approvalPercent(a: ApprovalItem): number {
  if (!a.timeout_ms) return 0;
  return Math.max(0, Math.min(100, (remainingMs(a) / a.timeout_ms) * 100));
}

function approvalStatusText(a: ApprovalItem): string {
  switch (a.status) {
    case "allowed":
      return "已允许";
    case "rejected":
      return "已拒绝";
    case "timeout":
      return "已超时（自动拒绝）";
    case "cancelled":
      return a.resolution === "mode-off"
        ? "已切回关闭模式，审批自动取消"
        : a.resolution === "no-client"
          ? "无在线页面，审批自动取消"
          : "已取消";
    default:
      return remainingMs(a) <= 0 ? "等待后端超时确认…" : remainingText(a);
  }
}

function openSettings() {
  settingsOpen.value = true;
  loadConfig();
}

async function onSettingsSaved(p: ConfigPayload) {
  configPayload.value = p;
  permissionMode.value = p.permission_mode;
}

async function onCopyClick(e: MouseEvent) {
  const target = (e.target as HTMLElement | null)?.closest(".copy-btn") as HTMLElement | null;
  if (!target) return;
  const code = target.dataset.code || "";
  let text = "";
  try {
    text = decodeURIComponent(code);
  } catch {
    text = code;
  }
  const ok = await copyText(text);
  const old = target.textContent;
  target.textContent = ok ? "已复制" : "复制失败";
  window.setTimeout(() => {
    target.textContent = old || "复制";
  }, 1500);
}

// ---------- lifecycle ----------
onMounted(() => {
  document.addEventListener("click", onCopyClick);
  clockTimer = window.setInterval(() => {
    nowMs.value = Date.now();
  }, 250);
  loadAll();
});

onBeforeUnmount(() => {
  document.removeEventListener("click", onCopyClick);
  if (clockTimer !== null) window.clearInterval(clockTimer);
  closeWs();
});
</script>

<template>
  <div class="app-shell">
    <!-- top bar -->
    <header class="topbar">
      <div class="topbar-row">
        <div class="brand">
          <span class="brand-logo">L</span>
          <span class="brand-name">LingCode</span>
        </div>
        <div class="session-controls">
          <select
            class="session-select"
            :value="currentSessionId"
            title="切换会话"
            @change="switchSession(($event.target as HTMLSelectElement).value)"
          >
            <option v-for="s in sessions" :key="s.id" :value="s.id">
              {{ s.title || "新会话" }}
            </option>
          </select>
          <button class="icon-btn" title="新建会话" @click="createNewSession">＋</button>
          <button class="icon-btn danger" title="删除当前会话" @click="deleteCurrentSession">🗑</button>
        </div>
        <div class="topbar-right">
          <select class="mode-select" :value="permissionMode" title="权限模式" @change="changeMode">
            <option value="off">{{ MODE_LABELS.off }}</option>
            <option value="auto">{{ MODE_LABELS.auto }}</option>
            <option value="smart">{{ MODE_LABELS.smart }}</option>
            <option value="strict">{{ MODE_LABELS.strict }}</option>
          </select>
          <button class="icon-btn" title="设置" @click="openSettings">⚙</button>
        </div>
      </div>
      <div class="topbar-row sub">
        <span class="model-badge" :title="configPayload?.config.base_url">{{ currentModel }}</span>
        <span class="conn" :class="connState"><i class="dot"></i>{{ connLabel }}</span>
        <span v-if="!configPayload?.has_api_key" class="warn-badge" @click="openSettings">未配置 API Key</span>
        <span class="spacer"></span>
        <span v-if="isActive && activeElapsed" class="run-timer">运行中 {{ activeElapsed }}</span>
        <button v-if="isActive" class="btn danger small" @click="stopTurn">■ 停止</button>
      </div>
    </header>

    <!-- approval cards -->
    <div v-if="approvals.length" class="approvals">
      <div
        v-for="a in approvals"
        :key="a.id"
        class="approval-card"
        :class="[a.status, { expired: a.status === 'pending' && remainingMs(a) <= 0 }]"
      >
        <div class="approval-head">
          <span class="approval-title">操作审批</span>
          <span class="approval-timer" v-if="a.status === 'pending'">{{ approvalStatusText(a) }}</span>
          <span class="approval-timer done" v-else>{{ approvalStatusText(a) }}</span>
          <button v-if="a.status !== 'pending'" class="icon-btn small" title="关闭" @click="dismissApproval(a.id)">✕</button>
        </div>
        <div class="approval-rules">
          <span class="rule-chip" v-for="r in a.rules" :key="r.id">{{ r.name }} <code>{{ r.id }}</code></span>
        </div>
        <div class="approval-tool">工具：<code>{{ a.tool || "未知" }}</code></div>
        <pre class="approval-target">{{ a.target }}</pre>
        <div v-if="a.status === 'pending'" class="approval-bar">
          <div class="approval-bar-inner" :style="{ width: approvalPercent(a) + '%' }"></div>
        </div>
        <div v-if="a.status === 'pending'" class="approval-actions">
          <button class="btn primary" :disabled="!connected" @click="respondApproval(a, true, false)">允许一次</button>
          <button class="btn danger" :disabled="!connected" @click="respondApproval(a, false, false)">拒绝</button>
          <button class="btn" :disabled="!connected" @click="respondApproval(a, true, true)">允许并加入白名单</button>
        </div>
      </div>
    </div>

    <!-- message stream -->
    <main ref="scrollEl" class="messages" @scroll="onScroll">
      <div v-if="messages.length === 0 && floatingCards.length === 0" class="empty-state">
        <div class="empty-icon">⌨</div>
        <h2>LingCode 编程助手</h2>
        <p>直接在对话框里描述任务。Ling 会以 root 身份在你的 NAS 工作目录中读写文件、执行命令。</p>
        <p class="empty-sub">
          当前权限：<strong>{{ MODE_LABELS[permissionMode] }}</strong> · 工作目录：
          <code>{{ configPayload?.config.workspace_root || "-" }}</code>
        </p>
      </div>

      <template v-for="m in messages" :key="m._localKey">
        <!-- user bubble -->
        <div v-if="m.role === 'user'" class="msg user">
          <div class="bubble user-bubble">
            <template v-for="(b, bi) in (Array.isArray(m.content) ? m.content : [])" :key="bi">
              <div v-if="b.type === 'text' && b.text" class="plain-text">{{ b.text }}</div>
            </template>
          </div>
          <div class="msg-time">{{ formatClock(m.timestamp) }}</div>
        </div>

        <!-- assistant bubble -->
        <div v-else-if="m.role === 'assistant'" class="msg assistant">
          <div class="bubble assistant-bubble">
            <template v-for="(b, bi) in (Array.isArray(m.content) ? m.content : [])" :key="bi">
              <details v-if="b.type === 'thinking' && b.thinking" class="thinking">
                <summary>思考过程</summary>
                <div class="thinking-body">{{ b.thinking }}</div>
              </details>
              <div v-else-if="b.type === 'text' && b.text" class="md" v-html="renderMarkdown(b.text)"></div>
              <ToolCardView
                v-else-if="b.type === 'toolCall' && b.id"
                :card="cardFor(String(b.id))"
              />
            </template>
            <div v-if="m._streaming && (!Array.isArray(m.content) || m.content.length === 0)" class="typing">
              <span></span><span></span><span></span>
            </div>
            <div v-else-if="m._streaming" class="stream-cursor">▍</div>
            <div v-if="m.errorMessage" class="err-line">⚠ {{ m.errorMessage }}</div>
          </div>
          <div class="msg-time">{{ formatClock(m.timestamp) }}</div>
        </div>
      </template>

      <!-- live tool cards not yet attached to an assistant message -->
      <div v-if="floatingCards.length" class="floating-tools">
        <ToolCardView v-for="c in floatingCards" :key="c.toolCallId" :card="c" />
      </div>

      <div v-if="isActive" class="running-hint">
        <span class="spinner"></span>
        Ling 正在处理…<span v-if="activeElapsed"> {{ activeElapsed }}</span>
        <span class="hint-sub">（关闭页面不会中断任务，重新打开会自动恢复）</span>
      </div>
    </main>

    <!-- input box -->
    <footer class="composer">
      <div class="composer-box">
        <textarea
          ref="inputEl"
          v-model="input"
          rows="1"
          :placeholder="isActive ? '正在运行：消息会排队（followUp），或勾选下方插话立即插入…' : '输入任务，Enter 发送，Shift+Enter 换行'"
          @input="autoGrow"
          @keydown="onInputKeydown"
        ></textarea>
        <div class="composer-actions">
          <label v-if="isActive" class="steer-check" title="在当前工具回合结束后、下一次模型调用前插入消息">
            <input type="checkbox" v-model="steer" />
            插话（steer）
          </label>
          <span v-else class="composer-tip">Ling 以 root 运行于宿主机</span>
          <button class="btn primary send-btn" :disabled="!connected || !input.trim()" @click="sendPrompt">发送</button>
        </div>
      </div>
    </footer>

    <!-- toasts -->
    <div class="toasts">
      <div v-for="t in toasts" :key="t.id" class="toast" :class="t.type">{{ t.text }}</div>
    </div>

    <!-- settings drawer -->
    <SettingsDrawer
      v-if="settingsOpen && configPayload"
      :payload="configPayload"
      @close="settingsOpen = false"
      @saved="onSettingsSaved"
    />
  </div>
</template>
