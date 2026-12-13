import { useEffect, useSyncExternalStore } from "react";
import { listen } from "@tauri-apps/api/event";
import { useQueryClient } from "@tanstack/react-query";
import { authGetStatus, getClaudeLoginSwitch } from "@/lib/api/auth";
import { providersApi } from "@/lib/api/providers";
import { proxyApi } from "@/lib/api/proxy";
import { subscriptionApi } from "@/lib/api/subscription";
import { resolveManagedAccountId } from "@/lib/authBinding";
import { useQuotaPolicy } from "@/lib/query/quotaPolicy";
import { invalidateClaudeOfficialLoginCaches } from "@/lib/query/subscription";
import { rotate, type Pool } from "@/lib/claudeRotation";
import { toast } from "@/lib/toast";

const messages = {
  inactive: "等待启用已绑定账号的 Claude 官方直连卡",
  unknown: "当前额度不可用或已过期，本轮未切换",
  healthy: "当前额度尚未到达阈值",
  none: "没有额度充足且可验证的备用账号",
  changed: "配置或登录发生变化，本轮未切换",
  switched: "已切换并核对 Claude 登录",
  unverified: "未能核对切换结果，已暂停，请检查当前登录",
  error: "检查失败，请核对网络、登录和额度",
};
type Result = keyof typeof messages;
type Entry = { time: number; result: Result };
const key = "personal.claude.rotation.v1";
function read() {
  try {
    const p = JSON.parse(localStorage.getItem(key) || "{}");
    const history: Entry[] = Array.isArray(p.history)
      ? p.history
          .filter(
            (e: Entry) =>
              e &&
              Number.isFinite(e.time) &&
              Object.prototype.hasOwnProperty.call(messages, e.result),
          )
          .slice(0, 20)
      : [];
    return {
      enabled: p.enabled === true,
      threshold: [80, 90, 95, 100].includes(p.threshold)
        ? Number(p.threshold)
        : 100,
      minutes: [5, 10, 15, 30].includes(p.minutes) ? Number(p.minutes) : 5,
      history,
    };
  } catch {
    return {
      enabled: false,
      threshold: 100,
      minutes: 5,
      history: [] as Entry[],
    };
  }
}
let state: ReturnType<typeof read> & { last?: Entry } = read();
const subscribers = new Set<() => void>();
function subscribe(fn: () => void) {
  subscribers.add(fn);
  return () => {
    subscribers.delete(fn);
  };
}
const snapshot = () => state;
let revision = 0,
  next = 0,
  running = false;
function save(patch: Partial<typeof state>) {
  state = { ...state, ...patch };
  try {
    localStorage.setItem(key, JSON.stringify(state));
  } catch {
    state = { ...state, enabled: false };
    toast.error("无法保存自动切换设置");
  }
  subscribers.forEach((fn) => fn());
}
function configure(patch: Partial<typeof state>) {
  revision++;
  next = 0;
  save(patch);
}
async function pool(): Promise<Pool | null> {
  const mode = await proxyApi.getAppMode("claude");
  if (mode.mode !== "direct" || mode.attached || !mode.directProviderId)
    return null;
  const [providers, status, login] = await Promise.all([
    providersApi.getAll("claude"),
    authGetStatus("claude_official"),
    getClaudeLoginSwitch(),
  ]);
  if (!login.active || !login.live) return null;
  const valid = new Set(
    status.accounts
      .filter(
        (a) =>
          !a.requires_reauth &&
          !a.reauth_required &&
          (!a.login_expires_at || a.login_expires_at > Date.now()),
      )
      .map((a) => a.id),
  );
  const cards = Object.values(providers).flatMap((p) => {
    const account = resolveManagedAccountId(p.meta, "claude_official")?.trim();
    const env = p.settingsConfig?.env;
    if (
      !account ||
      !valid.has(account) ||
      p.category !== "official" ||
      env?.ANTHROPIC_BASE_URL ||
      env?.ANTHROPIC_API_KEY ||
      env?.ANTHROPIC_AUTH_TOKEN
    )
      return [];
    return [{ id: p.id, account }];
  });
  const current = cards.find(
    (c) => c.id === mode.directProviderId && c.account === login.live,
  );
  return current
    ? { current, others: cards.filter((c) => c.account !== current.account) }
    : null;
}

export function useClaudeRotation() {
  const query = useQueryClient();
  const { autoAllowed } = useQuotaPolicy();
  const { enabled, minutes, threshold } = useSyncExternalStore(
    subscribe,
    snapshot,
  );
  useEffect(() => {
    if (!enabled || !autoAllowed) return;
    let mounted = true;
    async function tick() {
      if (!mounted || running || Date.now() + 5000 < next || !state.enabled)
        return;
      const started = Date.now();
      const version = revision;
      const active = () => mounted && state.enabled && version === revision;
      running = true;
      let attempted = false;
      let result: Result = "error";
      try {
        result = await rotate(
          {
            pool,
            active,
            quota: async (account) => {
              const q = await subscriptionApi.getClaudeAccountQuota(account);
              if (q.success)
                query.setQueryData(["claude_official", "quota", account], q);
              return q;
            },
            switchTo: async (id) => {
              attempted = true;
              await providersApi.switch(id, "claude");
            },
          },
          threshold,
        );
      } catch {
        result = attempted ? "unverified" : "error";
      } finally {
        running = false;
        if (version === revision) next = started + minutes * 60000;
      }
      if (!active() && !attempted) return;
      const entry = { time: Date.now(), result };
      save({
        last: entry,
        ...(attempted
          ? { history: [entry, ...state.history].slice(0, 20) }
          : {}),
        ...(result === "unverified" ? { enabled: false } : {}),
      });
      if (attempted) {
        if (result === "switched") toast.success(messages.switched);
        else toast.error(messages.unverified);
        void Promise.allSettled([
          providersApi.updateTrayMenu(),
          query.invalidateQueries({ queryKey: ["providers", "claude"] }),
          query.invalidateQueries({ queryKey: ["claude-login-switch"] }),
          invalidateClaudeOfficialLoginCaches(query),
        ]);
      }
    }
    const stop = listen("personal-claude-minute", () => void tick());
    const first = setTimeout(() => void tick(), 3000);
    const interval = setInterval(() => void tick(), minutes * 60000);
    return () => {
      mounted = false;
      clearTimeout(first);
      clearInterval(interval);
      void stop.then((fn) => fn());
    };
  }, [enabled, minutes, threshold, autoAllowed, query]);
}

export function ClaudeRotationSettings() {
  const p = useSyncExternalStore(subscribe, snapshot);
  const { manualOnly } = useQuotaPolicy();
  return (
    <div className="mt-3 space-y-2 rounded-lg border border-border p-3 text-xs">
      <div className="flex flex-wrap items-center gap-3">
        <label className="flex items-center gap-2 font-medium">
          <input
            type="checkbox"
            checked={p.enabled}
            onChange={(e) => configure({ enabled: e.target.checked })}
          />
          Claude 订阅自动切换
        </label>
        <label>
          已用额度{" "}
          <select
            className="rounded border bg-background px-1"
            value={p.threshold}
            onChange={(e) => configure({ threshold: Number(e.target.value) })}
          >
            {[80, 90, 95, 100].map((n) => (
              <option key={n} value={n}>
                {n}%
              </option>
            ))}
          </select>
        </label>
        <label>
          检查间隔{" "}
          <select
            className="rounded border bg-background px-1"
            value={p.minutes}
            onChange={(e) => configure({ minutes: Number(e.target.value) })}
          >
            {[5, 10, 15, 30].map((n) => (
              <option key={n} value={n}>
                {n} 分钟
              </option>
            ))}
          </select>
        </label>
      </div>
      <p className="text-muted-foreground">
        仅限已绑定账号的官方直连卡。5 小时或 7
        天用量达到阈值时，优先选择剩余额度最多的账号。切换会影响默认登录及运行中的会话，Remote
        Control 会断开。
      </p>
      {p.enabled && (
        <p role="status">
          {manualOnly
            ? "已暂停，请开启自动查询额度"
            : p.last
              ? new Date(p.last.time).toLocaleTimeString() +
                " · " +
                messages[p.last.result]
              : "等待首次检查"}
        </p>
      )}
      {p.history.length > 0 && (
        <details>
          <summary className="cursor-pointer">最近切换记录（仅本机）</summary>
          {p.history.map((e) => (
            <p key={e.time}>
              {new Date(e.time).toLocaleString()} · {messages[e.result]}
            </p>
          ))}
        </details>
      )}
    </div>
  );
}
