<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { api } from "../api";
import Icon from "./Icon.vue";
import type { ConfigPayload, RulesFile, Rule, WhitelistEntry } from "../types";

const props = defineProps<{ payload: ConfigPayload }>();
const emit = defineEmits<{
  (e: "close"): void;
  (e: "saved", payload: ConfigPayload): void;
}>();

type TabId = "model" | "runtime" | "rules";
const activeTab = ref<TabId>("model");

const model = reactive({
  provider_preset: props.payload.config.provider_preset || "scnet",
  base_url: props.payload.config.base_url,
  model: props.payload.config.model,
  api_key: "",
  context_window: props.payload.config.context_window,
  max_tokens: props.payload.config.max_tokens,
});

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
    model.provider_preset = p.config.provider_preset || "scnet";
    model.base_url = p.config.base_url;
    model.model = p.config.model;
    model.context_window = p.config.context_window;
    model.max_tokens = p.config.max_tokens;
    env.workspace_root = p.config.workspace_root;
    env.chown_target = p.config.chown_target;
    env.memory_gib = p.config.memory_gib;
    env.cpu_cores = p.config.cpu_cores;
    env.approval_timeout_sec = p.config.approval_timeout_sec;
    env.idle_timeout_min = p.config.idle_timeout_min;
  }
);

const presets = [
  { id: "scnet", label: "SCNet", base_url: "https://api.scnet.cn/api/llm/v1", model: "SCNet-Max" },
  { id: "antmaas", label: "蚂蚁 MaaS", base_url: "https://maas-api.antdigital.com/v1", model: "deepseek-v4.1-flash-1214" },
  { id: "modelscope", label: "ModelScope", base_url: "https://api-inference.modelscope.cn/v1", model: "deepseek-ai/DeepSeek-V4.1-Flash-1214" },
  { id: "custom", label: "自定义", base_url: "", model: "" },
];

function pickPreset(p: (typeof presets)[number]) {
  model.provider_preset = p.id;
  if (p.id !== "custom") {
    model.base_url = p.base_url;
    model.model = p.model;
  }
}

function presetHost(p: (typeof presets)[number]): string {
  if (p.id === "custom") return "任意 OpenAI 兼容端点";
  try {
    return new URL(p.base_url).host;
  } catch {
    return p.base_url;
  }
}

const busy = ref<string>("");
const modelMsg = ref<{ ok: boolean; text: string } | null>(null);
const envMsg = ref<{ ok: boolean; text: string } | null>(null);
const rulesMsg = ref<{ ok: boolean; text: string } | null>(null);

async function saveModelOnly(): Promise<ConfigPayload | null> {
  busy.value = "model";
  modelMsg.value = null;
  try {
    const body: any = {
      provider_preset: model.provider_preset,
      base_url: model.base_url.trim(),
      model: model.model.trim(),
      context_window: Number(model.context_window),
      max_tokens: Number(model.max_tokens),
    };
    if (model.api_key.trim()) body.api_key = model.api_key.trim();
    const res = await api<ConfigPayload>("/api/config", { method: "PUT", body });
    model.api_key = "";
    emit("saved", res);
    return res;
  } catch (e: any) {
    modelMsg.value = { ok: false, text: e?.message || String(e) };
    return null;
  } finally {
    busy.value = "";
  }
}

async function saveModel() {
  const res = await saveModelOnly();
  if (res) modelMsg.value = { ok: true, text: "模型配置已保存" };
}

async function saveAndTest() {
  const res = await saveModelOnly();
  if (!res) return;
  busy.value = "test";
  modelMsg.value = { ok: true, text: "已保存，正在测试模型连接（最长 75 秒）…" };
  try {
    const r = await api<any>("/api/config/test", { method: "POST", body: {} });
    if (r.ok) {
      modelMsg.value = { ok: true, text: `连接成功（${r.elapsed_ms} ms）：${r.reply}` };
    } else {
      modelMsg.value = { ok: false, text: `测试失败：${r.error}` };
    }
  } catch (e: any) {
    modelMsg.value = { ok: false, text: `测试失败：${e?.message || String(e)}` };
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
  { id: "model" as TabId, icon: "sparkles", title: "模型", desc: "端点、密钥与上下文" },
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
              <p>通过扩展注册 OpenAI 兼容自定义 Provider（<code>fnos-custom</code>），由 Ling 子进程直接请求模型端点。</p>
            </div>

            <div class="form-card">
              <div class="field-label">服务商预设</div>
              <div class="preset-grid">
                <button
                  v-for="p in presets"
                  :key="p.id"
                  type="button"
                  class="preset-tile"
                  :class="{ active: model.provider_preset === p.id }"
                  @click="pickPreset(p)"
                >
                  <span class="preset-check"><Icon v-if="model.provider_preset === p.id" name="check" :size="12" :stroke-width="2.6" /></span>
                  <strong>{{ p.label }}</strong>
                  <small>{{ presetHost(p) }}</small>
                </button>
              </div>

              <div class="field">
                <label for="set-base-url">API 地址</label>
                <div class="input-wrap">
                  <Icon name="globe" :size="15" />
                  <input id="set-base-url" v-model="model.base_url" type="url" placeholder="https://api.scnet.cn/api/llm/v1" autocomplete="off" spellcheck="false" />
                </div>
              </div>

              <div class="grid2">
                <div class="field">
                  <label for="set-model-id">模型 ID</label>
                  <div class="input-wrap">
                    <Icon name="sparkles" :size="15" />
                    <input id="set-model-id" v-model="model.model" type="text" placeholder="SCNet-Max" autocomplete="off" spellcheck="false" />
                  </div>
                </div>
                <div class="field">
                  <label for="set-api-key">API Key</label>
                  <div class="input-wrap">
                    <Icon name="key" :size="15" />
                    <input
                      id="set-api-key"
                      v-model="model.api_key"
                      type="password"
                      :placeholder="payload.has_api_key ? '已配置（留空不修改）' : '请输入 API Key'"
                      autocomplete="new-password"
                    />
                  </div>
                </div>
              </div>
              <p class="field-hint"><Icon name="lock" :size="12" /> Key 仅保存在服务器 <code>secrets/api_key</code>（权限 0600），通过环境变量传给 Ling，不会回显到前端、日志或审计中。</p>

              <div class="grid2">
                <div class="field">
                  <label for="set-ctx">上下文窗口（tokens）</label>
                  <div class="input-wrap">
                    <Icon name="message-circle" :size="15" />
                    <input id="set-ctx" v-model.number="model.context_window" type="number" min="4096" step="1024" />
                  </div>
                </div>
                <div class="field">
                  <label for="set-max">最大输出（tokens）</label>
                  <div class="input-wrap">
                    <Icon name="corner-down-left" :size="15" />
                    <input id="set-max" v-model.number="model.max_tokens" type="number" min="256" step="256" />
                  </div>
                </div>
              </div>
            </div>

            <div class="panel-actions">
              <button class="btn" type="button" :disabled="busy !== ''" @click="saveModel">
                <Icon name="check" :size="16" /> 保存
              </button>
              <button class="btn primary" type="button" :disabled="busy !== ''" @click="saveAndTest">
                <Icon :name="busy === 'test' ? 'loader' : 'zap'" :size="16" :spin="busy === 'test'" />
                {{ busy === "test" ? "测试中…" : "保存并测试" }}
              </button>
            </div>
            <div v-if="modelMsg" class="notice" :class="modelMsg.ok ? 'ok' : 'err'">
              <Icon :name="modelMsg.ok ? 'check' : 'alert-triangle'" :size="15" />
              <span>{{ modelMsg.text }}</span>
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
