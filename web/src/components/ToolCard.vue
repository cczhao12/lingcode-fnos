<script setup lang="ts">
import { computed, ref } from "vue";
import Icon from "./Icon.vue";
import { copyText } from "../markdown";
import type { ToolCard } from "../types";

const props = defineProps<{ card: ToolCard }>();
const expanded = ref(false);
const argsCopied = ref(false);
const outCopied = ref(false);

const summary = computed(() => {
  const c = props.card;
  if (c.args && typeof c.args === "object") {
    if (typeof c.args.command === "string") {
      const first = c.args.command.split("\n")[0].trim();
      return first.length > 150 ? first.slice(0, 150) + "…" : first;
    }
    for (const k of ["path", "file_path", "filePath", "url", "pattern"]) {
      if (typeof c.args[k] === "string") return c.args[k];
    }
  }
  const t = (c.argsText || "").replace(/\s+/g, " ").trim();
  return t.length > 140 ? t.slice(0, 140) + "…" : t;
});

const toolIcon = computed(() => {
  const n = (props.card.toolName || "").toLowerCase();
  if (n.includes("bash") || n.includes("shell") || n.includes("exec")) return "terminal";
  if (n.includes("read") || n.includes("write") || n.includes("edit")) return "file-text";
  if (n.includes("grep") || n.includes("glob") || n.includes("find") || n.includes("ls")) return "search";
  return "terminal";
});

const durationText = computed(() => {
  const c = props.card;
  let ms: number | undefined;
  if (typeof c.durationMs === "number") ms = c.durationMs;
  else if (c.startedAt && c.endedAt) ms = c.endedAt - c.startedAt;
  if (ms === undefined || ms < 0) return "";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
});

const isFailed = computed(() => props.card.status === "error" || props.card.isError);

const statusText = computed(() => {
  if (props.card.status === "running") return "执行中";
  if (isFailed.value) return "失败";
  return "完成";
});

const outputText = computed(() => {
  const c = props.card;
  if (c.status === "running" && c.partial) return c.partial;
  return c.output || c.partial || "";
});

async function copyArgs() {
  const ok = await copyText(props.card.argsText || "");
  if (ok) {
    argsCopied.value = true;
    window.setTimeout(() => (argsCopied.value = false), 1500);
  }
}

async function copyOut() {
  const ok = await copyText(outputText.value);
  if (ok) {
    outCopied.value = true;
    window.setTimeout(() => (outCopied.value = false), 1500);
  }
}
</script>

<template>
  <div class="tool-card" :class="[card.status, { expanded, failed: isFailed }]">
    <button class="tool-head" type="button" :aria-expanded="expanded" @click="expanded = !expanded">
      <span class="tool-ico"><Icon :name="toolIcon" :size="15" /></span>
      <span class="tool-title-group">
        <span class="tool-name">{{ card.toolName || "工具" }}</span>
        <span class="tool-summary">{{ summary || "无参数" }}</span>
      </span>
      <span class="tool-meta">
        <span v-if="durationText" class="tool-dur"><Icon name="clock" :size="12" />{{ durationText }}</span>
        <span class="tool-badge" :class="card.status">
          <span v-if="card.status === 'running'" class="spinner tiny"></span>
          <Icon v-else-if="isFailed" name="x" :size="11" :stroke-width="2.4" />
          <Icon v-else name="check" :size="11" :stroke-width="2.4" />
          {{ statusText }}
        </span>
        <Icon name="chevron-down" :size="14" class="chev" />
      </span>
    </button>
    <div v-if="expanded" class="tool-body">
      <div v-if="card.argsText" class="tool-sec">
        <div class="tool-sec-head">
          <span class="tool-label"><Icon name="terminal" :size="12" /> 参数 / 命令</span>
          <button class="mini-copy" type="button" @click="copyArgs">
            <Icon :name="argsCopied ? 'check' : 'copy'" :size="12" />{{ argsCopied ? "已复制" : "复制" }}
          </button>
        </div>
        <pre class="tool-pre">{{ card.argsText }}</pre>
      </div>
      <div class="tool-sec">
        <div class="tool-sec-head">
          <span class="tool-label"><Icon name="file-text" :size="12" /> 输出</span>
          <button class="mini-copy" type="button" :disabled="!outputText" @click="copyOut">
            <Icon :name="outCopied ? 'check' : 'copy'" :size="12" />{{ outCopied ? "已复制" : "复制" }}
          </button>
        </div>
        <pre class="tool-pre">{{ outputText || "（无输出）" }}</pre>
      </div>
    </div>
  </div>
</template>
