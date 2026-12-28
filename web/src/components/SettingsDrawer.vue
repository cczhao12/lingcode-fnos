<script setup lang="ts">
import { reactive, ref, watch, onMounted } from "vue";
import { api } from "../api";
import type { ConfigPayload, RulesFile, Rule, WhitelistEntry } from "../types";

const props = defineProps<{ payload: ConfigPayload }>();
const emit = defineEmits<{
  (e: "close"): void;
  (e: "saved", payload: ConfigPayload): void;
}>();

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
  if (res) modelMsg.value = { ok: true, text: "已保存" };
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
    envMsg.value = { ok: true, text: "已保存" };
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

onMounted(loadRules);
</script>

<template>
  <div class="drawer-mask" @click.self="emit('close')">
    <aside class="drawer">
      <header class="drawer-head">
        <h2>设置</h2>
        <button class="icon-btn" title="关闭" @click="emit('close')">✕</button>
      </header>
      <div class="drawer-body">
        <!-- 模型 -->
        <section class="card">
          <h3>模型</h3>
          <div class="preset-row">
            <button
              v-for="p in presets"
              :key="p.id"
              class="chip"
              :class="{ active: model.provider_preset === p.id }"
              type="button"
              @click="pickPreset(p)"
            >
              {{ p.label }}
            </button>
          </div>
          <label class="field">
            <span>API 地址</span>
            <input v-model="model.base_url" type="url" placeholder="https://api.scnet.cn/api/llm/v1" autocomplete="off" />
          </label>
          <label class="field">
            <span>模型 ID</span>
            <input v-model="model.model" type="text" placeholder="SCNet-Max" autocomplete="off" />
          </label>
          <label class="field">
            <span>API Key</span>
            <input
              v-model="model.api_key"
              type="password"
              :placeholder="payload.has_api_key ? '已配置（留空不修改）' : '请输入 API Key'"
              autocomplete="new-password"
            />
            <small class="hint">Key 仅保存在服务器 secrets 目录（0600），通过环境变量传给 Ling，不会回显到前端。</small>
          </label>
          <div class="grid2">
            <label class="field">
              <span>上下文窗口</span>
              <input v-model.number="model.context_window" type="number" min="4096" step="1024" />
            </label>
            <label class="field">
              <span>最大输出 tokens</span>
              <input v-model.number="model.max_tokens" type="number" min="256" step="256" />
            </label>
          </div>
          <div class="btn-row">
            <button class="btn" :disabled="busy !== ''" @click="saveModel">保存</button>
            <button class="btn primary" :disabled="busy !== ''" @click="saveAndTest">
              {{ busy === "test" ? "测试中…" : "保存并测试" }}
            </button>
          </div>
          <p v-if="modelMsg" class="msg" :class="modelMsg.ok ? 'ok' : 'err'">{{ modelMsg.text }}</p>
        </section>

        <!-- 运行环境 -->
        <section class="card">
          <h3>工作目录与资源限额</h3>
          <label class="field">
            <span>工作目录（同时作为 chown 允许根目录）</span>
            <input v-model="env.workspace_root" type="text" placeholder="/vol1/1000/lingcode-workspaces" autocomplete="off" />
          </label>
          <label class="field">
            <span>chown 目标账号（每轮结束后把 root 新建文件归一到此属主）</span>
            <input v-model="env.chown_target" type="text" placeholder="cczhao12:Users" autocomplete="off" />
          </label>
          <div class="grid2">
            <label class="field">
              <span>内存限额（GiB）</span>
              <input v-model.number="env.memory_gib" type="number" min="0.25" max="64" step="0.25" />
            </label>
            <label class="field">
              <span>CPU 限额（核）</span>
              <input v-model.number="env.cpu_cores" type="number" min="0.1" max="16" step="0.1" />
            </label>
            <label class="field">
              <span>审批超时（秒）</span>
              <input v-model.number="env.approval_timeout_sec" type="number" min="5" max="600" step="5" />
            </label>
            <label class="field">
              <span>空闲回收（分钟）</span>
              <input v-model.number="env.idle_timeout_min" type="number" min="1" max="1440" step="1" />
            </label>
          </div>
          <p class="msg" :class="payload.cgroup.ok ? 'ok' : 'err'">
            cgroup 限额：{{ payload.cgroup.ok ? "已生效" : "未生效" }}（{{ payload.cgroup.message }}）
          </p>
          <p v-if="!payload.runtime_exists" class="msg err">未找到 Ling 运行时，请检查安装包是否完整。</p>
          <div class="btn-row">
            <button class="btn primary" :disabled="busy !== ''" @click="saveEnv">保存</button>
          </div>
          <p v-if="envMsg" class="msg" :class="envMsg.ok ? 'ok' : 'err'">{{ envMsg.text }}</p>
        </section>

        <!-- 高级规则 -->
        <details class="card rules-card">
          <summary>高级规则（仅自动 / 智能 / 严格模式生效）</summary>
          <p class="hint">
            默认「关闭模式」下不会读取规则、不会弹窗。切到自动 / 智能 / 严格后，工具调用会按这里的规则判定：ask 弹审批、deny 直接拦截、allow 直接放行；白名单可跳过对应规则（exact 为完全匹配，regex 为正则）。
          </p>
          <template v-if="rulesLoaded">
            <h4>规则</h4>
            <div v-for="(r, idx) in rulesData.rules" :key="r.id" class="rule-item">
              <div class="rule-line">
                <label class="switch">
                  <input type="checkbox" v-model="r.enabled" />
                  <span></span>
                </label>
                <strong>{{ r.name || r.id }}</strong>
                <code>{{ r.id }}</code>
                <select v-model="r.action" class="mini">
                  <option value="ask">ask 审批</option>
                  <option value="deny">deny 拦截</option>
                  <option value="allow">allow 放行</option>
                </select>
                <select v-model="r.severity" class="mini">
                  <option value="low">low</option>
                  <option value="medium">medium</option>
                  <option value="high">high</option>
                </select>
                <button class="icon-btn danger" title="删除规则" type="button" @click="delRule(idx)">✕</button>
              </div>
              <div class="rule-pattern">
                <span class="tag">工具 {{ (r.tools || []).join(", ") }}</span>
                <span class="tag">字段 {{ r.field }}</span>
                <code class="pattern">{{ r.pattern }}</code>
              </div>
            </div>

            <div class="add-box">
              <div class="grid2">
                <input v-model="newRule.id" placeholder="id（可留空自动生成）" />
                <input v-model="newRule.name" placeholder="名称" />
                <input v-model="newRule.tools" placeholder="适用工具，逗号分隔（bash,write,*）" />
                <select v-model="newRule.field">
                  <option value="command">字段：command（bash 命令）</option>
                  <option value="path">字段：path（写入路径）</option>
                  <option value="content">字段：content（写入内容）</option>
                  <option value="any">字段：any（全部参数）</option>
                </select>
                <select v-model="newRule.action">
                  <option value="ask">动作：ask 审批</option>
                  <option value="deny">动作：deny 拦截</option>
                  <option value="allow">动作：allow 放行</option>
                </select>
                <select v-model="newRule.severity">
                  <option value="low">级别：low</option>
                  <option value="medium">级别：medium</option>
                  <option value="high">级别：high</option>
                </select>
              </div>
              <input v-model="newRule.pattern" placeholder="匹配正则（不区分大小写），例如 rm\s+-rf" />
              <button class="btn small" type="button" @click="addRule">＋ 添加规则</button>
            </div>

            <h4>白名单</h4>
            <p v-if="rulesData.whitelist.length === 0" class="hint">暂无白名单。审批卡片上可一键加入，或在下方手动添加。</p>
            <div v-for="(w, idx) in rulesData.whitelist" :key="w.id" class="rule-item wl-item">
              <div class="rule-line">
                <span class="tag">{{ w.rule_id || "*" }}</span>
                <span class="tag">{{ w.kind === "regex" ? "正则" : "完全匹配" }}</span>
                <code class="pattern">{{ w.pattern }}</code>
                <span v-if="w.note" class="hint">{{ w.note }}</span>
                <button class="icon-btn danger" title="删除白名单" type="button" @click="delWl(idx)">✕</button>
              </div>
            </div>
            <div class="add-box">
              <div class="grid2">
                <select v-model="newWl.rule_id">
                  <option value="*">全部规则（*）</option>
                  <option v-for="r in rulesData.rules" :key="r.id" :value="r.id">{{ r.name || r.id }}（{{ r.id }}）</option>
                </select>
                <select v-model="newWl.kind">
                  <option value="exact">完全匹配</option>
                  <option value="regex">正则匹配</option>
                </select>
                <input v-model="newWl.pattern" placeholder="匹配内容（命令或路径）" />
                <input v-model="newWl.note" placeholder="备注（可选）" />
              </div>
              <button class="btn small" type="button" @click="addWl">＋ 添加白名单</button>
            </div>

            <div class="btn-row">
              <button class="btn primary" :disabled="busy !== ''" @click="saveRules">保存规则</button>
              <button class="btn" :disabled="busy !== ''" @click="loadRules">重新加载</button>
            </div>
            <p v-if="rulesMsg" class="msg" :class="rulesMsg.ok ? 'ok' : 'err'">{{ rulesMsg.text }}</p>
          </template>
          <p v-else class="hint">正在加载规则…</p>
        </details>
      </div>
    </aside>
  </div>
</template>
