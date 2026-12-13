import type { ClaudeAccountQuota } from "@/types/subscription";

export type Card = { id: string; account: string };
export type Pool = { current: Card; others: Card[] };
export interface RotationIO {
  pool(): Promise<Pool | null>;
  quota(account: string): Promise<ClaudeAccountQuota>;
  switchTo(id: string): Promise<void>;
  active(): boolean;
}

// Rank by the tighter of the two shared limits. Model-specific limits
// do not prevent the user from using other models on the same plan.
export function pressure(q: ClaudeAccountQuota, now = Date.now()) {
  if (
    !q.success ||
    q.credentialStatus !== "valid" ||
    q.error ||
    !q.queriedAt ||
    q.queriedAt > now + 5000 ||
    now - q.queriedAt > 300000
  )
    return null;
  const windows = q.tiers.filter((t) =>
    ["five_hour", "seven_day"].includes(t.name),
  );
  if (
    !windows.length ||
    windows.some(
      (t) =>
        !Number.isFinite(t.utilization) ||
        t.utilization < 0 ||
        t.utilization > 100 ||
        (t.resetsAt != null && !(Date.parse(t.resetsAt) > now)),
    )
  )
    return null;
  return Math.max(...windows.map((t) => t.utilization));
}

export async function rotate(io: RotationIO, threshold: number) {
  const start = await io.pool();
  if (!start || !io.active()) return "inactive";
  const { current, others } = start;
  const initial = await io.quota(current.account);
  const used = pressure(initial);
  if (used === null) return "unknown";
  if (used < threshold) return "healthy";
  const seen = new Set([current.account]);
  const options: { card: Card; quota: ClaudeAccountQuota; score: number }[] =
    [];
  for (const card of others) {
    if (!io.active()) return "changed";
    if (seen.has(card.account)) continue;
    seen.add(card.account);
    try {
      const quota = await io.quota(card.account);
      const score = pressure(quota);
      if (score !== null && score < threshold)
        options.push({ card, quota, score });
    } catch {
      /* No fallback to an account with unknown availability. */
    }
  }
  if (!options.length) return "none";
  const latest = await io.pool();
  if (
    !latest ||
    latest.current.id !== current.id ||
    latest.current.account !== current.account ||
    !io.active() ||
    pressure(initial) === null
  )
    return "changed";
  const best = options
    .sort((a, b) => a.score - b.score)
    .find(
      ({ card, quota }) =>
        pressure(quota) !== null &&
        latest.others.some(
          (c) => c.id === card.id && c.account === card.account,
        ),
    );
  if (!best) return "changed";
  await io.switchTo(best.card.id);
  const after = await io.pool();
  return after?.current.id === best.card.id &&
    after.current.account === best.card.account
    ? "switched"
    : "unverified";
}
