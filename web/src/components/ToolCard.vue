<script setup lang="ts">
import { computed, ref } from "vue";
import type { ToolCard } from "../types";

const props = defineProps<{ card: ToolCard }>();
const expanded = ref(false);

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

const durationText = computed(() => {
  const c = props.card;
  let ms: number | undefined;
  if (typeof c.durationMs === "number") ms = c.durationMs;
  else if (c.startedAt && c.endedAt) ms = c.endedAt - c.startedAt;
  if (ms === undefined || ms < 0) return "";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
});

const statusText = computed(() => {
  if (props.card.status === "running") return "执行中";
  if (props.card.status === "error" || props.card.isError) return "失败";
  return "完成";
});

const outputText = computed(() => {
  const c = props.card;
  if (c.status === "running" && c.partial) return c.partial;
  return c.output || c.partial || "";
});
</script>

<template>
  <div class="tool-card" :class="[card.status, { expanded }]">
    <button class="tool-head" type="button" @click="expanded = !expanded">
      <span class="tool-status" aria-hidden="true">
        <span v-if="card.status === 'running'" class="spinner"></span>
        <span v-else-if="card.status === 'error' || card.isError">✕</span>
        <span v-else>✓</span>
      </span>
      <span class="tool-name">{{ card.toolName || "工具" }}</span>
      <span class="tool-summary">{{ summary }}</span>
      <span class="tool-meta">
        <span v-if="durationText" class="tool-dur">{{ durationText }}</span>
        <span class="tool-badge" :class="card.status">{{ statusText }}</span>
      </span>
      <span class="chev">{{ expanded ? "▾" : "▸" }}</span>
    </button>
    <div v-if="expanded" class="tool-body">
      <div v-if="card.argsText" class="tool-section">
        <div class="tool-label">参数 / 命令</div>
        <pre class="tool-pre">{{ card.argsText }}</pre>
      </div>
      <div class="tool-section">
        <div class="tool-label">输出</div>
        <pre class="tool-pre">{{ outputText || "（无输出）" }}</pre>
      </div>
    </div>
  </div>
</template>
