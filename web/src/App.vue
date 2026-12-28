<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { api, BASE_PATH, wsUrl } from "./api";
import { copyText, renderMarkdown } from "./markdown";
import Icon from "./components/Icon.vue";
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

const MODE_SHORT: Record<PermissionMode, string> = {
  off: "关闭模式",
  auto: "自动",
  smart: "智能",
  strict: "严格",
};

const MODE_ICON: Record<PermissionMode, string> = {
  off: "shield-off",
  auto: "zap",
  smart: "sparkles",
  strict: "lock",
};

const SUGGESTIONS = [
  {
    icon: "terminal",
    title: "查看当前环境",
    desc: "执行 uname -a && df -h，简要汇报 NAS 基本环境",
    text: "请执行 uname -a && df -h，然后用中文简要汇报当前 NAS 的系统与磁盘情况。",
  },
  {
    icon: "folder",
    title: "浏览工作目录",
    desc: "看看当前工作目录里有什么，并说明各自用途",
    text: "请查看当前工作目录里有哪些文件，并简要说明每个文件的用途。",
  },
  {
    icon: "file-text",
    title: "读写文件示例",
    desc: "新建 hello.txt 写入当前时间，再读出来确认",
    text: "请在当前工作目录新建 hello.txt，写入当前日期时间，然后读出来确认内容。",
  },
];

interface PendingImage {
  id: number;
  name: string;
  mimeType: string;
  data: string;
  previewUrl: string;
  size: number;
}

const MAX_PENDING_IMAGES = 4;
/** Raw input guard: larger files are rejected before decoding. */
const MAX_IMAGE_INPUT_BYTES = 30 * 1024 * 1024;
/** Backend rejects base64 data longer than 7,000,000 chars; keep a safety margin. */
const MAX_IMAGE_BASE64_LEN = 6_600_000;
/** Max edge (px) when re-encoding oversized or non-standard images. */
const MAX_IMAGE_EDGE = 2560;
const ALLOWED_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);
const IMAGE_EXT_RE = /\.(png|jpe?g|webp|gif|bmp|avif|svg|ico|tiff?)$/i;

function normalizeImageMime(raw: string): string {
  const t = (raw || "").toLowerCase().trim();
  if (t === "image/jpg" || t === "image/pjpeg") return "image/jpeg";
  return t;
}

function imageExt(mime: string): string {
  if (mime === "image/jpeg") return "jpg";
  if (mime === "image/webp") return "webp";
  if (mime === "image/gif") return "gif";
  if (mime === "image/bmp") return "png";
  return "png";
}

interface PendingFile {
  key: number;
  file: File;
  name: string;
  size: number;
  mime: string;
  category: string;
  previewable: boolean;
  status: "uploading" | "ready" | "error";
  progress: number;
  error?: string;
  serverId?: string;
  removed?: boolean;
  xhr?: XMLHttpRequest;
}

interface MessageAttachment {
  id: string;
  name: string;
  mime: string;
  size: number;
  category: string;
  preview: boolean;
}

const MAX_PENDING_FILES = 8;
const MAX_ATTACHMENT_BYTES = 50 * 1024 * 1024;
const BLOCKED_EXT_RE = /\.(exe|dll|msi|msp|com|scr|cpl|sys|drv|lnk|reg|vbs|vbe|wsf|wsh|hta|so|dylib)$/i;
const CATEGORY_LABELS: Record<string, string> = {
  document: "文档",
  spreadsheet: "表格",
  presentation: "演示文稿",
  text: "文本",
  code: "代码",
  audio: "音频",
  video: "视频",
  archive: "压缩包",
  image: "图片",
  other: "文件",
};
const CATEGORY_ICONS: Record<string, string> = {
  document: "file-text",
  spreadsheet: "table",
  presentation: "presentation",
  text: "file-text",
  code: "code",
  audio: "music",
  video: "video",
  archive: "archive",
  image: "image",
  other: "file",
};
const EXT_CATEGORY: Record<string, string> = (() => {
  const m: Record<string, string> = {};
  const put = (cat: string, exts: string) => exts.split(" ").forEach((e) => (m[e] = cat));
  put("document", "pdf doc docx odt rtf epub mobi");
  put("spreadsheet", "xls xlsx ods csv tsv");
  put("presentation", "ppt pptx odp");
  put("text", "txt log ini cfg conf env srt vtt lrc nfo md markdown rst");
  put(
    "code",
    "json jsonl ndjson geojson xml plist xaml yaml yml toml html htm xhtml css scss sass less js mjs cjs jsx ts tsx mts cts vue svelte py pyi pyw ipynb rb erb php java kt kts scala groovy gradle go rs c h cc cpp cxx hpp hh cs swift m mm sh bash zsh fish ps1 bat cmd sql graphql gql proto lua r dart ex exs erl hrl clj cljs hs ml mli fs fsx pl pm vb asm s sol zig nim v sv vhd vhdl patch diff mk cmake tex bib makefile dockerfile"
  );
  put("audio", "mp3 wav flac aac ogg oga m4a opus wma mid midi amr aiff aif");
  put("video", "mp4 m4v mov webm mkv avi flv wmv mpg mpeg 3gp ogv rmvb");
  put("archive", "zip tar gz tgz bz2 tbz2 xz txz 7z rar zst lz4");
  put("image", "png jpg jpeg webp gif bmp svg avif ico tif tiff heic heif psd");
  return m;
})();

function fileExtLower(name: string): string {
  const m = /\.([A-Za-z0-9]+)$/.exec(name || "");
  return m ? m[1].toLowerCase() : "";
}

function guessCategory(name: string, mime: string): string {
  const lower = (name || "").toLowerCase();
  if (
    ["makefile", "dockerfile", "cmakelists.txt", ".gitignore", ".dockerignore", ".env", ".editorconfig", ".npmrc"].includes(lower)
  ) {
    return "code";
  }
  const ext = fileExtLower(name);
  if (EXT_CATEGORY[ext]) return EXT_CATEGORY[ext];
  if ((mime || "").toLowerCase().startsWith("image/")) return "image";
  return "other";
}

function categoryLabel(cat: string): string {
  return CATEGORY_LABELS[cat] || "文件";
}

function categoryIcon(cat: string): string {
  return CATEGORY_ICONS[cat] || "file";
}

function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "0 B";
  if (n < 1024) return `${Math.round(n)} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10 * 1024 ? 1 : 0)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(n < 10 * 1024 * 1024 ? 2 : 1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

/** Images that the existing inline vision pipeline can preview/convert (not HEIC/PSD etc.). */
function isImagePipelineFile(file: File): boolean {
  const name = file.name || "";
  if (!name && !file.type) return true;
  if (/\.(heic|heif)$/i.test(name)) return false;
  const mime = normalizeImageMime(file.type);
  if (mime === "image/heic" || mime === "image/heif") return false;
  if (IMAGE_EXT_RE.test(name)) return true;
  return (
    mime.startsWith("image/") &&
    ["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp", "image/avif", "image/svg+xml", "image/x-icon", "image/tiff", "image/vnd.microsoft.icon"].includes(mime)
  );
}

function sniffImageMime(bytes: Uint8Array): string {
  if (bytes.length >= 4 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) return "image/png";
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return "image/jpeg";
  if (bytes.length >= 4 && bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46) return "image/gif";
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 &&
    bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50
  ) return "image/webp";
  if (bytes.length >= 2 && bytes[0] === 0x42 && bytes[1] === 0x4d) return "image/bmp";
  return "";
}

function readAsDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ""));
    reader.onerror = () => reject(new Error("读取图片失败"));
    reader.readAsDataURL(file);
  });
}

function splitDataUrl(dataUrl: string): { mime: string; data: string } {
  const comma = dataUrl.indexOf(",");
  if (comma < 0) return { mime: "", data: "" };
  const m = /^data:([^;,]+)/.exec(dataUrl.slice(0, comma));
  return { mime: normalizeImageMime(m ? m[1] : ""), data: dataUrl.slice(comma + 1) };
}

function decodeImage(dataUrl: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("浏览器无法解码该图片格式，请转换为 PNG / JPEG 后重试"));
    img.src = dataUrl;
  });
}

function encodeCanvas(img: HTMLImageElement, mime: string, quality: number, maxEdge: number): string {
  const w0 = img.naturalWidth || img.width;
  const h0 = img.naturalHeight || img.height;
  if (!w0 || !h0) return "";
  const scale = Math.min(1, maxEdge / Math.max(w0, h0));
  const w = Math.max(1, Math.round(w0 * scale));
  const h = Math.max(1, Math.round(h0 * scale));
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d");
  if (!ctx) return "";
  if (mime === "image/jpeg") {
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, w, h);
  }
  ctx.drawImage(img, 0, 0, w, h);
  return canvas.toDataURL(mime, quality);
}

interface PreparedImage {
  dataUrl: string;
  mimeType: string;
  data: string;
  compressed: boolean;
}

async function prepareImage(file: File): Promise<PreparedImage> {
  const declared = normalizeImageMime(file.type);
  let dataUrl = await readAsDataUrl(file);
  let parts = splitDataUrl(dataUrl);
  if (!parts.data) throw new Error("读取图片失败");
  let mime = declared || (parts.mime.startsWith("image/") ? parts.mime : "");
  if (!mime) {
    const head = new Uint8Array(await file.slice(0, 16).arrayBuffer());
    mime = sniffImageMime(head);
  }
  if (!mime) {
    if (IMAGE_EXT_RE.test(file.name || "")) mime = "image/png";
    else throw new Error("不是图片文件");
  }
  if (!mime.startsWith("image/")) {
    if (!IMAGE_EXT_RE.test(file.name || "")) throw new Error("不是图片文件");
    mime = "image/png";
  }
  // Rebuild the preview URL when the FileReader MIME was empty/generic but bytes are an image.
  if (!parts.mime.startsWith("image/")) {
    dataUrl = `data:${mime};base64,${parts.data}`;
    parts = { mime, data: parts.data };
  }
  // Fast path: already a supported web image within the size budget -> keep original bytes.
  if (ALLOWED_IMAGE_MIMES.has(mime) && parts.data.length <= MAX_IMAGE_BASE64_LEN) {
    return { dataUrl, mimeType: mime, data: parts.data, compressed: false };
  }
  // Otherwise decode in the browser and re-encode (BMP/AVIF/SVG, or > ~5MB PNG/JPEG/WebP).
  const img = await decodeImage(dataUrl);
  const preferPng = mime === "image/png";
  let edge = MAX_IMAGE_EDGE;
  for (let attempt = 0; attempt < 7; attempt++) {
    let outUrl = "";
    let outMime = "image/jpeg";
    if (preferPng && attempt === 0) {
      outUrl = encodeCanvas(img, "image/png", 1, edge);
      outMime = "image/png";
    }
    if (!outUrl || splitDataUrl(outUrl).data.length > MAX_IMAGE_BASE64_LEN) {
      outUrl = encodeCanvas(img, "image/jpeg", Math.max(0.55, 0.92 - attempt * 0.07), edge);
      outMime = "image/jpeg";
    }
    const outParts = splitDataUrl(outUrl);
    if (outParts.data && outParts.data.length <= MAX_IMAGE_BASE64_LEN) {
      return { dataUrl: outUrl, mimeType: outMime, data: outParts.data, compressed: true };
    }
    edge = Math.max(320, Math.round(edge * 0.8));
  }
  throw new Error("图片过大，压缩后仍超过大小限制，请裁剪后再试");
}

// ---------- core state (unchanged data flow) ----------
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
const pendingImages = ref<PendingImage[]>([]);
const pendingFiles = ref<PendingFile[]>([]);
const imageInputEl = ref<HTMLInputElement | null>(null);
const dragging = ref(false);
const previewState = reactive({
  open: false,
  loading: false,
  error: "",
  name: "",
  size: 0,
  content: "",
  truncated: false,
});
const steer = ref(false);
const toasts = ref<{ id: number; text: string; type: "info" | "error" | "ok" }[]>([]);
const nowMs = ref(Date.now());
const runningSince = ref(0);
const lastHeartbeat = ref(0);
const atBottom = ref(true);
const scrollEl = ref<HTMLElement | null>(null);
const inputEl = ref<HTMLTextAreaElement | null>(null);
const sidebarOpen = ref(false);

let ws: WebSocket | null = null;
let reconnectTimer: number | null = null;
let reconnectAttempt = 0;
let keySeq = 0;
let streamingKey: number | null = null;
let toastSeq = 0;
let clockTimer: number | null = null;
let closingIntentionally = false;
let imageSeq = 0;
let fileSeq = 0;
let dragDepth = 0;

const providers = computed(() => configPayload.value?.providers || configPayload.value?.config.providers || []);
const activeProviderId = computed(
  () => configPayload.value?.active_provider_id || configPayload.value?.config.active_provider_id || ""
);
const providersTotalModels = computed(() =>
  providers.value.reduce((n, p) => n + (p.models?.length || 0), 0)
);
const activeProvider = computed(
  () =>
    providers.value.find((p) => p.id === activeProviderId.value) ||
    configPayload.value?.active_provider ||
    null
);
const activeModelId = computed(
  () => configPayload.value?.active_model_id || configPayload.value?.config.active_model_id || ""
);
const activeModel = computed(
  () =>
    configPayload.value?.active_model ||
    providers.value.flatMap((p) => p.models || []).find((m) => m.id === activeModelId.value) ||
    null
);
const currentModel = computed(
  () => activeModel.value?.name || activeModel.value?.model || configPayload.value?.config.model || "未配置模型"
);
const currentProviderName = computed(
  () =>
    activeProvider.value?.name ||
    activeModel.value?.provider_name ||
    configPayload.value?.config.provider_preset ||
    ""
);
const modelMenuOpen = ref(false);
const modelSwitching = ref("");
const hasPendingAttachments = computed(() => pendingImages.value.length > 0 || pendingFiles.value.length > 0);
const canSend = computed(() => connected.value && (!!input.value.trim() || hasPendingAttachments.value));
const sendTitle = computed(() => {
  if (!connected.value) return "连接已断开";
  if (pendingFiles.value.some((f) => f.status === "uploading")) return "附件仍在上传，请稍候";
  if (pendingFiles.value.some((f) => f.status === "error")) return "有附件上传失败，请重试或移除";
  return "发送";
});
const isActive = computed(() => running.value || busy.value);
const showScrollBtn = computed(() => !atBottom.value && messages.value.length > 0);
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

const isEmptyView = computed(() => messages.value.length === 0 && floatingCards.value.length === 0);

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
        card = toolCards[id] = {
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

function scrollToBottom() {
  atBottom.value = true;
  const el = scrollEl.value;
  if (el) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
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

function relativeTime(ts?: number): string {
  if (!ts) return "";
  const diff = Math.max(0, nowMs.value - ts);
  if (diff < 60_000) return "刚刚";
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`;
  if (diff < 7 * 86_400_000) return `${Math.floor(diff / 86_400_000)} 天前`;
  const d = new Date(ts);
  return `${d.getMonth() + 1}/${d.getDate()}`;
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

function applySuggestion(text: string) {
  input.value = text;
  nextTick(() => {
    const el = inputEl.value;
    if (el) {
      el.focus();
      autoGrow();
    }
  });
}

function providerHost(url: string): string {
  try {
    const u = new URL(url);
    const path = u.pathname && u.pathname !== "/" ? u.pathname.replace(/\/+$/, "") : "";
    return `${u.host}${path}`;
  } catch {
    return String(url || "").replace(/^https?:\/\//, "").replace(/\/+$/, "");
  }
}

function formatTokenShort(n: number): string {
  if (!Number.isFinite(n)) return "—";
  if (n >= 1000000) return `${(n / 1000000).toFixed(n % 1000000 ? 1 : 0)}M`;
  if (n >= 1000) return `${(n / 1000).toFixed(n % 1000 ? 1 : 0)}K`;
  return String(n);
}

function clearPendingImages() {
  pendingImages.value = [];
  dragging.value = false;
  dragDepth = 0;
}

function extractClipboardFiles(dt: DataTransfer | null): File[] {
  if (!dt) return [];
  const out: File[] = [];
  const seen = new Set<string>();
  const push = (f: File | null) => {
    if (!f) return;
    const key = `${f.name}|${f.size}|${f.lastModified}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push(f);
  };
  for (const item of Array.from(dt.items || [])) {
    if (item.kind === "file") push(item.getAsFile());
  }
  for (const f of Array.from(dt.files || [])) push(f);
  return out;
}

function isLikelyImage(file: File): boolean {
  return isImagePipelineFile(file);
}

async function addImageFiles(files: File[]) {
  for (const file of files) {
    if (!file) continue;
    if (pendingImages.value.length >= MAX_PENDING_IMAGES) {
      toast(`一次最多附加 ${MAX_PENDING_IMAGES} 张图片`, "error");
      break;
    }
    const name = file.name || "粘贴图片";
    if (!isLikelyImage(file)) {
      toast(`只能添加图片文件：${name}`, "error");
      continue;
    }
    if (file.size > MAX_IMAGE_INPUT_BYTES) {
      toast(`图片「${name}」超过 ${Math.round(MAX_IMAGE_INPUT_BYTES / 1024 / 1024)}MB，无法添加`, "error");
      continue;
    }
    const seq = ++imageSeq;
    try {
      const prepared = await prepareImage(file);
      if (pendingImages.value.length >= MAX_PENDING_IMAGES) {
        toast(`一次最多附加 ${MAX_PENDING_IMAGES} 张图片`, "error");
        break;
      }
      const baseName = file.name && file.name !== "image.png" ? file.name : `粘贴图片-${seq}.${imageExt(prepared.mimeType)}`;
      const finalName = prepared.compressed
        ? baseName.replace(/\.[^.]+$/, "") + "." + imageExt(prepared.mimeType)
        : baseName;
      pendingImages.value.push({
        id: seq,
        name: finalName,
        mimeType: prepared.mimeType,
        data: prepared.data,
        previewUrl: prepared.dataUrl,
        size: Math.round(prepared.data.length * 0.75),
      });
      if (prepared.compressed) {
        toast(`图片「${baseName}」已自动压缩为 ${prepared.mimeType.split("/")[1].toUpperCase()} 以符合大小限制`, "info");
      }
      nextTick(() => {
        inputEl.value?.focus();
      });
    } catch (err: any) {
      toast(`添加图片「${name}」失败：${err?.message || err}`, "error");
    }
  }
}

/** Split dropped/picked/pasted files into inline images vs general file attachments. */
function routeIncomingFiles(files: File[]) {
  const images: File[] = [];
  const others: File[] = [];
  for (const f of files) {
    if (!f) continue;
    (isLikelyImage(f) ? images : others).push(f);
  }
  if (images.length) addImageFiles(images);
  if (others.length) addFileAttachments(others);
}

/** Document-level paste so Ctrl+V works even when the textarea is not focused. */
function onDocumentPaste(e: ClipboardEvent) {
  if (settingsOpen.value || e.defaultPrevented) return;
  const files = extractClipboardFiles(e.clipboardData);
  if (!files.length) return;
  e.preventDefault();
  routeIncomingFiles(files);
}

function onPickAttachments(e: Event) {
  const el = e.target as HTMLInputElement;
  const files = el.files ? Array.from(el.files) : [];
  el.value = "";
  if (files.length) routeIncomingFiles(files);
}

function triggerAttachmentPicker() {
  imageInputEl.value?.click();
}

function hasDraggedFiles(e: DragEvent): boolean {
  const types = e.dataTransfer?.types;
  if (!types) return false;
  return Array.from(types).includes("Files");
}

function onDocDragEnter(e: DragEvent) {
  if (settingsOpen.value || !hasDraggedFiles(e)) return;
  dragDepth += 1;
  dragging.value = true;
}

function onDocDragOver(e: DragEvent) {
  if (settingsOpen.value || !hasDraggedFiles(e)) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
  if (!dragging.value) dragging.value = true;
}

function onDocDragLeave(e: DragEvent) {
  if (!dragging.value) return;
  if (e.relatedTarget === null) {
    dragDepth = 0;
    dragging.value = false;
    return;
  }
  dragDepth = Math.max(0, dragDepth - 1);
  if (dragDepth === 0) dragging.value = false;
}

function onDocDrop(e: DragEvent) {
  dragDepth = 0;
  const wasDragging = dragging.value;
  dragging.value = false;
  if (settingsOpen.value || !hasDraggedFiles(e)) return;
  e.preventDefault();
  const files = Array.from(e.dataTransfer?.files || []);
  if (files.length) routeIncomingFiles(files);
  else if (wasDragging) toast("未检测到可添加的附件文件", "error");
}

function removePendingImage(id: number) {
  pendingImages.value = pendingImages.value.filter((x) => x.id !== id);
}

// ---------- general file attachments (documents / media / archives / text / code ...) ----------
function attachmentUrl(aid: string): string {
  return `${BASE_PATH}/api/sessions/${encodeURIComponent(currentSessionId.value)}/attachments/${encodeURIComponent(aid)}`;
}

function uploadPendingFile(item: PendingFile) {
  if (item.removed) return;
  if (!currentSessionId.value) {
    item.status = "error";
    item.error = "当前没有可用会话";
    return;
  }
  item.status = "uploading";
  item.progress = 0;
  item.error = undefined;
  const sid = currentSessionId.value;
  readAsDataUrl(item.file)
    .then((dataUrl) => {
      if (item.removed) return;
      const comma = dataUrl.indexOf(",");
      const base64 = comma >= 0 ? dataUrl.slice(comma + 1) : "";
      if (!base64) throw new Error("读取文件失败");
      const xhr = new XMLHttpRequest();
      item.xhr = xhr;
      xhr.open("POST", `${BASE_PATH}/api/sessions/${encodeURIComponent(sid)}/attachments`);
      xhr.setRequestHeader("Content-Type", "application/json");
      xhr.setRequestHeader("Accept", "application/json");
      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable && ev.total > 0) {
          item.progress = Math.min(99, Math.round((ev.loaded / ev.total) * 100));
        }
      };
      xhr.onload = () => {
        item.xhr = undefined;
        if (item.removed) return;
        let data: any = null;
        try {
          data = JSON.parse(xhr.responseText || "{}");
        } catch {
          data = null;
        }
        if (xhr.status >= 200 && xhr.status < 300 && data?.attachment) {
          const a = data.attachment;
          item.status = "ready";
          item.progress = 100;
          item.serverId = String(a.id);
          item.name = String(a.name || item.name);
          item.mime = String(a.mime || item.mime);
          item.size = Number(a.size) || item.size;
          item.category = String(a.category || item.category);
          item.previewable = !!a.preview;
          if (!item.previewable) {
            toast(
              `已添加「${item.name}」（${categoryLabel(item.category)}，不支持在线预览，将作为文件附件提交给模型处理）`,
              "info"
            );
          }
        } else {
          item.status = "error";
          item.error = data?.error || `上传失败（HTTP ${xhr.status}）`;
          toast(`附件「${item.name}」${item.error}`, "error");
        }
      };
      xhr.onerror = () => {
        item.xhr = undefined;
        if (item.removed) return;
        item.status = "error";
        item.error = "网络错误，上传失败";
        toast(`附件「${item.name}」上传失败：网络错误`, "error");
      };
      xhr.onabort = () => {
        item.xhr = undefined;
      };
      xhr.send(JSON.stringify({ name: item.name, mime: item.mime, size: item.size, data: base64 }));
    })
    .catch((err: any) => {
      if (item.removed) return;
      item.status = "error";
      item.error = err?.message || "读取文件失败";
      toast(`附件「${item.name}」上传失败：${item.error}`, "error");
    });
}

function addFileAttachments(files: File[]) {
  for (const file of files) {
    if (!file) continue;
    if (pendingFiles.value.length >= MAX_PENDING_FILES) {
      toast(`一次最多附加 ${MAX_PENDING_FILES} 个文件`, "error");
      break;
    }
    const name = file.name || "未命名文件";
    if (BLOCKED_EXT_RE.test(name)) {
      toast(`暂不支持该附件类型（可执行文件）：${name}`, "error");
      continue;
    }
    if (file.size === 0) {
      toast(`文件为空或不是普通文件，无法上传：${name}`, "error");
      continue;
    }
    if (file.size > MAX_ATTACHMENT_BYTES) {
      toast(`文件「${name}」超过 ${Math.round(MAX_ATTACHMENT_BYTES / 1024 / 1024)}MB 上限，无法上传`, "error");
      continue;
    }
    const mime = normalizeImageMime(file.type);
    const category = guessCategory(name, mime);
    const item = reactive({
      key: ++fileSeq,
      file,
      name,
      size: file.size,
      mime,
      category,
      previewable: category === "text" || category === "code",
      status: "uploading",
      progress: 0,
    }) as PendingFile;
    pendingFiles.value.push(item);
    uploadPendingFile(item);
  }
}

function retryPendingFile(key: number) {
  const item = pendingFiles.value.find((f) => f.key === key);
  if (item && item.status === "error") uploadPendingFile(item);
}

function removePendingFile(key: number) {
  const idx = pendingFiles.value.findIndex((f) => f.key === key);
  if (idx < 0) return;
  const item = pendingFiles.value[idx];
  item.removed = true;
  if (item.xhr) {
    try {
      item.xhr.abort();
    } catch {
      /* ignore */
    }
  }
  pendingFiles.value.splice(idx, 1);
  if (item.status === "ready" && item.serverId && currentSessionId.value) {
    const aid = item.serverId;
    api(`/api/sessions/${encodeURIComponent(currentSessionId.value)}/attachments/${encodeURIComponent(aid)}`, {
      method: "DELETE",
    }).catch(() => {});
  }
}

function clearPendingFiles(deleteUploaded = false) {
  for (const item of pendingFiles.value) {
    item.removed = true;
    if (item.xhr) {
      try {
        item.xhr.abort();
      } catch {
        /* ignore */
      }
    }
    if (deleteUploaded && item.status === "ready" && item.serverId && currentSessionId.value) {
      const aid = item.serverId;
      api(`/api/sessions/${encodeURIComponent(currentSessionId.value)}/attachments/${encodeURIComponent(aid)}`, {
        method: "DELETE",
      }).catch(() => {});
    }
  }
  pendingFiles.value = [];
}

function imageDataUrl(b: any): string {
  const data = String(b?.data || b?.content || "");
  if (!data) return "";
  if (data.startsWith("data:")) return data;
  const mime = normalizeImageMime(String(b?.mimeType || b?.mediaType || "image/png")) || "image/png";
  return `data:${mime};base64,${data}`;
}

function messageImages(m: AgentMessage): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (b: any) => {
    if (!b || b.type !== "image") return;
    const src = imageDataUrl(b);
    if (src && !seen.has(src)) {
      seen.add(src);
      out.push(src);
    }
  };
  if (Array.isArray(m.content)) {
    for (const b of m.content) push(b);
  }
  const atts = (m as any).attachments;
  if (Array.isArray(atts)) {
    for (const a of atts) push(a);
  }
  return out;
}

const ATTACH_BLOCK_RE = /\[附件清单\][^\n]*\n([\s\S]*?)\[\/附件清单\]/;

function rawUserText(m: AgentMessage): string {
  if (!Array.isArray(m.content)) return "";
  return m.content
    .filter((b) => b?.type === "text" && b.text)
    .map((b) => String(b.text))
    .join("\n\n");
}

/** Parse the `[附件清单]` manifest block out of a user message (text + file cards). */
function userParsed(m: AgentMessage): { text: string; files: MessageAttachment[]; raw: string } {
  const raw = rawUserText(m);
  const cached = (m as any).__parsed;
  if (cached && cached.raw === raw) return cached;
  const match = raw.match(ATTACH_BLOCK_RE);
  const files: MessageAttachment[] = [];
  let text = raw;
  if (match) {
    for (const line of match[1].split("\n")) {
      const t = line.trim();
      if (!t) continue;
      try {
        const o = JSON.parse(t);
        if (o && o.id && o.name) {
          files.push({
            id: String(o.id),
            name: String(o.name),
            mime: String(o.mime || ""),
            size: Number(o.size) || 0,
            category: String(o.category || "other"),
            preview: !!o.preview,
          });
        }
      } catch {
        /* ignore malformed manifest line */
      }
    }
    text = raw.replace(ATTACH_BLOCK_RE, "").replace(/\n{3,}/g, "\n\n").trim();
  }
  const parsed = { text, files, raw };
  (m as any).__parsed = parsed;
  return parsed;
}

function userMessageHasText(m: AgentMessage): boolean {
  return userParsed(m).text.length > 0;
}

async function openAttachmentPreview(f: MessageAttachment) {
  previewState.open = true;
  previewState.loading = true;
  previewState.error = "";
  previewState.name = f.name;
  previewState.size = f.size;
  previewState.content = "";
  previewState.truncated = false;
  try {
    const res = await fetch(attachmentUrl(f.id), { credentials: "same-origin" });
    if (!res.ok) throw new Error(`加载失败（HTTP ${res.status}）`);
    const buf = await res.arrayBuffer();
    const bytes = new Uint8Array(buf);
    const LIMIT = 200 * 1024;
    previewState.truncated = bytes.length > LIMIT;
    previewState.content = new TextDecoder("utf-8", { fatal: false }).decode(bytes.subarray(0, Math.min(bytes.length, LIMIT)));
  } catch (e: any) {
    previewState.error = e?.message || "加载失败";
  } finally {
    previewState.loading = false;
  }
}

function closeAttachmentPreview() {
  previewState.open = false;
  previewState.content = "";
  previewState.error = "";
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
  clearPendingImages();
  clearPendingFiles(true);
  closeAttachmentPreview();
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
  sidebarOpen.value = false;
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
    // onclose handles reconnection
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
  const images = pendingImages.value;
  const files = pendingFiles.value;
  if (!text.trim() && images.length === 0 && files.length === 0) return;
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    toast("连接已断开，正在重连，请稍后再试", "error");
    return;
  }
  if (files.some((f) => f.status === "uploading")) {
    toast("附件仍在上传，请稍候再发送", "info");
    return;
  }
  const failed = files.find((f) => f.status === "error");
  if (failed) {
    toast(`附件「${failed.name}」上传失败，请重试或移除后再发送`, "error");
    return;
  }
  const fileIds = files.filter((f) => f.status === "ready" && f.serverId).map((f) => f.serverId as string);
  if (!text.trim() && images.length === 0 && fileIds.length === 0) return;
  const payload: any = { type: "prompt", message: text };
  if (images.length > 0) {
    payload.images = images.map((img) => ({
      type: "image",
      data: img.data,
      mimeType: img.mimeType,
    }));
  }
  if (fileIds.length > 0) payload.attachments = fileIds;
  if (isActive.value && steer.value) payload.behavior = "steer";
  try {
    ws.send(JSON.stringify(payload));
  } catch (e: any) {
    toast("发送失败：" + (e?.message || e), "error");
    return;
  }
  input.value = "";
  clearPendingImages();
  clearPendingFiles(false);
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
      return "已允许执行";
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
  sidebarOpen.value = false;
  modelMenuOpen.value = false;
  settingsOpen.value = true;
  loadConfig();
}

async function onSettingsSaved(p: ConfigPayload) {
  configPayload.value = p;
  permissionMode.value = p.permission_mode;
}

// 备份回滚 / 导入后：配置、Key、规则、会话列表都已替换，重新加载主界面状态。
async function onDataReloaded() {
  await loadConfig();
  try {
    await loadSessions();
  } catch (e: any) {
    toast("刷新会话列表失败：" + (e?.message || e), "error");
    return;
  }
  const pick =
    sessions.value.find((s) => s.id === currentSessionId.value) || sessions.value[0] || null;
  if (pick) {
    switchSession(pick.id);
  } else {
    closeWs();
    resetViewState();
    currentSessionId.value = "";
    currentMeta.value = null;
  }
  toast("数据已重新加载", "success");
}

async function switchModel(providerId: string, modelId: string) {
  if (!providerId || !modelId) {
    modelMenuOpen.value = false;
    return;
  }
  if (providerId === activeProviderId.value && modelId === activeModelId.value) {
    modelMenuOpen.value = false;
    return;
  }
  const key = `${providerId}:${modelId}`;
  modelSwitching.value = key;
  try {
    const p = await api<ConfigPayload>(
      `/api/providers/${encodeURIComponent(providerId)}/models/${encodeURIComponent(modelId)}/activate`,
      { method: "POST" }
    );
    configPayload.value = p;
    permissionMode.value = p.permission_mode;
    modelMenuOpen.value = false;
    const m = p.active_model || p.models?.find((x) => x.id === modelId);
    const label = m?.name || m?.model || modelId;
    if (running.value || busy.value) {
      toast(`已切换到 ${label}，当前回合结束后对下一条消息生效`, "ok");
    } else {
      toast(`已切换到 ${label}`, "ok");
    }
  } catch (e: any) {
    toast("切换模型失败：" + (e?.message || String(e)), "error");
  } finally {
    modelSwitching.value = "";
  }
}

function openSettingsFromMenu() {
  modelMenuOpen.value = false;
  openSettings();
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
  document.addEventListener("paste", onDocumentPaste);
  document.addEventListener("dragenter", onDocDragEnter);
  document.addEventListener("dragover", onDocDragOver);
  document.addEventListener("dragleave", onDocDragLeave);
  document.addEventListener("drop", onDocDrop);
  clockTimer = window.setInterval(() => {
    nowMs.value = Date.now();
  }, 250);
  loadAll();
});

onBeforeUnmount(() => {
  document.removeEventListener("click", onCopyClick);
  document.removeEventListener("paste", onDocumentPaste);
  document.removeEventListener("dragenter", onDocDragEnter);
  document.removeEventListener("dragover", onDocDragOver);
  document.removeEventListener("dragleave", onDocDragLeave);
  document.removeEventListener("drop", onDocDrop);
  if (clockTimer !== null) window.clearInterval(clockTimer);
  closeWs();
});
</script>

<template>
  <div class="app-shell" :class="{ 'sidebar-open': sidebarOpen }">
    <!-- ============ 侧栏：会话导航 ============ -->
    <aside class="sidebar" aria-label="会话导航">
      <div class="side-head">
        <div class="brand">
          <span class="brand-logo"><Icon name="sparkles" :size="18" /></span>
          <span class="brand-text">
            <strong>LingCode</strong>
            <small>fnOS 编程助手</small>
          </span>
        </div>
        <button class="icon-btn mobile-only" type="button" title="收起侧栏" @click="sidebarOpen = false">
          <Icon name="x" :size="18" />
        </button>
      </div>

      <button class="new-chat-btn" type="button" @click="createNewSession">
        <Icon name="square-pen" :size="16" />
        <span>新建会话</span>
        <span class="new-chat-plus"><Icon name="plus" :size="14" /></span>
      </button>

      <div class="side-section">
        <span class="side-label"><Icon name="history" :size="13" /> 会话记录</span>
        <span class="side-count">{{ sessions.length }}</span>
      </div>

      <nav class="session-list">
        <div
          v-for="s in sessions"
          :key="s.id"
          class="session-item"
          :class="{ active: s.id === currentSessionId }"
        >
          <button class="session-main" type="button" :title="s.title || '新会话'" @click="switchSession(s.id)">
            <span class="session-ico">
              <Icon :name="s.running ? 'loader' : 'message-square'" :size="15" :spin="!!s.running" />
            </span>
            <span class="session-text">
              <span class="session-title">{{ s.title || "新会话" }}</span>
              <span class="session-sub">
                <template v-if="s.running">运行中 · </template>
                {{ relativeTime(s.updated_at) }}
              </span>
            </span>
          </button>
          <button
            v-if="s.id === currentSessionId"
            class="session-del"
            type="button"
            title="删除当前会话"
            @click.stop="deleteCurrentSession"
          >
            <Icon name="trash" :size="14" />
          </button>
        </div>
        <p v-if="sessions.length === 0" class="side-empty">暂无会话，点击上方新建</p>
      </nav>

      <div class="side-foot">
        <div class="side-status">
          <span class="conn-pill compact" :class="connState">
            <i class="dot"></i>{{ connLabel }}
          </span>
          <button class="side-model" type="button" :title="activeModel?.base_url || configPayload?.config.base_url" @click="openSettings">
            <Icon name="sparkles" :size="13" />
            <span>{{ currentModel }}</span>
          </button>
        </div>
        <button class="side-user" type="button" title="打开设置" @click="openSettings">
          <span class="avatar avatar-sm"><Icon name="user" :size="15" /></span>
          <span class="side-user-text">
            <strong>{{ me?.user || "admin" }}</strong>
            <small>LingCode v{{ me?.version || "0.1.0" }} · fnOS</small>
          </span>
          <span class="side-gear"><Icon name="settings" :size="17" /></span>
        </button>
      </div>
    </aside>
    <div class="sidebar-scrim" @click="sidebarOpen = false"></div>

    <!-- ============ 主工作区 ============ -->
    <section class="main">
      <header class="topbar">
        <div class="topbar-left">
          <button class="icon-btn mobile-only" type="button" title="会话列表" @click="sidebarOpen = true">
            <Icon name="menu" :size="19" />
          </button>
          <div class="title-block">
            <h1 class="chat-title">{{ currentMeta?.title || "新会话" }}</h1>
            <div class="chat-sub" :title="configPayload?.config.workspace_root">
              <Icon name="folder" :size="12" />
              <span>{{ configPayload?.config.workspace_root || "—" }}</span>
            </div>
          </div>
        </div>
        <div class="topbar-right">
          <div class="model-switcher">
            <button
              class="chip model-chip"
              type="button"
              :title="(currentProviderName ? currentProviderName + ' · ' : '') + (activeProvider?.base_url || activeModel?.base_url || configPayload?.config.base_url || '模型设置')"
              :aria-expanded="modelMenuOpen"
              @click="modelMenuOpen = !modelMenuOpen"
            >
              <Icon name="sparkles" :size="14" />
              <span>{{ currentModel }}</span>
              <Icon name="chevron-down" :size="12" class="model-chip-chev" />
            </button>
            <template v-if="modelMenuOpen">
              <div class="model-menu-mask" @click="modelMenuOpen = false"></div>
              <div class="model-menu" role="menu" aria-label="切换当前模型">
                <div class="model-menu-head">
                  <span>切换当前模型</span>
                  <span class="count-pill">{{ providersTotalModels }}</span>
                </div>
                <div class="model-menu-scroll">
                  <div v-if="!providers.length" class="model-menu-empty">
                    尚未配置服务商与模型，请前往设置添加。
                  </div>
                  <div v-for="p in providers" :key="p.id" class="menu-provider-group">
                    <div class="menu-provider-head">
                      <span class="menu-provider-name">
                        <Icon :name="p.id === activeProviderId ? 'check' : 'globe'" :size="12" />
                        <span>{{ p.name }}</span>
                      </span>
                      <span class="menu-provider-url" :title="p.base_url">{{ providerHost(p.base_url) }}</span>
                    </div>
                    <button
                      v-for="m in p.models"
                      :key="m.id"
                      type="button"
                      class="model-menu-item"
                      :class="{ active: p.id === activeProviderId && m.id === activeModelId }"
                      role="menuitem"
                      :disabled="modelSwitching !== ''"
                      @click="switchModel(p.id, m.id)"
                    >
                      <span class="mm-check">
                        <Icon :name="p.id === activeProviderId && m.id === activeModelId ? 'check' : 'circle-dot'" :size="14" />
                      </span>
                      <span class="mm-text">
                        <strong>{{ m.name || m.model }}</strong>
                        <small>
                          {{ m.model }} · 上下文 {{ formatTokenShort(m.context_window) }} / 输出 {{ formatTokenShort(m.max_tokens) }}
                        </small>
                      </span>
                      <span v-if="!p.has_api_key" class="mini-tag warn">无 Key</span>
                      <Icon v-if="modelSwitching === p.id + ':' + m.id" name="loader" :size="14" :spin="true" />
                    </button>
                  </div>
                </div>
                <button class="model-menu-manage" type="button" @click="openSettingsFromMenu">
                  <Icon name="settings" :size="14" /> 管理服务商与模型
                </button>
              </div>
            </template>
          </div>
          <label class="mode-control" :class="'mode-' + permissionMode" :title="'权限模式：' + MODE_LABELS[permissionMode]">
            <Icon :name="MODE_ICON[permissionMode]" :size="15" />
            <select :value="permissionMode" aria-label="权限模式" @change="changeMode">
              <option v-for="(label, key) in MODE_SHORT" :key="key" :value="key">{{ label }}</option>
            </select>
            <Icon name="chevron-down" :size="13" class="mode-chev" />
          </label>
          <span class="conn-pill" :class="connState" :title="'连接状态：' + connLabel">
            <i class="dot"></i>
            <span class="conn-text">{{ connLabel }}</span>
          </span>
          <button v-if="isActive" class="btn danger small stop-btn" type="button" @click="stopTurn">
            <Icon name="square" :size="11" /> 停止
          </button>
        </div>
      </header>

      <div v-if="configPayload && (!configPayload.has_api_key || providers.length === 0)" class="top-banner warn">
        <Icon name="alert-triangle" :size="15" />
        <span>{{ providers.length === 0 ? "尚未配置服务商与模型，无法发起对话。" : "当前模型所属服务商尚未配置 API Key，无法发起对话。" }}</span>
        <button class="banner-link" type="button" @click="openSettings">前往设置</button>
      </div>

      <!-- 审批卡片 -->
      <div v-if="approvals.length" class="approvals-wrap">
        <div
          v-for="a in approvals"
          :key="a.id"
          class="approval-card"
          :class="[a.status, { expired: a.status === 'pending' && remainingMs(a) <= 0 }]"
        >
          <div class="approval-top">
            <span class="approval-ico">
              <Icon :name="a.status === 'pending' ? 'shield-alert' : a.status === 'allowed' ? 'shield-check' : 'shield'" :size="19" />
            </span>
            <div class="approval-heading">
              <strong class="approval-title">操作审批</strong>
              <span class="approval-desc">{{
                a.status === "pending"
                  ? "模型请求执行以下工具调用，请确认是否允许"
                  : approvalStatusText(a)
              }}</span>
            </div>
            <span v-if="a.status === 'pending'" class="approval-count">
              <Icon name="clock" :size="13" /> {{ approvalStatusText(a) }}
            </span>
            <button v-else class="icon-btn tiny" type="button" title="关闭" @click="dismissApproval(a.id)">
              <Icon name="x" :size="14" />
            </button>
          </div>

          <div class="approval-rules">
            <span class="rule-chip" v-for="r in a.rules" :key="r.id">
              <Icon name="alert-triangle" :size="12" />
              {{ r.name }}
              <code>{{ r.id }}</code>
            </span>
          </div>

          <div class="approval-tool-row">
            <span class="label">工具</span>
            <code class="tool-pill"><Icon name="terminal" :size="12" /> {{ a.tool || "未知" }}</code>
          </div>

          <div class="approval-target-wrap">
            <div class="approval-target-label"><Icon name="terminal" :size="12" /> 调用内容</div>
            <pre class="approval-target">{{ a.target }}</pre>
          </div>

          <div v-if="a.status === 'pending'" class="approval-bar">
            <div class="approval-bar-inner" :style="{ width: approvalPercent(a) + '%' }"></div>
          </div>

          <div v-if="a.status === 'pending'" class="approval-actions">
            <button class="btn primary" type="button" :disabled="!connected" @click="respondApproval(a, true, false)">
              <Icon name="check" :size="15" /> 允许一次
            </button>
            <button class="btn danger-ghost" type="button" :disabled="!connected" @click="respondApproval(a, false, false)">
              <Icon name="x" :size="15" /> 拒绝
            </button>
            <button class="btn ghost" type="button" :disabled="!connected" @click="respondApproval(a, true, true)">
              <Icon name="shield-check" :size="15" /> 允许并加入白名单
            </button>
          </div>
        </div>
      </div>

      <!-- 消息流 -->
      <main ref="scrollEl" class="messages" @scroll="onScroll">
        <div class="messages-inner">
          <!-- 欢迎页 -->
          <div v-if="isEmptyView" class="welcome">
            <div class="welcome-logo"><Icon name="sparkles" :size="28" /></div>
            <h2>今天想做点什么？</h2>
            <p class="welcome-sub">
              LingCode 在您的飞牛 NAS 上以 <strong>root</strong> 运行，可直接读写文件与执行命令。当前权限：
              <strong>{{ MODE_SHORT[permissionMode] }}</strong>
            </p>
            <div class="suggest-grid">
              <button
                v-for="s in SUGGESTIONS"
                :key="s.title"
                class="suggest-card"
                type="button"
                @click="applySuggestion(s.text)"
              >
                <span class="suggest-ico"><Icon :name="s.icon" :size="18" /></span>
                <span class="suggest-text">
                  <strong>{{ s.title }}</strong>
                  <small>{{ s.desc }}</small>
                </span>
                <Icon name="chevron-right" :size="15" class="suggest-arrow" />
              </button>
            </div>
            <div class="welcome-meta">
              <span><Icon name="folder" :size="13" /> {{ configPayload?.config.workspace_root || "—" }}</span>
              <span><Icon name="hard-drive" :size="13" /> 内存 {{ configPayload?.config.memory_gib ?? 3 }} GiB</span>
              <span><Icon name="cpu" :size="13" /> CPU {{ configPayload?.config.cpu_cores ?? 2 }} 核</span>
            </div>
          </div>

          <template v-for="m in messages" :key="m._localKey">
            <!-- 用户消息 -->
            <div v-if="m.role === 'user'" class="msg user">
              <div class="msg-body">
                <div class="msg-meta">
                  <span class="msg-name">你</span>
                  <span class="msg-time">{{ formatClock(m.timestamp) }}</span>
                </div>
                <div
                  class="bubble user-bubble"
                  :class="{
                    'image-only': !userMessageHasText(m) && (messageImages(m).length > 0 || userParsed(m).files.length > 0),
                    'has-files': userParsed(m).files.length > 0,
                  }"
                >
                  <div v-if="userParsed(m).text" class="plain-text">{{ userParsed(m).text }}</div>
                  <div v-if="userParsed(m).files.length" class="msg-files" :class="{ single: userParsed(m).files.length === 1 }">
                    <div v-for="f in userParsed(m).files" :key="f.id" class="msg-file-card" :class="[f.category]">
                      <span class="msg-file-ico"><Icon :name="categoryIcon(f.category)" :size="17" /></span>
                      <span class="msg-file-text">
                        <strong :title="f.name">{{ f.name }}</strong>
                        <small>
                          {{ categoryLabel(f.category) }} · {{ formatBytes(f.size) }}
                          <span v-if="!f.preview" class="no-preview-tag" title="该格式不支持在线预览，可下载查看；已作为文件附件提交给模型">不可预览</span>
                        </small>
                      </span>
                      <span class="msg-file-actions">
                        <button v-if="f.preview" class="icon-btn tiny" type="button" title="在线预览" @click="openAttachmentPreview(f)">
                          <Icon name="eye" :size="14" />
                        </button>
                        <a class="icon-btn tiny" :href="attachmentUrl(f.id)" :title="'下载 ' + f.name" download>
                          <Icon name="download" :size="14" />
                        </a>
                      </span>
                    </div>
                  </div>
                  <div v-if="messageImages(m).length" class="msg-images" :class="{ single: messageImages(m).length === 1 }">
                    <a
                      v-for="(src, ii) in messageImages(m)"
                      :key="ii"
                      class="msg-image-link"
                      :href="src"
                      target="_blank"
                      rel="noopener"
                      title="查看图片"
                    >
                      <img class="msg-image" :src="src" alt="任务图片附件" loading="lazy" />
                    </a>
                  </div>
                </div>
              </div>
            </div>

            <!-- 助手消息 -->
            <div v-else-if="m.role === 'assistant'" class="msg assistant">
              <span class="avatar assistant-avatar"><Icon name="sparkles" :size="15" /></span>
              <div class="msg-body">
                <div class="msg-meta">
                  <span class="msg-name">LingCode</span>
                  <span class="msg-role-tag">{{ currentModel }}</span>
                  <span class="msg-time">{{ formatClock(m.timestamp) }}</span>
                </div>
                <div class="assistant-content">
                  <template v-for="(b, bi) in (Array.isArray(m.content) ? m.content : [])" :key="bi">
                    <details v-if="b.type === 'thinking' && b.thinking" class="thinking">
                      <summary>
                        <span class="thinking-label"><Icon name="sparkles" :size="13" /> 思考过程</span>
                        <Icon name="chevron-down" :size="14" class="chev" />
                      </summary>
                      <div class="thinking-body">{{ b.thinking }}</div>
                    </details>
                    <div v-else-if="b.type === 'text' && b.text" class="md" v-html="renderMarkdown(b.text)"></div>
                    <ToolCardView v-else-if="b.type === 'toolCall' && b.id" :card="cardFor(String(b.id))" />
                  </template>
                  <div v-if="m._streaming && (!Array.isArray(m.content) || m.content.length === 0)" class="typing">
                    <span></span><span></span><span></span>
                  </div>
                  <div v-else-if="m._streaming" class="stream-cursor">▍</div>
                  <div v-if="m.errorMessage" class="err-line">
                    <Icon name="alert-triangle" :size="15" />
                    <span>{{ m.errorMessage }}</span>
                  </div>
                </div>
              </div>
            </div>
          </template>

          <!-- 尚未挂到助手消息上的实时工具卡 -->
          <div v-if="floatingCards.length" class="floating-tools">
            <ToolCardView v-for="c in floatingCards" :key="c.toolCallId" :card="c" />
          </div>

          <div v-if="isActive" class="running-pill">
            <span class="spinner"></span>
            <span>Ling 正在处理<template v-if="activeElapsed"> · {{ activeElapsed }}</template></span>
            <span class="running-sep">|</span>
            <span class="running-tip">关闭页面不会中断，重新打开自动恢复</span>
          </div>
        </div>
      </main>

      <button v-if="showScrollBtn" class="scroll-bottom-btn" type="button" title="回到底部" @click="scrollToBottom">
        <Icon name="arrow-down" :size="18" />
      </button>

      <!-- 输入区 -->
      <footer class="composer">
        <div class="composer-wrap">
          <div class="composer-box" :class="{ active: isActive, dragging }">
            <div v-if="dragging" class="composer-drop-hint">
              <Icon name="paperclip" :size="16" /> 松开鼠标添加附件到任务
            </div>
            <div v-if="pendingImages.length || pendingFiles.length" class="composer-attachments" aria-label="待发送附件">
              <div v-for="img in pendingImages" :key="'img-' + img.id" class="attachment-card">
                <img class="attachment-thumb" :src="img.previewUrl" :alt="img.name" />
                <button class="attachment-remove" type="button" title="移除图片" @click="removePendingImage(img.id)">
                  <Icon name="x" :size="12" :stroke-width="2.4" />
                </button>
                <span class="attachment-name" :title="img.name">{{ img.name }}</span>
              </div>
              <div
                v-for="f in pendingFiles"
                :key="'file-' + f.key"
                class="pending-file"
                :class="[f.status, f.category]"
              >
                <span class="pending-file-ico"><Icon :name="categoryIcon(f.category)" :size="18" /></span>
                <div class="pending-file-info">
                  <strong class="pending-file-name" :title="f.name">{{ f.name }}</strong>
                  <small class="pending-file-meta">
                    <template v-if="f.status === 'uploading'">
                      <Icon name="loader" :size="11" :spin="true" /> 上传中 {{ f.progress }}%
                    </template>
                    <template v-else-if="f.status === 'error'">
                      <span class="pending-file-error"><Icon name="alert-triangle" :size="11" /> {{ f.error || "上传失败" }}</span>
                    </template>
                    <template v-else>
                      <Icon name="check" :size="11" /> {{ categoryLabel(f.category) }} · {{ formatBytes(f.size) }}
                      <span
                        v-if="!f.previewable"
                        class="no-preview-tag"
                        title="该格式不支持在线预览，将作为文件附件提交给模型处理"
                      >不可预览</span>
                    </template>
                  </small>
                </div>
                <button
                  v-if="f.status === 'error'"
                  class="pending-file-act"
                  type="button"
                  title="重试上传"
                  @click="retryPendingFile(f.key)"
                >
                  <Icon name="refresh" :size="14" />
                </button>
                <button class="pending-file-act remove" type="button" title="移除附件" @click="removePendingFile(f.key)">
                  <Icon name="x" :size="14" />
                </button>
              </div>
            </div>
            <textarea
              ref="inputEl"
              v-model="input"
              rows="1"
              :placeholder="isActive ? '正在运行：默认排队（followUp），勾选插话可立即插入当前回合… 可粘贴 / 拖入附件' : '给 LingCode 发送任务，可粘贴 / 拖入 / 选择附件（图片、文档、音视频等），Enter 发送，Shift + Enter 换行'"
              @input="autoGrow"
              @keydown="onInputKeydown"
            ></textarea>
            <div class="composer-bar">
              <div class="composer-left">
                <label
                  class="composer-attach-btn"
                  for="composer-file-input"
                  role="button"
                  tabindex="0"
                  aria-label="添加附件"
                  title="添加附件（图片、文档、表格、演示、文本/代码、音视频、压缩包等；也可 Ctrl+V 粘贴或拖入）"
                  @keydown.enter.prevent="triggerAttachmentPicker"
                  @keydown.space.prevent="triggerAttachmentPicker"
                >
                  <Icon name="paperclip" :size="16" />
                </label>
                <input
                  id="composer-file-input"
                  ref="imageInputEl"
                  class="sr-only"
                  type="file"
                  multiple
                  @change="onPickAttachments"
                />
                <label v-if="isActive" class="steer-chip" :class="{ on: steer }" title="在当前工具回合结束后、下一次模型调用前插入消息">
                  <input v-model="steer" type="checkbox" class="sr-only" />
                  <Icon name="zap" :size="14" />
                  <span>插话 steer</span>
                </label>
                <span v-else class="composer-hint">
                  <kbd>Enter</kbd> 发送 <span class="dot-sep">·</span> <kbd>Shift</kbd> + <kbd>Enter</kbd> 换行
                  <span class="dot-sep">·</span> 支持粘贴 / 拖入 / 选择附件
                </span>
                <span v-if="isActive && steer" class="composer-hint subtle">插话会在下一次模型调用前插入</span>
                <span v-else-if="isActive" class="composer-hint subtle">不勾选则排队 followUp</span>
              </div>
              <button
                class="send-btn"
                type="button"
                :disabled="!canSend"
                :title="sendTitle"
                @click="sendPrompt"
              >
                <Icon name="arrow-up" :size="18" :stroke-width="2.2" />
              </button>
            </div>
          </div>
          <div class="composer-foot">
            <span><Icon name="lock" :size="11" /> 仅管理员可用 · 经飞牛统一网关接入</span>
            <span class="composer-foot-right" :title="activeProvider?.base_url || ''">
              <Icon name="cpu" :size="11" />
              <template v-if="currentProviderName">{{ currentProviderName }} · </template>{{ currentModel }}
            </span>
          </div>
        </div>
      </footer>
    </section>

    <!-- 提示气泡 -->
    <div class="toasts">
      <div v-for="t in toasts" :key="t.id" class="toast" :class="t.type">
        <Icon :name="t.type === 'ok' ? 'check' : t.type === 'error' ? 'alert-triangle' : 'info'" :size="15" />
        <span>{{ t.text }}</span>
      </div>
    </div>

    <!-- 附件预览弹窗 -->
    <div v-if="previewState.open" class="modal-mask preview-mask" @click.self="closeAttachmentPreview">
      <div class="attachment-preview-modal" role="dialog" aria-modal="true" aria-label="附件预览">
        <header class="preview-head">
          <span class="preview-ico"><Icon name="file-text" :size="17" /></span>
          <div class="preview-title">
            <strong>{{ previewState.name }}</strong>
            <small>{{ formatBytes(previewState.size) }} · 在线预览文本 / 代码类附件</small>
          </div>
          <button class="icon-btn" type="button" title="关闭" @click="closeAttachmentPreview">
            <Icon name="x" :size="17" />
          </button>
        </header>
        <div class="preview-body">
          <div v-if="previewState.loading" class="preview-state">
            <Icon name="loader" :size="16" :spin="true" /> 正在加载预览…
          </div>
          <div v-else-if="previewState.error" class="preview-state err">
            <Icon name="alert-triangle" :size="16" /> {{ previewState.error }}
          </div>
          <template v-else>
            <pre class="preview-text">{{ previewState.content }}</pre>
            <div v-if="previewState.truncated" class="preview-note">
              <Icon name="info" :size="12" /> 仅预览前 200 KB，完整内容请下载查看。
            </div>
          </template>
        </div>
      </div>
    </div>

    <!-- 设置弹窗 -->
    <SettingsDrawer
      v-if="settingsOpen && configPayload"
      :payload="configPayload"
      @close="settingsOpen = false"
      @saved="onSettingsSaved"
      @reloaded="onDataReloaded"
    />
  </div>
</template>
