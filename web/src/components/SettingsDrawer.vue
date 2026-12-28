<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { api } from "../api";
import Icon from "./Icon.vue";
import type { ConfigPayload, ModelProfile, RulesFile, Rule, WhitelistEntry } from "../types";

const props = defineProps<{ payload: ConfigPayload }>();
const emit = defineEmits<{
  (e: "close"): void;
  (e: "saved", payload: ConfigPayload): void;
}>();

type TabId = "model" | "runtime" | "rules";
const activeTab = ref<TabId>("model");

// ---------------- model management ----------------
const NEW_ID = "__new__";

interface ModelFormState {
  id: string;
  name: string;
  provider_preset: string;
  base_url: string;
  model: string;
  api_key: string;
  context_window: number;
  max_tokens: number;
}

const presets = [
  { id: "scnet", label: "SCNet", base_url: "https://api.scnet.cn/api/llm/v1", model: "SCNet-Max" },
  { id: "antmaas", label: "蚂蚁 MaaS", base_url: "https://maas-api.antdigital.com/v1", model: "deepseek-v4.1-flash-1214" },
  { id: "modelscope", label: "ModelScope", base_url: "https://api-inference.modelscope.cn/v1", model: "deepseek-ai/DeepSeek-V4.1-Flash-1214" },
  { id: "custom", label: "自定义", base_url: "", model: "" },
];

function payloadModels(p: ConfigPayload): ModelProfile[] {
  return (p.models || p.config?.models || []).filter(Boolean);
}

function presetLabel(id: string): string {
  return presets.find((x) => x.id === id)?.label || id || "自定义";
}

function presetHost(p: (typeof presets)[number]): string {
  if (p.id === "custom") return "任意 OpenAI 兼容端点";
  try {
    return new URL(p.base_url).host;
  } catch {
    return p.base_url;
  }
}

const models = computed<ModelProfile[]>(() => payloadModels(props.payload));
const activeModelId = computed(
  () => props.payload.active_model_id || props.payload.config.active_model_id || models.value[0]?.id || ""
);
const selectedId = ref<string>(props.payload.active_model_id || props.payload.config.active_model_id || NEW_ID);
if (selectedId.value !== NEW_ID && !models.value.some((m) => m.id === selectedId.value)) {
  selectedId.value = models.value[0]?.id || NEW_ID;
}
const isNew = computed(() => selectedId.value === NEW_ID);
const selectedModel = computed<ModelProfile | null>(() => models.value.find((m) => m.id === selectedId.value) || null);
const isActiveModel = computed(() => !isNew.value && selectedId.value === activeModelId.value);

const modelForm = reactive<ModelFormState>({
  id: "",
  name: "",
  provider_preset: "scnet",
  base_url: "",
  model: "",
  api_key: "",
  context_window: 128000,
  max_tokens: 8192,
});

function pickInitialId(p: ConfigPayload): string {
  const list = payloadModels(p);
  const active = p.active_model_id || p.config?.active_model_id || "";
  if (active && list.some((m) => m.id === active)) return active;
  if (list.length) return list[0].id;
  return NEW_ID;
}

function loadModelForm(m: ModelProfile | null) {
  if (!m) {
    // New model defaults to the active provider/endpoint so adding another model under
    // the same provider only needs a new model ID.
    const active = models.value.find((x) => x.id === activeModelId.value);
    const first = presets[0];
    Object.assign(modelForm, {
      id: "",
      name: "",
      provider_preset: active?.provider_preset || first.id,
      base_url: active?.base_url || first.base_url,
      model: "",
      api_key: "",
      context_window: active?.context_window ?? 128000,
      max_tokens: active?.max_tokens ?? 8192,
    });
    return;
  }
  Object.assign(modelForm, {
    id: m.id,
    name: m.name || "",
    provider_preset: m.provider_preset || "custom",
    base_url: m.base_url,
    model: m.model,
    api_key: "",
    context_window: m.context_window,
    max_tokens: m.max_tokens,
  });
}

loadModelForm(selectedModel.value);

function selectModel(id: string) {
  selectedId.value = id;
  modelMsg.value = null;
  if (id === NEW_ID) {
    loadModelForm(null);
  } else {
    loadModelForm(models.value.find((m) => m.id === id) || null);
  }
}

function pickPreset(p: (typeof presets)[number]) {
  modelForm.provider_preset = p.id;
  if (p.id !== "custom") {
    modelForm.base_url = p.base_url;
    modelForm.model = p.model;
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
    // Keep an unsaved "new model" draft, otherwise refresh the selected profile.
    if (selectedId.value === NEW_ID) return;
    const list = payloadModels(p);
    if (!list.some((m) => m.id === selectedId.value)) {
      selectedId.value = pickInitialId(p);
    }
    const fresh = list.find((m) => m.id === selectedId.value) || null;
    if (fresh) loadModelForm(fresh);
  }
);

const busy = ref<string>("");
const modelMsg = ref<{ ok: boolean; text: string } | null>(null);
const envMsg = ref<{ ok: boolean; text: string } | null>(null);
const rulesMsg = ref<{ ok: boolean; text: string } | null>(null);

async function persistModel(activate = false): Promise<{ res: ConfigPayload; id: string } | null> {
  busy.value = "model";
  modelMsg.value = null;
  try {
    const body: any = {
      name: modelForm.name.trim(),
      provider_preset: modelForm.provider_preset,
      base_url: modelForm.base_url.trim(),
      model: modelForm.model.trim(),
      context_window: Number(modelForm.context_window),
      max_tokens: Number(modelForm.max_tokens),
    };
    const key = modelForm.api_key.trim();
    if (key) body.api_key = key;
    const creating = isNew.value;
    let res: ConfigPayload;
    if (creating) {
      res = await api<ConfigPayload>("/api/models", { method: "POST", body: { ...body, activate } });
    } else {
      res = await api<ConfigPayload>(`/api/models/${encodeURIComponent(selectedId.value)}`, {
        method: "PUT",
        body,
      });
    }
    const created = (res as any).model as ModelProfile | undefined;
    const newId = creating ? created?.id || "" : selectedId.value;
    if (newId) selectedId.value = newId;
    modelForm.api_key = "";
    const fresh = payloadModels(res).find((m) => m.id === selectedId.value) || created || null;
    if (fresh) loadModelForm(fresh);
    emit("saved", res);
    return { res, id: selectedId.value };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
    return null;
  } finally {
    busy.value = "";
  }
}

async function saveModel() {
  const creating = isNew.value;
  const r = await persistModel(false);
  if (r) {
    modelMsg.value = {
      ok: true,
      text: creating ? "模型已添加，可在左侧列表中将其设为当前模型" : "模型配置已保存",
    };
  }
}

async function saveNewAndActivate() {
  const r = await persistModel(true);
  if (r) modelMsg.value = { ok: true, text: "模型已添加并设为当前模型" };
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

async function activateModel(id: string) {
  if (!id || id === NEW_ID) return;
  if (id === activeModelId.value) return;
  busy.value = "activate";
  modelMsg.value = null;
  try {
    const res = await api<ConfigPayload>(`/api/models/${encodeURIComponent(id)}/activate`, {
      method: "POST",
    });
    emit("saved", res);
    const m = payloadModels(res).find((x) => x.id === id);
    if (selectedId.value === id) {
      const fresh = payloadModels(res).find((x) => x.id === id) || null;
      if (fresh) loadModelForm(fresh);
    }
    modelMsg.value = {
      ok: true,
      text: `已切换到「${m?.name || m?.model || id}」，后续对话将使用该模型的独立配置`,
    };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function deleteModel(id: string) {
  if (models.value.length <= 1) {
    modelMsg.value = { ok: false, text: "至少需要保留一个模型，无法删除最后一个模型" };
    return;
  }
  const target = models.value.find((m) => m.id === id);
  if (!window.confirm(`确定删除模型配置「${target?.name || target?.model || id}」？其独立 API Key 也会一并删除。`)) {
    return;
  }
  busy.value = "delete";
  modelMsg.value = null;
  try {
    const res = await api<ConfigPayload>(`/api/models/${encodeURIComponent(id)}`, { method: "DELETE" });
    emit("saved", res);
    if (selectedId.value === id) {
      selectedId.value = pickInitialId(res);
      const fresh = payloadModels(res).find((m) => m.id === selectedId.value) || null;
      if (selectedId.value === NEW_ID) loadModelForm(null);
      else loadModelForm(fresh);
    }
    modelMsg.value = { ok: true, text: "模型配置已删除" };
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
  } finally {
    busy.value = "";
  }
}

async function saveEnv() {
  busy.value = "env";
  envMsg.value = null;
  try {
    const res = await api<ConfigPayload>("/api/config", {
      method: "PUT",
      body: {
        workspace_root: env.workspace_root.trim(),
        chown_target: env.chown_target.trim(),
        memory_gib: Number(env.memory_gib),
        cpu_cores: Number(env.cpu_cores),
        approval_timeout_sec: Number(env.approval_timeout_sec),
        idle_timeout_min: Number(env.idle_timeout_min),
      },
    });
    emit("saved", res);
    envMsg.value = { ok: true, text: "运行环境配置已保存" };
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

const tabs = computed(() => [
  { id: "model" as TabId, icon: "sparkles", title: "模型", desc: "多模型、端点、密钥与参数" },
  { id: "runtime" as TabId, icon: "sliders", title: "运行环境", desc: "目录、限额与回收", dot: props.payload.cgroup.ok ? "ok" : "warn" },
  {
    id: "rules" as TabId,
    icon: "shield",
    title: "高级规则",
    desc: "审批规则与白名单",
    badge: rulesLoaded.value ? String(rulesData.value.rules.length) : "",
  },
]);

const ACTION_LABEL: Record<string, string> = { ask: "审批 ask", deny: "拦截 deny", allow: "放行 allow" };

onMounted(loadRules);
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
              <h3>模型接入</h3>
              <p>支持同一供应商下保存多个模型配置。每个模型独立持久化端点、模型 ID、API Key、上下文窗口与最大输出，切换当前模型后新的请求按所选模型配置执行。</p>
            </div>

            <div class="model-manager">
              <aside class="model-list-panel" aria-label="模型列表">
                <div class="model-list-head">
                  <span>已保存模型</span>
                  <span class="count-pill">{{ models.length }}</span>
                </div>
                <div class="model-list">
                  <div
                    v-for="m in models"
                    :key="m.id"
                    class="model-item"
                    :class="{ selected: selectedId === m.id, active: m.id === activeModelId }"
                    role="button"
                    tabindex="0"
                    :title="m.base_url"
                    @click="selectModel(m.id)"
                    @keydown.enter="selectModel(m.id)"
                  >
                    <span class="model-item-ico">
                      <Icon :name="m.id === activeModelId ? 'check' : 'bot'" :size="15" />
                    </span>
                    <span class="model-item-text">
                      <strong>{{ m.name || m.model }}</strong>
                      <small>{{ m.model }}</small>
                      <span class="model-item-tags">
                        <span class="mini-tag">{{ presetLabel(m.provider_preset) }}</span>
                        <span v-if="m.id === activeModelId" class="mini-tag current">当前</span>
                        <span v-if="!m.has_api_key" class="mini-tag warn">无 Key</span>
                      </span>
                    </span>
                    <span class="model-item-actions">
                      <button
                        v-if="m.id !== activeModelId"
                        class="mini-action"
                        type="button"
                        title="设为当前模型"
                        :disabled="busy !== ''"
                        @click.stop="activateModel(m.id)"
                      >
                        <Icon name="zap" :size="13" />
                      </button>
                      <button
                        class="mini-action danger"
                        type="button"
                        title="删除模型"
                        :disabled="busy !== '' || models.length <= 1"
                        @click.stop="deleteModel(m.id)"
                      >
                        <Icon name="trash" :size="13" />
                      </button>
                    </span>
                  </div>
                  <button
                    class="model-add-btn"
                    :class="{ selected: isNew }"
                    type="button"
                    @click="selectModel(NEW_ID)"
                  >
                    <Icon name="plus" :size="15" /> 添加模型
                  </button>
                </div>
                <p class="model-list-hint">
                  <Icon name="info" :size="12" />
                  同一供应商可添加多个模型；新模型沿用当前供应商端点，只需填写新的模型 ID。
                </p>
              </aside>

              <div class="model-editor">
                <div class="model-editor-head">
                  <div>
                    <h4>{{ isNew ? "添加模型" : "编辑模型配置" }}</h4>
                    <p v-if="!isNew" class="model-editor-sub">
                      <code>{{ selectedModel?.id }}</code>
                      <span>· 独立 Key：{{ selectedModel?.has_api_key ? "已配置" : "未配置" }}</span>
                    </p>
                    <p v-else class="model-editor-sub">默认沿用当前模型的供应商与端点，可按需修改</p>
                  </div>
                  <span v-if="!isNew && isActiveModel" class="mini-tag current"><Icon name="check" :size="11" /> 当前使用中</span>
                  <span v-else-if="!isNew" class="mini-tag">未设为当前</span>
                </div>

                <div class="form-card">
                  <div class="grid2">
                    <div class="field">
                      <label for="set-model-name">显示名称</label>
                      <div class="input-wrap">
                        <Icon name="bot" :size="15" />
                        <input
                          id="set-model-name"
                          v-model="modelForm.name"
                          type="text"
                          placeholder="如：SCNet Max / 快速草稿"
                          autocomplete="off"
                        />
                      </div>
                    </div>
                    <div class="field">
                      <label v-if="!isNew" for="set-model-id">模型 ID</label>
                      <label v-else for="set-model-id">模型 ID（同一供应商可配置多个）</label>
                      <div class="input-wrap">
                        <Icon name="sparkles" :size="15" />
                        <input
                          id="set-model-id"
                          v-model="modelForm.model"
                          type="text"
                          placeholder="SCNet-Max / GLM-5.3-Flash …"
                          autocomplete="off"
                          spellcheck="false"
                        />
                      </div>
                    </div>
                  </div>

                  <div class="field-label">服务商预设</div>
                  <div class="preset-grid">
                    <button
                      v-for="p in presets"
                      :key="p.id"
                      type="button"
                      class="preset-tile"
                      :class="{ active: modelForm.provider_preset === p.id }"
                      @click="pickPreset(p)"
                    >
                      <span class="preset-check"><Icon v-if="modelForm.provider_preset === p.id" name="check" :size="12" :stroke-width="2.6" /></span>
                      <strong>{{ p.label }}</strong>
                      <small>{{ presetHost(p) }}</small>
                    </button>
                  </div>

                  <div class="field">
                    <label for="set-base-url">API 地址</label>
                    <div class="input-wrap">
                      <Icon name="globe" :size="15" />
                      <input id="set-base-url" v-model="modelForm.base_url" type="url" placeholder="https://api.scnet.cn/api/llm/v1" autocomplete="off" spellcheck="false" />
                    </div>
                  </div>

                  <div class="field">
                    <label for="set-api-key">API Key（仅属于当前模型配置）</label>
                    <div class="input-wrap">
                      <Icon name="key" :size="15" />
                      <input
                        id="set-api-key"
                        v-model="modelForm.api_key"
                        type="password"
                        :placeholder="selectedModel?.has_api_key && !isNew ? '该模型已配置（留空不修改）' : '请输入该模型的 API Key'"
                        autocomplete="new-password"
                      />
                    </div>
                    <p class="field-hint">
                      <Icon name="lock" :size="12" />
                      每个模型独立保存 Key 到服务器 <code>secrets/models/&lt;id&gt;.key</code>（0600），不会覆盖其他模型，也不会回显到前端、日志或审计中。
                    </p>
                  </div>

                  <div class="grid2">
                    <div class="field">
                      <label for="set-ctx">上下文窗口（tokens）</label>
                      <div class="input-wrap">
                        <Icon name="message-circle" :size="15" />
                        <input id="set-ctx" v-model.number="modelForm.context_window" type="number" min="4096" step="1024" />
                      </div>
                    </div>
                    <div class="field">
                      <label for="set-max">最大输出（tokens）</label>
                      <div class="input-wrap">
                        <Icon name="corner-down-left" :size="15" />
                        <input id="set-max" v-model.number="modelForm.max_tokens" type="number" min="256" step="256" />
                      </div>
                    </div>
                  </div>
                </div>

                <div class="panel-actions">
                  <button class="btn" type="button" :disabled="busy !== ''" @click="saveModel">
                    <Icon :name="busy === 'model' ? 'loader' : 'check'" :size="16" :spin="busy === 'model'" />
                    {{ isNew ? "添加模型" : "保存修改" }}
                  </button>
                  <button class="btn primary" type="button" :disabled="busy !== ''" @click="saveAndTest">
                    <Icon :name="busy === 'test' ? 'loader' : 'zap'" :size="16" :spin="busy === 'test'" />
                    {{ busy === "test" ? "测试中…" : "保存并测试" }}
                  </button>
                  <button v-if="isNew" class="btn" type="button" :disabled="busy !== ''" @click="saveNewAndActivate">
                    <Icon name="check" :size="16" /> 添加并设为当前
                  </button>
                  <button v-if="!isNew && !isActiveModel" class="btn" type="button" :disabled="busy !== ''" @click="activateModel(selectedId)">
                    <Icon name="zap" :size="16" /> 设为当前模型
                  </button>
                </div>
                <div v-if="modelMsg" class="notice" :class="modelMsg.ok ? 'ok' : 'err'">
                  <Icon :name="modelMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
                  <span>{{ modelMsg.text }}</span>
                </div>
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
        </div>
      </div>
    </div>
  </div>
</template>
