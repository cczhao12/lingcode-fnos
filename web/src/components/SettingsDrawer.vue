<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { api, BASE_PATH } from "../api";
import Icon from "./Icon.vue";
import type { ConfigPayload, ProviderConfig, ProviderModel, RulesFile, Rule, WhitelistEntry } from "../types";

const props = defineProps<{ payload: ConfigPayload }>();
const emit = defineEmits<{
  (e: "close"): void;
  (e: "saved", payload: ConfigPayload): void;
  (e: "reloaded"): void;
}>();

type TabId = "model" | "runtime" | "rules" | "backup";
const activeTab = ref<TabId>("model");

// ---------------- providers & models ----------------
const NEW_ID = "__new__";

function payloadProviders(p: ConfigPayload): ProviderConfig[] {
  const list = p.providers || p.config?.providers || [];
  return list.filter(Boolean).map((x) => ({ ...x, models: x.models || [] }));
}

const providers = computed<ProviderConfig[]>(() => payloadProviders(props.payload));
const activeProviderId = computed(
  () => props.payload.active_provider_id || props.payload.config.active_provider_id || ""
);
const activeModelId = computed(
  () => props.payload.active_model_id || props.payload.config.active_model_id || ""
);

const selectedProviderId = ref<string>("");
const isNewProvider = computed(() => selectedProviderId.value === NEW_ID);
const selectedProvider = computed<ProviderConfig | null>(
  () => providers.value.find((p) => p.id === selectedProviderId.value) || null
);
const providerModels = computed<ProviderModel[]>(() => selectedProvider.value?.models || []);
const isSelectedProviderActive = computed(
  () => !!selectedProvider.value && selectedProvider.value.id === activeProviderId.value
);

function formatTokens(n: number): string {
  if (!Number.isFinite(n)) return "—";
  if (n >= 1000000) return `${(n / 1000000).toFixed(n % 1000000 ? 1 : 0)}M`;
  if (n >= 1000) return `${(n / 1000).toFixed(n % 1000 ? 1 : 0)}K`;
  return String(n);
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

const providerForm = reactive({ name: "", base_url: "", api_key: "" });
const activateNewProvider = ref(false);

interface ModelFormState {
  name: string;
  model: string;
  context_window: number;
  max_tokens: number;
}
const modelForm = reactive<ModelFormState>({
  name: "",
  model: "",
  context_window: 128000,
  max_tokens: 8192,
});

const modelEditorMode = ref<"none" | "new" | "edit">("none");
const editingModelId = ref("");

function loadProviderForm(p: ProviderConfig | null) {
  Object.assign(providerForm, {
    name: p?.name || "",
    base_url: p?.base_url || "",
    api_key: "",
  });
}

function loadModelForm(m: ProviderModel | null) {
  Object.assign(modelForm, {
    name: m?.name || "",
    model: m?.model || "",
    context_window: m?.context_window ?? 128000,
    max_tokens: m?.max_tokens ?? 8192,
  });
}

function pickProviderId(p: ConfigPayload): string {
  const list = payloadProviders(p);
  if (!list.length) return "";
  const active = p.active_provider_id || p.config?.active_provider_id || "";
  return list.some((x) => x.id === active) ? active : list[0].id;
}

function selectProvider(id: string) {
  if (!id || id === NEW_ID) return;
  const p = providers.value.find((x) => x.id === id) || null;
  selectedProviderId.value = p?.id || "";
  loadProviderForm(p);
  modelEditorMode.value = "none";
  editingModelId.value = "";
  providerMsg.value = null;
  modelMsg.value = null;
}

function startNewProvider() {
  selectedProviderId.value = NEW_ID;
  loadProviderForm(null);
  activateNewProvider.value = providers.value.length === 0;
  modelEditorMode.value = "new";
  editingModelId.value = "";
  loadModelForm(null);
  providerMsg.value = null;
  modelMsg.value = null;
}

function cancelNewProvider() {
  const nextId = pickProviderId(props.payload);
  if (nextId) {
    selectProvider(nextId);
  } else {
    selectedProviderId.value = "";
    modelEditorMode.value = "none";
    editingModelId.value = "";
    providerMsg.value = null;
    modelMsg.value = null;
  }
}

function startNewModel() {
  if (!selectedProvider.value) return;
  modelEditorMode.value = "new";
  editingModelId.value = "";
  loadModelForm(null);
  modelMsg.value = null;
}

function startEditModel(m: ProviderModel) {
  modelEditorMode.value = "edit";
  editingModelId.value = m.id;
  loadModelForm(m);
  modelMsg.value = null;
}

function cancelModelEdit() {
  modelEditorMode.value = "none";
  editingModelId.value = "";
  modelMsg.value = null;
}

// initial selection
{
  const initId = pickProviderId(props.payload);
  if (initId) {
    selectedProviderId.value = initId;
    loadProviderForm(providers.value.find((p) => p.id === initId) || null);
  }
}

const env = reactive({
  workspace_root: props.payload.config.workspace_root,
  chown_target: props.payload.config.chown_target,
  memory_gib: props.payload.config.memory_gib,
  cpu_cores: props.payload.config.cpu_cores,
  approval_timeout_sec: props.payload.config.approval_timeout_sec,
  idle_timeout_min: props.payload.config.idle_timeout_min,
});

watch(
  () => props.payload,
  (p) => {
    env.workspace_root = p.config.workspace_root;
    env.chown_target = p.config.chown_target;
    env.memory_gib = p.config.memory_gib;
    env.cpu_cores = p.config.cpu_cores;
    env.approval_timeout_sec = p.config.approval_timeout_sec;
    env.idle_timeout_min = p.config.idle_timeout_min;
    // Keep unsaved new-provider draft; otherwise repair selection if the selected provider vanished.
    if (selectedProviderId.value === NEW_ID) return;
    const list = payloadProviders(p);
    if (selectedProviderId.value && !list.some((x) => x.id === selectedProviderId.value)) {
      const next = pickProviderId(p);
      selectedProviderId.value = next;
      loadProviderForm(list.find((x) => x.id === next) || null);
      modelEditorMode.value = "none";
      editingModelId.value = "";
    }
  }
);

const busy = ref<string>("");
const providerMsg = ref<{ ok: boolean; text: string } | null>(null);
const modelMsg = ref<{ ok: boolean; text: string } | null>(null);
const envMsg = ref<{ ok: boolean; text: string } | null>(null);
const rulesMsg = ref<{ ok: boolean; text: string } | null>(null);

function modelBody() {
  return {
    name: modelForm.name.trim(),
    model: modelForm.model.trim(),
    context_window: Number(modelForm.context_window),
    max_tokens: Number(modelForm.max_tokens),
  };
}

async function createProvider() {
  busy.value = "provider";
  providerMsg.value = null;
  modelMsg.value = null;
  try {
    const body: any = {
      name: providerForm.name.trim(),
      base_url: providerForm.base_url.trim(),
      models: [modelBody()],
      activate: activateNewProvider.value || providers.value.length === 0,
    };
    const key = providerForm.api_key.trim();
    if (key) body.api_key = key;
    const res = await api<ConfigPayload>("/api/providers", { method: "POST", body });
    emit("saved", res);
    const created =
      ((res as any).provider as ProviderConfig | undefined) ||
      payloadProviders(res).find((x) => x.base_url.toLowerCase() === body.base_url.toLowerCase()) ||
      null;
    if (created) {
      selectedProviderId.value = created.id;
      loadProviderForm(created);
    }
    modelEditorMode.value = "none";
    editingModelId.value = "";
    providerForm.api_key = "";
    providerMsg.value = { ok: true, text: body.activate ? "服务商与首个模型已添加并设为当前" : "服务商与首个模型已添加" };
  } catch (e: any) {
    providerMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function updateProvider() {
  if (!selectedProvider.value) return;
  busy.value = "provider";
  providerMsg.value = null;
  try {
    const body: any = {
      name: providerForm.name.trim(),
      base_url: providerForm.base_url.trim(),
    };
    const key = providerForm.api_key.trim();
    if (key) body.api_key = key;
    const res = await api<ConfigPayload>(
      `/api/providers/${encodeURIComponent(selectedProviderId.value)}`,
      { method: "PUT", body }
    );
    emit("saved", res);
    providerForm.api_key = "";
    const fresh = payloadProviders(res).find((x) => x.id === selectedProviderId.value) || null;
    if (fresh) loadProviderForm(fresh);
    providerMsg.value = { ok: true, text: "服务商配置已保存" };
  } catch (e: any) {
    providerMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function deleteProvider(id: string) {
  if (!id) return;
  const p = providers.value.find((x) => x.id === id);
  if (!window.confirm(`确定删除服务商「${p?.name || id}」及其下 ${p?.models.length || 0} 个模型和 API Key？`)) return;
  busy.value = "provider";
  providerMsg.value = null;
  try {
    const res = await api<ConfigPayload>(`/api/providers/${encodeURIComponent(id)}`, { method: "DELETE" });
    emit("saved", res);
    const nextId = pickProviderId(res);
    if (nextId) {
      selectedProviderId.value = nextId;
      loadProviderForm(payloadProviders(res).find((x) => x.id === nextId) || null);
    } else {
      selectedProviderId.value = "";
      loadProviderForm(null);
    }
    modelEditorMode.value = "none";
    editingModelId.value = "";
    providerMsg.value = { ok: true, text: "服务商已删除" };
  } catch (e: any) {
    providerMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function persistModel(activate: boolean): Promise<{ res: ConfigPayload; id: string } | null> {
  if (!selectedProvider.value) return null;
  const creating = modelEditorMode.value === "new";
  busy.value = "model";
  modelMsg.value = null;
  try {
    let res: ConfigPayload;
    let savedId = editingModelId.value;
    if (creating) {
      res = await api<ConfigPayload>(
        `/api/providers/${encodeURIComponent(selectedProviderId.value)}/models`,
        { method: "POST", body: { ...modelBody(), activate } }
      );
      savedId = ((res as any).model as ProviderModel | undefined)?.id || "";
    } else {
      res = await api<ConfigPayload>(
        `/api/providers/${encodeURIComponent(selectedProviderId.value)}/models/${encodeURIComponent(editingModelId.value)}`,
        { method: "PUT", body: modelBody() }
      );
      savedId = ((res as any).model as ProviderModel | undefined)?.id || editingModelId.value;
      if (activate && savedId && savedId !== activeModelId.value) {
        res = await api<ConfigPayload>(
          `/api/providers/${encodeURIComponent(selectedProviderId.value)}/models/${encodeURIComponent(savedId)}/activate`,
          { method: "POST" }
        );
      }
    }
    emit("saved", res);
    modelEditorMode.value = "none";
    editingModelId.value = "";
    return { res, id: savedId };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
    return null;
  } finally {
    busy.value = "";
  }
}

async function saveModel() {
  const id = await persistModel(false);
  if (id) modelMsg.value = { ok: true, text: "模型配置已保存" };
}

async function saveModelAndActivate() {
  const r = await persistModel(true);
  if (r) modelMsg.value = { ok: true, text: "模型配置已保存并设为当前模型" };
}

async function saveAndTest() {
  const r = await persistModel(false);
  if (!r) return;
  busy.value = "test";
  modelMsg.value = { ok: true, text: "已保存，正在测试该模型连接（最长 75 秒）…" };
  try {
    const t = await api<any>("/api/config/test", { method: "POST", body: { profile_id: r.id } });
    if (t.ok) {
      modelMsg.value = { ok: true, text: `连接成功（${t.elapsed_ms} ms）：${t.reply}` };
    } else {
      modelMsg.value = { ok: false, text: `测试失败：${t.error}` };
    }
  } catch (e: any) {
    modelMsg.value = { ok: false, text: `测试失败：${e?.message || String(e)}` };
  } finally {
    busy.value = "";
  }
}

async function activateModel(providerId: string, modelId: string) {
  if (!providerId || !modelId) return;
  busy.value = "activate";
  modelMsg.value = null;
  try {
    const res = await api<ConfigPayload>(
      `/api/providers/${encodeURIComponent(providerId)}/models/${encodeURIComponent(modelId)}/activate`,
      { method: "POST" }
    );
    emit("saved", res);
    if (selectedProviderId.value !== providerId) {
      selectedProviderId.value = providerId;
      loadProviderForm(payloadProviders(res).find((x) => x.id === providerId) || null);
      modelEditorMode.value = "none";
      editingModelId.value = "";
    }
    const label = (res as any).active_model?.name || (res as any).active_model?.model || modelId;
    modelMsg.value = {
      ok: true,
      text: `已切换到「${label}」，后续对话将使用该模型所属服务商的配置`,
    };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function deleteModel(providerId: string, modelId: string) {
  const p = providers.value.find((x) => x.id === providerId);
  const m = p?.models.find((x) => x.id === modelId);
  if (!p || !m) return;
  if (p.models.length <= 1) {
    modelMsg.value = { ok: false, text: "该服务商至少保留一个模型；如需移除请删除整个服务商" };
    return;
  }
  if (!window.confirm(`确定删除模型「${m.name || m.model}」？`)) return;
  busy.value = "delete";
  modelMsg.value = null;
  try {
    const res = await api<ConfigPayload>(
      `/api/providers/${encodeURIComponent(providerId)}/models/${encodeURIComponent(modelId)}`,
      { method: "DELETE" }
    );
    emit("saved", res);
    if (editingModelId.value === modelId) {
      modelEditorMode.value = "none";
      editingModelId.value = "";
    }
    modelMsg.value = { ok: true, text: "模型配置已删除" };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function saveEnv() {
  envMsg.value = null;
  const mem = Number(env.memory_gib);
  const cpu = Number(env.cpu_cores);
  const timeout = Number(env.approval_timeout_sec);
  const idle = Number(env.idle_timeout_min);
  if (![mem, cpu, timeout, idle].every((n) => Number.isFinite(n))) {
    envMsg.value = { ok: false, text: "请填写有效的数字后再保存" };
    return;
  }
  const prev = props.payload.config;
  const limitsChanged =
    Math.abs((Number(prev.memory_gib) || 0) - mem) > 1e-9 ||
    Math.abs((Number(prev.cpu_cores) || 0) - cpu) > 1e-9;
  busy.value = "env";
  try {
    const res = await api<ConfigPayload>("/api/config", {
      method: "PUT",
      body: {
        workspace_root: env.workspace_root.trim(),
        chown_target: env.chown_target.trim(),
        memory_gib: mem,
        cpu_cores: cpu,
        approval_timeout_sec: timeout,
        idle_timeout_min: idle,
      },
    });
    emit("saved", res);
    if (limitsChanged && res.cgroup) {
      envMsg.value = {
        ok: !!res.cgroup.ok,
        text: res.cgroup.ok
          ? `已保存并同步：${res.cgroup.message}`
          : `配置已保存，但限额未能全部生效：${res.cgroup.message}`,
      };
    } else {
      envMsg.value = { ok: true, text: "运行环境配置已保存" };
    }
  } catch (e: any) {
    envMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

// ---------------- rules ----------------
const rulesData = ref<RulesFile>({ version: 1, rules: [], whitelist: [] });
const rulesLoaded = ref(false);
const newRule = reactive({
  id: "",
  name: "",
  action: "ask" as Rule["action"],
  severity: "medium" as Rule["severity"],
  tools: "bash",
  field: "command" as Rule["field"],
  pattern: "",
});
const newWl = reactive({
  rule_id: "",
  kind: "exact" as WhitelistEntry["kind"],
  pattern: "",
  note: "",
});

function cloneRules(r: RulesFile): RulesFile {
  return JSON.parse(JSON.stringify(r));
}

async function loadRules() {
  try {
    const r = await api<RulesFile>("/api/rules");
    rulesData.value = { version: r.version || 1, rules: r.rules || [], whitelist: r.whitelist || [] };
    rulesLoaded.value = true;
    if (!newWl.rule_id && rulesData.value.rules.length) {
      newWl.rule_id = rulesData.value.rules[0].id;
    }
  } catch (e: any) {
    rulesMsg.value = { ok: false, text: `加载规则失败：${e?.message || e}` };
  }
}

function addRule() {
  rulesMsg.value = null;
  const id = newRule.id.trim() || `rule-${Date.now().toString(36)}`;
  if (rulesData.value.rules.some((r) => r.id === id)) {
    rulesMsg.value = { ok: false, text: `规则 id 已存在：${id}` };
    return;
  }
  const tools = newRule.tools
    .split(/[,\s，]+/)
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  if (!newRule.pattern.trim()) {
    rulesMsg.value = { ok: false, text: "匹配正则不能为空" };
    return;
  }
  rulesData.value.rules.push({
    id,
    name: newRule.name.trim() || id,
    description: "",
    enabled: true,
    action: newRule.action,
    severity: newRule.severity,
    tools: tools.length ? tools : ["bash"],
    field: newRule.field,
    pattern: newRule.pattern,
    builtin: false,
  });
  newRule.id = "";
  newRule.name = "";
  newRule.pattern = "";
  rulesMsg.value = { ok: true, text: "已添加到列表，记得点击「保存规则」生效" };
}

function delRule(idx: number) {
  rulesData.value.rules.splice(idx, 1);
}

function addWl() {
  rulesMsg.value = null;
  if (!newWl.pattern.trim()) {
    rulesMsg.value = { ok: false, text: "白名单匹配内容不能为空" };
    return;
  }
  rulesData.value.whitelist.push({
    id: `wl-${Math.random().toString(36).slice(2, 12)}`,
    rule_id: newWl.rule_id || "*",
    kind: newWl.kind,
    pattern: newWl.pattern,
    note: newWl.note.trim(),
    created_at: Date.now(),
  });
  newWl.pattern = "";
  newWl.note = "";
  rulesMsg.value = { ok: true, text: "已添加到列表，记得点击「保存规则」生效" };
}

function delWl(idx: number) {
  rulesData.value.whitelist.splice(idx, 1);
}

async function saveRules() {
  busy.value = "rules";
  rulesMsg.value = null;
  try {
    const saved = await api<RulesFile>("/api/rules", {
      method: "PUT",
      body: cloneRules(rulesData.value),
    });
    rulesData.value = { version: saved.version || 1, rules: saved.rules || [], whitelist: saved.whitelist || [] };
    rulesMsg.value = { ok: true, text: "规则已保存" };
  } catch (e: any) {
    rulesMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}


// ---------------- backups (Stage 0 safety net) ----------------
interface BackupHistory {
  at: number;
  action: string;
  from_schema: number;
  to_schema: number;
  from_app: string;
  to_app: string;
  note?: string;
}
interface BackupSnapshot {
  id: string;
  kind: string;
  label: string;
  note: string;
  created_at: number;
  app_version: string;
  schema_version: number;
  files: string[];
  total_bytes: number;
}
interface BackupsPayload {
  app_version: string;
  schema_version: number;
  data_schema_version: number;
  data_app_version: string;
  schema_updated_at: number;
  snapshot_limit: number;
  history: BackupHistory[];
  snapshots: BackupSnapshot[];
}

const backupsData = ref<BackupsPayload | null>(null);
const backupMsg = ref<{ ok: boolean; text: string } | null>(null);
const snapshotLabel = ref("");
const snapshotNote = ref("");
const backupBusy = ref("");
const importFile = ref<HTMLInputElement | null>(null);

const KIND_LABEL: Record<string, string> = {
  "pre-upgrade": "升级前自动",
  manual: "手动",
  "pre-restore": "回滚前自动",
  "pre-import": "导入前自动",
};
const HISTORY_ACTION_LABEL: Record<string, string> = {
  init: "首次初始化",
  migrate: "升级迁移",
  restore: "回滚",
  import: "导入备份",
};

function bkFmtTime(ms: number): string {
  if (!ms) return "—";
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}
function bkFmtBytes(n: number): string {
  if (!n) return "0 B";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(2)} MB`;
}

async function loadBackups() {
  backupBusy.value = "list";
  try {
    backupsData.value = await api<BackupsPayload>("/api/backups");
  } catch (e: any) {
    backupMsg.value = { ok: false, text: `加载备份信息失败：${e?.message || e}` };
  } finally {
    backupBusy.value = "";
  }
}

async function createSnapshot() {
  backupBusy.value = "create";
  backupMsg.value = null;
  try {
    const res = await api<{ ok: boolean; snapshot: BackupSnapshot }>("/api/backups", {
      method: "POST",
      body: { label: snapshotLabel.value.trim(), note: snapshotNote.value.trim() },
    });
    snapshotLabel.value = "";
    snapshotNote.value = "";
    await loadBackups();
    backupMsg.value = { ok: true, text: `快照已创建：${res.snapshot.label || res.snapshot.id}` };
  } catch (e: any) {
    backupMsg.value = { ok: false, text: `创建快照失败：${e?.message || e}` };
  } finally {
    backupBusy.value = "";
  }
}

async function reloadAfterDataSwap() {
  try {
    const p = await api<ConfigPayload>("/api/config");
    emit("saved", p);
  } catch {
    /* 主界面会继续尝试刷新配置 */
  }
  await loadRules();
  emit("reloaded");
  await loadBackups();
}

async function restoreSnapshot(s: BackupSnapshot) {
  if (
    !window.confirm(
      `确定回滚到快照「${s.label || s.id}」？\n\n当前配置、服务商与 API Key、规则、权限模式、会话列表将恢复到该快照；运行中的会话会被停止，回滚前会自动保存当前状态。`
    )
  )
    return;
  backupBusy.value = `restore:${s.id}`;
  backupMsg.value = null;
  try {
    const res = await api<any>(`/api/backups/${encodeURIComponent(s.id)}/restore`, { method: "POST" });
    await reloadAfterDataSwap();
    backupMsg.value = {
      ok: true,
      text: `${res.note || "已回滚到快照"}（回滚前状态已保存为快照 ${res.pre_snapshot?.id || "自动快照"}）`,
    };
  } catch (e: any) {
    backupMsg.value = { ok: false, text: `回滚失败：${e?.message || e}` };
  } finally {
    backupBusy.value = "";
  }
}

async function deleteSnapshot(s: BackupSnapshot) {
  if (!window.confirm(`确定删除快照「${s.label || s.id}」？此操作不可撤销。`)) return;
  backupBusy.value = `delete:${s.id}`;
  backupMsg.value = null;
  try {
    await api(`/api/backups/${encodeURIComponent(s.id)}`, { method: "DELETE" });
    await loadBackups();
    backupMsg.value = { ok: true, text: "快照已删除" };
  } catch (e: any) {
    backupMsg.value = { ok: false, text: `删除失败：${e?.message || e}` };
  } finally {
    backupBusy.value = "";
  }
}

function exportBackup(withSecrets: boolean) {
  backupMsg.value = null;
  if (
    withSecrets &&
    !window.confirm(
      "含 API Key 的备份文件会把密钥以明文写入下载文件，请只保存到可信位置并妥善保管。\n\n继续导出？"
    )
  )
    return;
  const a = document.createElement("a");
  a.href = `${BASE_PATH}/api/backups/export?secrets=${withSecrets ? 1 : 0}`;
  a.download = "";
  a.style.display = "none";
  document.body.appendChild(a);
  a.click();
  a.remove();
  backupMsg.value = {
    ok: true,
    text: withSecrets ? "已开始下载含 API Key 的备份…" : "已开始下载备份（不含 API Key）…",
  };
}

async function onImportFile(ev: Event) {
  const input = ev.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = "";
  if (!file) return;
  backupMsg.value = null;
  if (
    !window.confirm(
      `确定导入备份「${file.name}」？\n\n导入会替换当前配置、规则、权限模式、会话列表与会话历史（若备份包含 API Key 也会替换密钥）；运行中的会话会被停止，导入前会自动保存当前状态快照。`
    )
  )
    return;
  backupBusy.value = "import";
  try {
    const buf = await file.arrayBuffer();
    const res = await fetch(`${BASE_PATH}/api/backups/import`, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/x-tar", Accept: "application/json" },
      body: buf,
    });
    const data = await res.json().catch(() => ({ error: `HTTP ${res.status}` }));
    if (!res.ok) throw new Error(data?.error || `导入失败（HTTP ${res.status}）`);
    await reloadAfterDataSwap();
    backupMsg.value = {
      ok: true,
      text: `${data.note || "备份已导入"}（写入 ${data.files_written} 个文件；导入前状态已保存为快照 ${data.pre_snapshot?.id || "自动快照"}）`,
    };
  } catch (e: any) {
    backupMsg.value = { ok: false, text: `导入失败：${e?.message || e}` };
  } finally {
    backupBusy.value = "";
  }
}

const tabs = computed(() => [
  { id: "model" as TabId, icon: "sparkles", title: "模型", desc: "服务商、多模型与密钥" },
  { id: "runtime" as TabId, icon: "sliders", title: "运行环境", desc: "目录、限额与回收", dot: props.payload.cgroup.ok ? "ok" : "warn" },
  {
    id: "rules" as TabId,
    icon: "shield",
    title: "高级规则",
    desc: "审批规则与白名单",
    badge: rulesLoaded.value ? String(rulesData.value.rules.length) : "",
  },
  {
    id: "backup" as TabId,
    icon: "database",
    title: "备份与恢复",
    desc: "快照、回滚、导出导入",
    badge: backupsData.value ? String(backupsData.value.snapshots.length) : "",
  },
]);

const ACTION_LABEL: Record<string, string> = { ask: "审批 ask", deny: "拦截 deny", allow: "放行 allow" };

onMounted(() => {
  loadRules();
  loadBackups();
});
</script>

<template>
  <div class="modal-mask" @click.self="emit('close')">
    <div class="settings-modal" role="dialog" aria-modal="true" aria-label="设置">
      <header class="settings-head">
        <div class="settings-title">
          <span class="settings-ico"><Icon name="settings" :size="19" /></span>
          <div class="settings-title-text">
            <h2>设置</h2>
            <p>LingCode 编程助手 · 模型、运行环境与权限规则</p>
          </div>
        </div>
        <button class="icon-btn" type="button" title="关闭" @click="emit('close')">
          <Icon name="x" :size="18" />
        </button>
      </header>

      <div class="settings-body">
        <nav class="settings-nav" aria-label="设置分区">
          <button
            v-for="t in tabs"
            :key="t.id"
            type="button"
            class="nav-item"
            :class="{ active: activeTab === t.id }"
            @click="activeTab = t.id"
          >
            <span class="nav-ico"><Icon :name="t.icon" :size="17" /></span>
            <span class="nav-text">
              <strong>{{ t.title }}</strong>
              <small>{{ t.desc }}</small>
            </span>
            <span v-if="t.dot" class="nav-dot" :class="t.dot"></span>
            <span v-if="t.badge" class="nav-badge">{{ t.badge }}</span>
          </button>
          <div class="nav-foot">
            <p><Icon name="info" :size="13" /> 默认「关闭模式」下不会读取规则、不会弹窗，所有工具调用直接执行。</p>
          </div>
        </nav>

        <div class="settings-panel">
          <!-- ============ 模型 ============ -->
          <section v-show="activeTab === 'model'" class="panel-section">
            <div class="panel-head">
              <h3>服务商与模型</h3>
              <p>每个服务商统一配置一个 API 地址和一个 API Key，同一服务商下可添加并切换多个模型；同一模型只对应一个链接和一个 API，不再重复创建服务商项。</p>
            </div>

            <div class="provider-layout">
              <aside class="provider-rail" aria-label="服务商列表">
                <div class="rail-head">
                  <span>服务商</span>
                  <span class="count-pill">{{ providers.length }}</span>
                </div>
                <div class="provider-list">
                  <button
                    v-for="p in providers"
                    :key="p.id"
                    type="button"
                    class="provider-item"
                    :class="{ active: selectedProviderId === p.id, current: p.id === activeProviderId }"
                    :title="p.base_url"
                    @click="selectProvider(p.id)"
                  >
                    <span class="provider-item-ico">
                      <Icon :name="p.id === activeProviderId ? 'check' : 'globe'" :size="15" />
                    </span>
                    <span class="provider-item-text">
                      <strong>{{ p.name }}</strong>
                      <small>{{ p.models.length }} 个模型 · {{ providerHost(p.base_url) }}</small>
                      <span class="provider-item-tags">
                        <span v-if="p.id === activeProviderId" class="mini-tag current">当前</span>
                        <span v-if="!p.has_api_key" class="mini-tag warn">无 Key</span>
                      </span>
                    </span>
                  </button>
                  <button
                    class="provider-add-btn"
                    :class="{ active: isNewProvider }"
                    type="button"
                    @click="startNewProvider"
                  >
                    <Icon name="plus" :size="15" /> 添加服务商
                  </button>
                </div>
              </aside>

              <div class="provider-workspace">
                <div v-if="!selectedProvider && !isNewProvider" class="empty-state-card">
                  <span class="empty-ico"><Icon name="globe" :size="24" /></span>
                  <h4>尚未配置服务商</h4>
                  <p>添加一个 OpenAI 兼容服务商（一个 API 地址 + 一个 API Key），再在其下添加多个模型。</p>
                  <button class="btn primary" type="button" @click="startNewProvider">
                    <Icon name="plus" :size="16" /> 添加服务商
                  </button>
                </div>

                <template v-else>
                  <!-- 服务商配置 -->
                  <section class="provider-card">
                    <div class="section-head">
                      <div class="section-head-text">
                        <h4>{{ isNewProvider ? "添加服务商" : "服务商配置" }}</h4>
                        <p v-if="isNewProvider">一个服务商对应一个 API 地址与一个 API Key；保存后可在其下继续添加多个模型。</p>
                        <p v-else class="break-text">{{ providerForm.base_url || selectedProvider?.base_url }}</p>
                      </div>
                      <div v-if="!isNewProvider" class="section-head-badges">
                        <span v-if="isSelectedProviderActive" class="mini-tag current">
                          <Icon name="check" :size="11" /> 当前服务商
                        </span>
                        <span v-if="!selectedProvider?.has_api_key" class="mini-tag warn">未配置 Key</span>
                      </div>
                    </div>

                    <div class="form-card">
                      <div class="grid2">
                        <div class="field">
                          <label for="prov-name">服务商名称（可选）</label>
                          <div class="input-wrap">
                            <Icon name="globe" :size="15" />
                            <input id="prov-name" v-model="providerForm.name" type="text" placeholder="例如：公司网关 / 个人账号" autocomplete="off" />
                          </div>
                        </div>
                        <div class="field">
                          <label for="prov-url">API 地址</label>
                          <div class="input-wrap">
                            <Icon name="globe" :size="15" />
                            <input id="prov-url" v-model="providerForm.base_url" type="url" placeholder="https://api.example.com/v1" autocomplete="off" spellcheck="false" />
                          </div>
                        </div>
                      </div>
                      <div class="field">
                        <label for="prov-key">API Key（该服务商下所有模型共用）</label>
                        <div class="input-wrap">
                          <Icon name="key" :size="15" />
                          <input
                            id="prov-key"
                            v-model="providerForm.api_key"
                            type="password"
                            :placeholder="selectedProvider?.has_api_key && !isNewProvider ? '已配置（留空不修改）' : '请输入 API Key'"
                            autocomplete="new-password"
                          />
                        </div>
                        <p class="field-hint">
                          <Icon name="lock" :size="12" />
                          Key 独立保存在服务器 <code>secrets/providers/&lt;id&gt;.key</code>（0600），不会回显到前端、日志或审计中。
                        </p>
                      </div>
                    </div>

                    <div v-if="!isNewProvider" class="section-actions">
                      <button class="btn danger-ghost" type="button" :disabled="busy !== ''" @click="deleteProvider(selectedProviderId)">
                        <Icon name="trash" :size="15" /> 删除服务商
                      </button>
                      <div class="action-buttons">
                        <button class="btn primary" type="button" :disabled="busy !== ''" @click="updateProvider">
                          <Icon :name="busy === 'provider' ? 'loader' : 'check'" :size="16" :spin="busy === 'provider'" />
                          保存服务商
                        </button>
                      </div>
                    </div>
                    <div v-if="providerMsg" class="notice" :class="providerMsg.ok ? 'ok' : 'err'">
                      <Icon :name="providerMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
                      <span>{{ providerMsg.text }}</span>
                    </div>
                  </section>

                  <div v-if="modelMsg" class="notice" :class="modelMsg.ok ? 'ok' : 'err'">
                    <Icon :name="modelMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
                    <span>{{ modelMsg.text }}</span>
                  </div>

                  <!-- 该服务商下的模型列表 -->
                  <section v-if="!isNewProvider" class="model-list-card">
                    <div class="section-head">
                      <div class="section-head-text">
                        <h4>该服务商下的模型 <span class="count-pill">{{ providerModels.length }}</span></h4>
                        <p>同一服务商下可添加多个模型；切换当前模型后，新对话按所选模型配置执行。</p>
                      </div>
                      <button class="btn small" type="button" :disabled="busy !== ''" @click="startNewModel">
                        <Icon name="plus" :size="14" /> 添加模型
                      </button>
                    </div>
                    <div v-if="providerModels.length === 0" class="empty-inline">
                      <Icon name="bot" :size="16" />
                      <span>该服务商还没有模型，点击「添加模型」开始配置。</span>
                    </div>
                    <div v-else class="model-rows">
                      <div
                        v-for="m in providerModels"
                        :key="m.id"
                        class="model-row"
                        :class="{
                          active: m.is_active || (isSelectedProviderActive && m.id === activeModelId),
                          editing: modelEditorMode === 'edit' && editingModelId === m.id,
                        }"
                      >
                        <div class="model-row-main">
                          <span class="model-row-ico">
                            <Icon :name="m.is_active || (isSelectedProviderActive && m.id === activeModelId) ? 'check' : 'bot'" :size="15" />
                          </span>
                          <div class="model-row-text">
                            <div class="model-row-title">
                              <strong>{{ m.name || m.model }}</strong>
                              <code>{{ m.model }}</code>
                            </div>
                            <div class="model-row-meta">
                              <span class="mini-tag">上下文 {{ formatTokens(m.context_window) }}</span>
                              <span class="mini-tag">最大输出 {{ formatTokens(m.max_tokens) }}</span>
                              <span v-if="m.is_active || (isSelectedProviderActive && m.id === activeModelId)" class="mini-tag current">
                                <Icon name="check" :size="10" /> 当前
                              </span>
                            </div>
                          </div>
                        </div>
                        <div class="model-row-actions">
                          <button
                            v-if="!(m.is_active || (isSelectedProviderActive && m.id === activeModelId))"
                            class="btn small"
                            type="button"
                            :disabled="busy !== ''"
                            @click="activateModel(selectedProviderId, m.id)"
                          >
                            <Icon name="zap" :size="13" /> 设为当前
                          </button>
                          <button class="btn small" type="button" :disabled="busy !== ''" @click="startEditModel(m)">
                            <Icon name="square-pen" :size="13" /> 编辑
                          </button>
                          <button
                            class="btn small danger-ghost"
                            type="button"
                            :disabled="busy !== '' || providerModels.length <= 1"
                            :title="providerModels.length <= 1 ? '至少保留一个模型；如需移除请删除整个服务商' : '删除模型'"
                            @click="deleteModel(selectedProviderId, m.id)"
                          >
                            <Icon name="trash" :size="13" /> 删除
                          </button>
                        </div>
                      </div>
                    </div>
                  </section>

                  <!-- 添加/编辑模型（新服务商的第一个模型也使用此表单） -->
                  <section v-if="modelEditorMode !== 'none'" class="model-edit-card">
                    <div class="section-head">
                      <div class="section-head-text">
                        <h4>
                          {{ modelEditorMode === "new" ? (isNewProvider ? "首个模型" : "添加模型") : "编辑模型" }}
                        </h4>
                        <p>
                          {{ isNewProvider ? "该模型归属上方服务商，共用其 API 地址与 API Key。" : "链接与 API Key 复用所属服务商配置，只需填写模型自身参数。" }}
                        </p>
                      </div>
                      <button v-if="!isNewProvider" class="icon-btn" type="button" title="取消编辑" @click="cancelModelEdit">
                        <Icon name="x" :size="16" />
                      </button>
                    </div>
                    <div class="form-card">
                      <div class="grid2">
                        <div class="field">
                          <label for="model-name">显示名称（可选）</label>
                          <div class="input-wrap">
                            <Icon name="bot" :size="15" />
                            <input id="model-name" v-model="modelForm.name" type="text" placeholder="例如：快速问答 / 长文本" autocomplete="off" />
                          </div>
                        </div>
                        <div class="field">
                          <label for="model-api-id">模型 ID</label>
                          <div class="input-wrap">
                            <Icon name="sparkles" :size="15" />
                            <input id="model-api-id" v-model="modelForm.model" type="text" placeholder="接口要求的模型 ID" autocomplete="off" spellcheck="false" />
                          </div>
                        </div>
                      </div>
                      <div class="grid2">
                        <div class="field">
                          <label for="model-ctx">上下文窗口（tokens）</label>
                          <div class="input-wrap">
                            <Icon name="message-circle" :size="15" />
                            <input id="model-ctx" v-model.number="modelForm.context_window" type="number" min="4096" step="1024" />
                          </div>
                        </div>
                        <div class="field">
                          <label for="model-max">最大输出（tokens）</label>
                          <div class="input-wrap">
                            <Icon name="corner-down-left" :size="15" />
                            <input id="model-max" v-model.number="modelForm.max_tokens" type="number" min="256" step="256" />
                          </div>
                        </div>
                      </div>
                    </div>

                    <div class="section-actions">
                      <template v-if="isNewProvider">
                        <label class="check-line">
                          <input v-model="activateNewProvider" type="checkbox" /> 保存后设为当前模型
                        </label>
                        <div class="action-buttons">
                          <button class="btn" type="button" :disabled="busy !== ''" @click="cancelNewProvider">取消</button>
                          <button class="btn primary" type="button" :disabled="busy !== ''" @click="createProvider">
                            <Icon :name="busy === 'provider' ? 'loader' : 'check'" :size="16" :spin="busy === 'provider'" />
                            添加服务商
                          </button>
                        </div>
                      </template>
                      <div v-else class="action-buttons wrap">
                        <button class="btn" type="button" :disabled="busy !== ''" @click="saveModel">
                          <Icon :name="busy === 'model' ? 'loader' : 'check'" :size="15" :spin="busy === 'model'" />
                          {{ modelEditorMode === "new" ? "保存模型" : "保存修改" }}
                        </button>
                        <button class="btn primary" type="button" :disabled="busy !== ''" @click="saveAndTest">
                          <Icon :name="busy === 'test' ? 'loader' : 'zap'" :size="15" :spin="busy === 'test'" />
                          {{ busy === "test" ? "测试中…" : "保存并测试" }}
                        </button>
                        <button class="btn" type="button" :disabled="busy !== ''" @click="saveModelAndActivate">
                          <Icon name="zap" :size="15" /> 保存并设为当前
                        </button>
                        <button class="btn ghost" type="button" :disabled="busy !== ''" @click="cancelModelEdit">取消</button>
                      </div>
                    </div>
                  </section>
                </template>
              </div>
            </div>
          </section>

          <!-- ============ 运行环境 ============ -->
          <section v-show="activeTab === 'runtime'" class="panel-section">
            <div class="panel-head">
              <h3>工作目录与资源限额</h3>
              <p>Ling 以宿主机 root 运行；工作目录同时作为 chown 允许根目录，防止属主归一误伤系统路径。</p>
            </div>

            <div class="status-banner" :class="payload.cgroup.ok ? 'ok' : 'warn'">
              <span class="status-ico"><Icon :name="payload.cgroup.ok ? 'cpu' : 'alert-triangle'" :size="17" /></span>
              <div>
                <strong>{{ payload.cgroup.ok ? "cgroup v2 限额已生效" : "cgroup v2 限额未生效" }}</strong>
                <small>{{ payload.cgroup.message }}</small>
              </div>
            </div>
            <div v-if="!payload.runtime_exists" class="notice err">
              <Icon name="alert-triangle" :size="15" />
              <span>未找到 Ling 运行时，请检查安装包是否完整（runtime/lingcode/）。</span>
            </div>

            <div class="form-card">
              <div class="field">
                <label for="set-ws">工作目录（同时作为 chown 允许根目录）</label>
                <div class="input-wrap">
                  <Icon name="folder" :size="15" />
                  <input id="set-ws" v-model="env.workspace_root" type="text" placeholder="/vol1/1000/lingcode-workspaces" autocomplete="off" spellcheck="false" />
                </div>
                <p class="field-hint">新建会话默认使用此目录；至少 3 层路径，且不能是系统保留目录。</p>
              </div>
              <div class="field">
                <label for="set-chown">chown 目标账号（每轮结束后把 root 新建文件归一到此属主）</label>
                <div class="input-wrap">
                  <Icon name="user" :size="15" />
                  <input id="set-chown" v-model="env.chown_target" type="text" placeholder="cczhao12:Users" autocomplete="off" spellcheck="false" />
                </div>
              </div>

              <div class="grid2">
                <div class="field">
                  <label for="set-mem">内存限额</label>
                  <div class="input-wrap suffix">
                    <Icon name="hard-drive" :size="15" />
                    <input id="set-mem" v-model.number="env.memory_gib" type="number" min="0.25" max="64" step="0.25" />
                    <span class="suffix-text">GiB</span>
                  </div>
                </div>
                <div class="field">
                  <label for="set-cpu">CPU 限额</label>
                  <div class="input-wrap suffix">
                    <Icon name="cpu" :size="15" />
                    <input id="set-cpu" v-model.number="env.cpu_cores" type="number" min="0.1" max="16" step="0.1" />
                    <span class="suffix-text">核</span>
                  </div>
                </div>
                <div class="field">
                  <label for="set-timeout">审批超时</label>
                  <div class="input-wrap suffix">
                    <Icon name="clock" :size="15" />
                    <input id="set-timeout" v-model.number="env.approval_timeout_sec" type="number" min="5" max="600" step="5" />
                    <span class="suffix-text">秒</span>
                  </div>
                </div>
                <div class="field">
                  <label for="set-idle">空闲回收</label>
                  <div class="input-wrap suffix">
                    <Icon name="history" :size="15" />
                    <input id="set-idle" v-model.number="env.idle_timeout_min" type="number" min="1" max="1440" step="1" />
                    <span class="suffix-text">分钟</span>
                  </div>
                </div>
              </div>
              <p class="field-hint">
                <Icon name="info" :size="12" />
                内存与 CPU 限额保存后会立即写入所有运行中会话的 cgroup（无需重启或等待下一条消息），同时对新会话持续生效。
              </p>
            </div>

            <div class="panel-actions">
              <button class="btn primary" type="button" :disabled="busy !== ''" @click="saveEnv">
                <Icon name="check" :size="16" /> 保存运行环境
              </button>
            </div>
            <div v-if="envMsg" class="notice" :class="envMsg.ok ? 'ok' : 'err'">
              <Icon :name="envMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
              <span>{{ envMsg.text }}</span>
            </div>
          </section>

          <!-- ============ 高级规则 ============ -->
          <section v-show="activeTab === 'rules'" class="panel-section">
            <div class="panel-head">
              <h3>高级规则 <span class="inline-tag">仅自动 / 智能 / 严格模式生效</span></h3>
              <p>默认「关闭模式」下不会读取规则、不会弹窗。切换后按规则判定：<code>ask</code> 弹审批、<code>deny</code> 直接拦截、<code>allow</code> 直接放行；白名单可跳过对应规则。</p>
            </div>

            <template v-if="rulesLoaded">
              <div class="rules-block">
                <div class="block-head">
                  <h4><Icon name="shield-alert" :size="15" /> 规则</h4>
                  <span class="count-pill">{{ rulesData.rules.length }} 条</span>
                </div>

                <div v-for="(r, idx) in rulesData.rules" :key="r.id" class="rule-card" :class="{ off: !r.enabled }">
                  <div class="rule-main">
                    <label class="switch" :title="r.enabled ? '已启用' : '已停用'">
                      <input type="checkbox" v-model="r.enabled" />
                      <span></span>
                    </label>
                    <div class="rule-title">
                      <strong>{{ r.name || r.id }}</strong>
                      <code>{{ r.id }}</code>
                    </div>
                    <div class="rule-controls">
                      <select v-model="r.action" class="mini-select" :class="'act-' + r.action" aria-label="动作">
                        <option value="ask">ask 审批</option>
                        <option value="deny">deny 拦截</option>
                        <option value="allow">allow 放行</option>
                      </select>
                      <select v-model="r.severity" class="mini-select" aria-label="级别">
                        <option value="low">low</option>
                        <option value="medium">medium</option>
                        <option value="high">high</option>
                      </select>
                      <button class="icon-btn tiny danger" type="button" title="删除规则" @click="delRule(idx)">
                        <Icon name="trash" :size="14" />
                      </button>
                    </div>
                  </div>
                  <div class="rule-meta">
                    <span class="tag"><Icon name="terminal" :size="11" /> {{ (r.tools || []).join(", ") }}</span>
                    <span class="tag"><Icon name="file-text" :size="11" /> 字段 {{ r.field }}</span>
                    <code class="pattern" :title="r.pattern">{{ r.pattern }}</code>
                  </div>
                </div>

                <details class="add-details">
                  <summary><Icon name="plus" :size="14" /> 添加自定义规则</summary>
                  <div class="add-grid">
                    <div class="field">
                      <label>规则 ID</label>
                      <input v-model="newRule.id" placeholder="留空自动生成" autocomplete="off" spellcheck="false" />
                    </div>
                    <div class="field">
                      <label>名称</label>
                      <input v-model="newRule.name" placeholder="如：禁止修改 Nginx 配置" autocomplete="off" />
                    </div>
                    <div class="field">
                      <label>适用工具（逗号分隔）</label>
                      <input v-model="newRule.tools" placeholder="bash, write, edit, *" autocomplete="off" spellcheck="false" />
                    </div>
                    <div class="field">
                      <label>匹配字段</label>
                      <select v-model="newRule.field">
                        <option value="command">command（bash 命令）</option>
                        <option value="path">path（文件路径）</option>
                        <option value="content">content（写入内容）</option>
                        <option value="any">any（全部参数）</option>
                      </select>
                    </div>
                    <div class="field">
                      <label>命中动作</label>
                      <select v-model="newRule.action">
                        <option value="ask">ask：弹审批</option>
                        <option value="deny">deny：直接拦截</option>
                        <option value="allow">allow：直接放行</option>
                      </select>
                    </div>
                    <div class="field">
                      <label>风险级别</label>
                      <select v-model="newRule.severity">
                        <option value="low">low</option>
                        <option value="medium">medium</option>
                        <option value="high">high</option>
                      </select>
                    </div>
                    <div class="field span2">
                      <label>匹配正则（不区分大小写）</label>
                      <input v-model="newRule.pattern" placeholder="例如 rm\s+-rf" autocomplete="off" spellcheck="false" />
                    </div>
                  </div>
                  <button class="btn small" type="button" @click="addRule"><Icon name="plus" :size="14" /> 添加到列表</button>
                </details>
              </div>

              <div class="rules-block">
                <div class="block-head">
                  <h4><Icon name="shield-check" :size="15" /> 白名单</h4>
                  <span class="count-pill">{{ rulesData.whitelist.length }} 条</span>
                </div>
                <div v-if="rulesData.whitelist.length === 0" class="empty-inline">
                  <Icon name="shield-check" :size="16" />
                  <span>暂无白名单。审批卡片可一键加入白名单，或在下方手动添加。</span>
                </div>
                <div v-for="(w, idx) in rulesData.whitelist" :key="w.id" class="wl-card">
                  <span class="tag accent"><Icon name="shield-check" :size="11" /> {{ w.rule_id || "*" }}</span>
                  <span class="tag">{{ w.kind === "regex" ? "正则" : "完全匹配" }}</span>
                  <code class="pattern">{{ w.pattern }}</code>
                  <span v-if="w.note" class="wl-note">{{ w.note }}</span>
                  <button class="icon-btn tiny danger push-right" type="button" title="删除白名单" @click="delWl(idx)">
                    <Icon name="trash" :size="14" />
                  </button>
                </div>
                <details class="add-details">
                  <summary><Icon name="plus" :size="14" /> 添加白名单</summary>
                  <div class="add-grid">
                    <div class="field">
                      <label>对应规则</label>
                      <select v-model="newWl.rule_id">
                        <option value="*">全部规则（*）</option>
                        <option v-for="r in rulesData.rules" :key="r.id" :value="r.id">{{ r.name || r.id }}（{{ r.id }}）</option>
                      </select>
                    </div>
                    <div class="field">
                      <label>匹配方式</label>
                      <select v-model="newWl.kind">
                        <option value="exact">完全匹配</option>
                        <option value="regex">正则匹配</option>
                      </select>
                    </div>
                    <div class="field span2">
                      <label>匹配内容（命令或路径）</label>
                      <input v-model="newWl.pattern" placeholder="例如 echo hello" autocomplete="off" spellcheck="false" />
                    </div>
                    <div class="field span2">
                      <label>备注（可选）</label>
                      <input v-model="newWl.note" placeholder="说明为什么放行" autocomplete="off" />
                    </div>
                  </div>
                  <button class="btn small" type="button" @click="addWl"><Icon name="plus" :size="14" /> 添加到列表</button>
                </details>
              </div>

              <div class="panel-actions">
                <button class="btn primary" type="button" :disabled="busy !== ''" @click="saveRules">
                  <Icon name="check" :size="16" /> 保存规则
                </button>
                <button class="btn" type="button" :disabled="busy !== ''" @click="loadRules">
                  <Icon name="refresh" :size="15" /> 重新加载
                </button>
              </div>
              <div v-if="rulesMsg" class="notice" :class="rulesMsg.ok ? 'ok' : 'err'">
                <Icon :name="rulesMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
                <span>{{ rulesMsg.text }}</span>
              </div>
            </template>
            <div v-else class="empty-inline">
              <span class="spinner"></span>
              <span>正在加载规则…</span>
            </div>
          </section>

          <!-- ============ 备份与恢复 ============ -->
          <section v-show="activeTab === 'backup'" class="panel-section">
            <div class="panel-head">
              <h3>备份与恢复 <span class="inline-tag">升级安全网</span></h3>
              <p>升级前会自动创建快照并可一键回滚；快照保存在本机数据目录，导出备份可另存到其他位置（可选是否包含 API Key）。</p>
            </div>

            <div class="backup-meta-grid">
              <div class="backup-meta-card">
                <span class="backup-meta-ico"><Icon name="info" :size="17" /></span>
                <div>
                  <small>应用版本</small>
                  <strong id="bk-app-version">v{{ backupsData?.app_version || "—" }}</strong>
                </div>
              </div>
              <div class="backup-meta-card">
                <span class="backup-meta-ico"><Icon name="database" :size="17" /></span>
                <div>
                  <small>数据结构版本</small>
                  <strong id="bk-schema-version">数据 v{{ backupsData?.data_schema_version ?? "—" }} / 支持 v{{ backupsData?.schema_version ?? "—" }}</strong>
                </div>
              </div>
              <div class="backup-meta-card">
                <span class="backup-meta-ico"><Icon name="clock" :size="17" /></span>
                <div>
                  <small>数据结构更新于</small>
                  <strong id="bk-updated-at">{{ backupsData?.schema_updated_at ? bkFmtTime(backupsData.schema_updated_at) : "—" }}</strong>
                </div>
              </div>
            </div>

            <div v-if="backupsData && backupsData.history.length" class="backup-history-line">
              <Icon name="history" :size="13" />
              <span>
                最近记录：
                <template v-for="(h, i) in backupsData.history.slice(0, 3)" :key="i">
                  <span v-if="i" class="sep">·</span>
                  {{ HISTORY_ACTION_LABEL[h.action] || h.action }} {{ bkFmtTime(h.at) }}
                </template>
              </span>
            </div>

            <section class="backup-card">
              <div class="section-head">
                <div class="section-head-text">
                  <h4>创建快照</h4>
                  <p>快照包含配置、服务商与 API Key、规则、权限模式、会话元数据与 Ling 会话历史；最多保留最近 {{ backupsData?.snapshot_limit || 12 }} 个，超出后自动清理最旧的快照。</p>
                </div>
              </div>
              <div class="form-card">
                <div class="grid2">
                  <div class="field">
                    <label for="bk-label">快照名称（可选）</label>
                    <div class="input-wrap">
                      <Icon name="archive" :size="15" />
                      <input id="bk-label" v-model="snapshotLabel" type="text" maxlength="80" placeholder="例如：升级前 / 改动前" autocomplete="off" />
                    </div>
                  </div>
                  <div class="field">
                    <label for="bk-note">备注（可选）</label>
                    <div class="input-wrap">
                      <Icon name="file-text" :size="15" />
                      <input id="bk-note" v-model="snapshotNote" type="text" maxlength="200" placeholder="这次快照的用途" autocomplete="off" />
                    </div>
                  </div>
                </div>
              </div>
              <div class="section-actions">
                <div class="action-buttons">
                  <button id="bk-create" class="btn primary" type="button" :disabled="backupBusy !== ''" @click="createSnapshot">
                    <Icon :name="backupBusy === 'create' ? 'loader' : 'plus'" :size="15" :spin="backupBusy === 'create'" /> 立即创建快照
                  </button>
                </div>
              </div>
            </section>

            <section class="backup-card">
              <div class="section-head">
                <div class="section-head-text">
                  <h4>快照列表 <span class="count-pill">{{ backupsData?.snapshots.length || 0 }}</span></h4>
                  <p>回滚会停止运行中的会话，并把配置、API Key、规则、权限模式与会话列表恢复到所选快照；回滚前会自动保存当前状态快照。</p>
                </div>
                <button class="btn small" type="button" :disabled="backupBusy !== ''" @click="loadBackups">
                  <Icon :name="backupBusy === 'list' ? 'loader' : 'refresh'" :size="14" :spin="backupBusy === 'list'" /> 刷新
                </button>
              </div>
              <div v-if="backupsData && backupsData.snapshots.length === 0" class="empty-inline">
                <Icon name="archive" :size="16" />
                <span>还没有快照。升级时会自动创建；也可以点击上方「立即创建快照」。</span>
              </div>
              <div v-else class="snap-rows">
                <div
                  v-for="s in backupsData?.snapshots || []"
                  :key="s.id"
                  class="snap-row"
                  :data-snap-id="s.id"
                  :data-snap-kind="s.kind"
                >
                  <span class="snap-kind" :class="'kind-' + s.kind">{{ KIND_LABEL[s.kind] || s.kind }}</span>
                  <div class="snap-main">
                    <strong class="snap-label">{{ s.label || s.id }}</strong>
                    <div class="snap-meta">
                      <span>{{ bkFmtTime(s.created_at) }}</span>
                      <span>v{{ s.app_version || "?" }} · schema v{{ s.schema_version }}</span>
                      <span>{{ bkFmtBytes(s.total_bytes) }} · {{ s.files.length }} 项</span>
                    </div>
                    <code class="snap-id">{{ s.id }}</code>
                    <small v-if="s.note" class="snap-note">{{ s.note }}</small>
                  </div>
                  <div class="snap-actions">
                    <button class="btn small snap-restore" type="button" :disabled="backupBusy !== ''" @click="restoreSnapshot(s)">
                      <Icon name="rotate-ccw" :size="13" /> 回滚
                    </button>
                    <button class="btn small danger-ghost snap-delete" type="button" :disabled="backupBusy !== ''" @click="deleteSnapshot(s)">
                      <Icon name="trash" :size="13" /> 删除
                    </button>
                  </div>
                </div>
              </div>
            </section>

            <section class="backup-card">
              <div class="section-head">
                <div class="section-head-text">
                  <h4>导出与导入备份</h4>
                  <p>备份是标准 <code>.tar</code> 文件，包含配置、规则、权限模式、会话列表与会话历史。<strong>含 API Key 的备份请妥善保管</strong>；导入前会自动创建当前状态快照。</p>
                </div>
              </div>
              <div class="backup-io-grid">
                <div class="backup-io-box">
                  <h5><Icon name="download" :size="15" /> 导出备份</h5>
                  <p>选择是否把服务器上保存的 API Key 一并导出；不含 Key 的备份在导入时不会覆盖现有 Key。</p>
                  <div class="backup-io-actions">
                    <button id="bk-export" class="btn" type="button" @click="exportBackup(false)">
                      <Icon name="download" :size="15" /> 导出（不含 Key）
                    </button>
                    <button id="bk-export-secrets" class="btn danger-ghost" type="button" @click="exportBackup(true)">
                      <Icon name="key" :size="15" /> 导出（含 API Key）
                    </button>
                  </div>
                </div>
                <div class="backup-io-box">
                  <h5><Icon name="upload" :size="15" /> 导入备份</h5>
                  <p>从本机选择之前导出的 <code>.tar</code> 备份文件恢复；配置、规则与 Key 校验通过后才会替换，运行中的会话将停止。</p>
                  <div class="backup-io-actions">
                    <input id="bk-import-input" ref="importFile" style="display: none" type="file" accept=".tar,application/x-tar" @change="onImportFile" />
                    <button id="bk-import" class="btn" type="button" :disabled="backupBusy !== ''" @click="importFile?.click()">
                      <Icon :name="backupBusy === 'import' ? 'loader' : 'upload'" :size="15" :spin="backupBusy === 'import'" /> 选择备份文件并导入
                    </button>
                  </div>
                </div>
              </div>
            </section>

            <div v-if="backupMsg" class="notice" :class="backupMsg.ok ? 'ok' : 'err'">
              <Icon :name="backupMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
              <span>{{ backupMsg.text }}</span>
            </div>
          </section>
        </div>
      </div>
    </div>
  </div>
</template>
