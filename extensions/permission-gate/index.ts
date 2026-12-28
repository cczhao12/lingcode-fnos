/**
 * permission-gate extension for lingcode-fnos.
 *
 * 1) Registers the OpenAI-compatible custom provider `fnos-custom` from env vars
 *    LING_CUSTOM_BASE_URL / LING_CUSTOM_API_KEY / LING_CUSTOM_MODEL / LING_CUSTOM_MODELS.
 *    LING_CUSTOM_MODELS is a JSON array of all models under the active provider
 *    (single link + single API key), each registered with text+image input support.
 * 2) Four-level permission gate controlled by LING_PERMISSION_MODE_FILE:
 *    off (default, zero overhead) / auto / smart / strict.
 *    Rules live in LING_PERMISSION_RULES_FILE (JSON).
 *
 * No upstream Ling-Harness source is modified; loaded explicitly via `-e`.
 */
import * as fs from "node:fs";

type Mode = "off" | "auto" | "smart" | "strict";

interface Rule {
  id: string;
  name?: string;
  description?: string;
  enabled?: boolean;
  action?: "ask" | "deny" | "allow";
  severity?: "low" | "medium" | "high";
  tools?: string[];
  field?: "command" | "path" | "content" | "any";
  pattern?: string;
}

interface WhitelistEntry {
  id?: string;
  rule_id?: string;
  kind?: "exact" | "regex";
  pattern?: string;
  note?: string;
}

interface RuleFile {
  rules?: Rule[];
  whitelist?: WhitelistEntry[];
}

interface ToolCallEventLike {
  toolName?: string;
  toolCallId?: string;
  input?: Record<string, unknown>;
}

interface CtxLike {
  ui: {
    select(title: string, options: string[]): Promise<string | undefined>;
  };
}

interface PiLike {
  registerProvider(name: string, config: Record<string, unknown>): void;
  on(event: string, handler: (event: any, ctx: any) => unknown): void;
}

const MODE_FILE = process.env.LING_PERMISSION_MODE_FILE || "";
const RULES_FILE = process.env.LING_PERMISSION_RULES_FILE || "";
const ALLOW_OPTION = "允许一次";

function readMode(): Mode {
  if (!MODE_FILE) return "off";
  try {
    const raw = fs.readFileSync(MODE_FILE, "utf8").trim().toLowerCase();
    if (raw === "auto" || raw === "smart" || raw === "strict") return raw;
    return "off";
  } catch {
    return "off";
  }
}

function readRules(): RuleFile {
  if (!RULES_FILE) return { rules: [], whitelist: [] };
  try {
    const raw = JSON.parse(fs.readFileSync(RULES_FILE, "utf8"));
    return {
      rules: Array.isArray(raw?.rules) ? raw.rules : [],
      whitelist: Array.isArray(raw?.whitelist) ? raw.whitelist : [],
    };
  } catch {
    return { rules: [], whitelist: [] };
  }
}

function str(v: unknown): string {
  return typeof v === "string" ? v : "";
}

function targetForField(input: Record<string, unknown>, field: Rule["field"]): string {
  switch (field) {
    case "command":
      return str(input.command);
    case "path":
      return str(input.path) || str(input.filePath) || str(input.file_path);
    case "content":
      return str(input.content) || str(input.new_string) || str(input.newString);
    case "any":
      return Object.values(input)
        .filter((v) => typeof v === "string")
        .join("\n");
    default:
      return "";
  }
}

function displayTarget(event: ToolCallEventLike): string {
  const input = event.input || {};
  const direct =
    str(input.command) ||
    str(input.path) ||
    str(input.filePath) ||
    str(input.file_path) ||
    str(input.url) ||
    str(input.content);
  if (direct) return direct;
  try {
    return JSON.stringify(input);
  } catch {
    return String(input);
  }
}

function compile(pattern: string | undefined): RegExp | null {
  if (!pattern) return null;
  try {
    return new RegExp(pattern, "i");
  } catch {
    return null;
  }
}

function ruleAppliesToTool(rule: Rule, toolKey: string): boolean {
  const tools = Array.isArray(rule.tools) ? rule.tools : [];
  if (tools.length === 0) return true;
  return tools.some((t) => String(t).toLowerCase() === "*" || String(t).toLowerCase() === toolKey);
}

function whitelistMatches(
  w: WhitelistEntry,
  rule: Rule | undefined,
  event: ToolCallEventLike,
): boolean {
  if (!w || !w.pattern) return false;
  const pattern = String(w.pattern);
  if (w.kind === "regex") {
    const re = compile(pattern);
    if (!re) return false;
    const target = rule
      ? targetForField(event.input || {}, rule.field || "any")
      : displayTarget(event);
    return re.test(target);
  }
  // exact match against the rule field target (fallback to display target)
  const target = rule
    ? targetForField(event.input || {}, rule.field || "any")
    : displayTarget(event);
  return target === pattern;
}

function isWhitelisted(
  wl: WhitelistEntry[],
  rule: Rule,
  matchedRules: Rule[],
  event: ToolCallEventLike,
): boolean {
  for (const w of wl) {
    if (!w || !w.pattern) continue;
    if (w.rule_id === rule.id || w.rule_id === "*") {
      if (whitelistMatches(w, w.rule_id === "*" ? undefined : rule, event)) return true;
    } else if (w.rule_id === undefined || w.rule_id === "") {
      if (whitelistMatches(w, rule, event)) return true;
    }
  }
  return false;
}

function anyWhitelistMatchesTarget(wl: WhitelistEntry[], event: ToolCallEventLike): boolean {
  for (const w of wl) {
    if (!w || !w.pattern) continue;
    if (whitelistMatches(w, undefined, event)) return true;
  }
  return false;
}

function smartDefaultRisk(
  toolKey: string,
  event: ToolCallEventLike,
): { low: boolean; label: string } {
  const readOnlyTools = new Set(["read", "ls", "grep", "find", "glob"]);
  if (readOnlyTools.has(toolKey)) return { low: true, label: `只读工具 ${toolKey}` };
  if (toolKey === "bash") {
    const cmd = str(event.input?.command).trim();
    const safeHead =
      /^(ls|cat|head|tail|pwd|echo|printf|wc|sort|uniq|rg|fd|find|stat|file|du|df|date|whoami|id|uname|env)\b|^git\s+(status|diff|log|show|branch|rev-parse)\b|^(node|python3?|npm|git)\s+--version\b/i;
    if (cmd && safeHead.test(cmd) && !/[;&|`$><\n\r]/.test(cmd)) {
      return { low: true, label: "只读类命令" };
    }
    return { low: false, label: "中危：执行 shell 命令" };
  }
  return { low: false, label: `中危：工具 ${toolName}` };
}

function formatRulesForTitle(rules: Rule[]): string {
  if (rules.length === 0) return "strict-all|严格模式：所有工具调用均需审批";
  return rules.map((r) => `${r.id}|${r.name || r.id}`).join(", ");
}

function buildApprovalTitle(rules: Rule[], event: ToolCallEventLike): string {
  // Backend parses these three lines; target is always last so newlines stay intact.
  return [
    `rules: ${formatRulesForTitle(rules)}`,
    `tool: ${event.toolName || "unknown"}`,
    `target: ${displayTarget(event)}`,
  ].join("\n");
}

export default function (pi: PiLike) {
  // ---------- 1. custom OpenAI-compatible provider ----------
  const baseUrl = process.env.LING_CUSTOM_BASE_URL || "";
  const modelId = process.env.LING_CUSTOM_MODEL || "";
  if (baseUrl && modelId) {
    const defaultContextWindow =
      parseInt(process.env.LING_CUSTOM_CONTEXT_WINDOW || "", 10) || 128000;
    const defaultMaxTokens = parseInt(process.env.LING_CUSTOM_MAX_TOKENS || "", 10) || 8192;
    const models: Array<Record<string, unknown>> = [];
    const seen = new Set<string>();
    const addModel = (idRaw: unknown, nameRaw: unknown, cwRaw: unknown, mtRaw: unknown) => {
      const id = String(idRaw || "").trim();
      if (!id || seen.has(id)) return;
      seen.add(id);
      const cw = Number(cwRaw);
      const mt = Number(mtRaw);
      models.push({
        id,
        name: String(nameRaw || id).trim() || id,
        reasoning: false,
        // Enable image attachments (pasted images) for provider models.
        input: ["text", "image"],
        cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
        contextWindow: Number.isFinite(cw) && cw >= 4096 ? Math.floor(cw) : defaultContextWindow,
        maxTokens: Number.isFinite(mt) && mt >= 256 ? Math.floor(mt) : defaultMaxTokens,
      });
    };
    // All models of the active provider (one base URL + one API key).
    const rawModels = process.env.LING_CUSTOM_MODELS || "";
    if (rawModels) {
      try {
        const parsed = JSON.parse(rawModels);
        if (Array.isArray(parsed)) {
          for (const item of parsed) {
            addModel(
              item?.id ?? item?.model,
              item?.name,
              item?.contextWindow ?? item?.context_window,
              item?.maxTokens ?? item?.max_tokens,
            );
          }
        }
      } catch {
        // Fall through to the single-model env vars below.
      }
    }
    // Backward-compatible single active model (and fallback if the list is missing).
    addModel(modelId, modelId, defaultContextWindow, defaultMaxTokens);
    pi.registerProvider("fnos-custom", {
      name: "fnos-custom",
      baseUrl,
      // Literal value read from the child env only; never logged or persisted by the extension.
      apiKey: process.env.LING_CUSTOM_API_KEY || "",
      api: "openai-completions",
      models,
    });
  }

  // ---------- 2. permission gate ----------
  pi.on("tool_call", async (event: ToolCallEventLike, ctx: CtxLike) => {
    const mode = readMode();
    // OFF: zero scanning, zero UI, zero interception.
    if (mode === "off") return;

    try {
      const toolName = event.toolName || "unknown";
      const toolKey = toolName.toLowerCase();
      const { rules, whitelist } = readRules();
      const enabled = (rules || []).filter((r) => r && r.enabled !== false);

      const matched = enabled.filter(
        (r) => ruleAppliesToTool(r, toolKey) && (compile(r.pattern)?.test(targetForField(event.input || {}, r.field || "any")) ?? false),
      );

      // Drop rules that the user whitelisted.
      const effective = matched.filter((r) => !isWhitelisted(whitelist || [], r, matched, event));

      // Deny rules (fail-close block, never promptable).
      const denied = effective.find((r) => r.action === "deny");
      if (denied) {
        return {
          block: true,
          reason: `[permission-gate:${mode}] 操作被规则拒绝（${denied.id} ${denied.name || ""}）`.trim(),
        };
      }

      const askRules = effective.filter((r) => r.action !== "allow" && r.action !== "deny");
      const explicitAllow = effective.some((r) => r.action === "allow");

      const ask = async (rulesForTitle: Rule[], label: string) => {
        const title = buildApprovalTitle(rulesForTitle, event);
        let choice: string | undefined;
        try {
          choice = await ctx.ui.select(title, [ALLOW_OPTION, "拒绝"]);
        } catch {
          choice = undefined;
        }
        if (choice === ALLOW_OPTION) return;
        return {
          block: true,
          reason: `[permission-gate:${mode}] 审批未通过或已超时（${label}）`,
        };
      };

      // Any whitelist entry matching this call lets it through in smart/strict.
      const blanketWhitelisted = anyWhitelistMatchesTarget(whitelist || [], event);

      if (mode === "auto") {
        if (explicitAllow && askRules.length === 0) return;
        if (askRules.length > 0) {
          return await ask(askRules, askRules.map((r) => r.id).join(","));
        }
        return; // default allow
      }

      if (mode === "smart") {
        if (blanketWhitelisted || (explicitAllow && askRules.length === 0)) return;
        if (askRules.length > 0) {
          return await ask(askRules, askRules.map((r) => r.id).join(","));
        }
        const risk = smartDefaultRisk(toolKey, event);
        if (risk.low) return;
        return await ask(
          [{ id: "smart-default", name: risk.label, pattern: "" }],
          "smart-default",
        );
      }

      // strict: every tool call needs approval unless whitelisted.
      if (blanketWhitelisted) return;
      return await ask(
        askRules.length > 0
          ? askRules
          : [{ id: "strict-all", name: "严格模式：所有工具调用均需审批", pattern: "" }],
        "strict",
      );
    } catch (err) {
      // Fail-close on any unexpected error in non-off modes.
      return {
        block: true,
        reason: `[permission-gate:${mode}] 权限扩展异常，已按 fail-close 拒绝：${
          err instanceof Error ? err.message : String(err)
        }`,
      };
    }
  });
}
