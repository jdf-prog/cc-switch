import { expect, it, vi } from "vitest";
import { rotate, pressure, type Pool } from "./claudeRotation";
import type { ClaudeAccountQuota } from "@/types/subscription";
function quota(five: number, week = 0): ClaudeAccountQuota {
  return {
    tool: "claude",
    success: true,
    credentialStatus: "valid",
    credentialMessage: null,
    error: null,
    queriedAt: Date.now(),
    extraUsage: null,
    tiers: [
      { name: "five_hour", utilization: five, resetsAt: null },
      { name: "seven_day", utilization: week, resetsAt: null },
    ],
  };
}
function fixture() {
  const cards = ["a", "b", "c"].map((account) => ({
    account,
    id: account + "-id",
  }));
  const start: Pool = {
    current: cards[0],
    others: [cards[0], cards[1], cards[1], cards[2]],
  };
  let current = start;
  const values: Record<string, ClaudeAccountQuota> = {
    a: quota(0, 100),
    b: quota(10, 81),
    c: quota(35, 50),
  };
  const io = {
    active: () => true,
    pool: vi.fn(async (): Promise<Pool | null> => current),
    quota: vi.fn(async (key: string) => values[key]),
    switchTo: vi.fn(async (id: string) => {
      current = { current: cards.find((c) => c.id === id)!, others: [] };
    }),
  };
  return { io, values, start };
}
it("ranks by bottleneck and deduplicates cards", async () => {
  const { io } = fixture();
  expect(await rotate(io, 100)).toBe("switched");
  expect(io.switchTo).toHaveBeenCalledWith("c-id");
  expect(io.quota).toHaveBeenCalledTimes(3);
});
it("checks no backups while healthy", async () => {
  const { io, values } = fixture();
  values.a = quota(99);
  expect(await rotate(io, 100)).toBe("healthy");
  expect(io.quota).toHaveBeenCalledTimes(1);
});
it("uses the configured hourly threshold and skips rejected queries", async () => {
  const { io, values } = fixture();
  values.a = quota(90);
  io.quota.mockResolvedValueOnce(values.a).mockRejectedValueOnce(new Error());
  expect(await rotate(io, 90)).toBe("switched");
  expect(io.switchTo).toHaveBeenCalledWith("c-id");
});
it("never switches on failed, stale or already reset data", () => {
  const q = quota(100);
  for (const bad of [
    { queriedAt: Date.now() - 400000 },
    { success: false },
    { credentialStatus: "expired" as const },
    { tiers: [] },
    { tiers: [{ ...q.tiers[0], resetsAt: new Date(0).toISOString() }] },
    { tiers: [{ ...q.tiers[0], name: "seven_day_opus" }] },
  ])
    expect(pressure({ ...q, ...bad })).toBeNull();
});
it("rejects exhausted or expired backups", async () => {
  const { io, values } = fixture();
  values.c = quota(100);
  values.b.credentialStatus = "expired";
  expect(await rotate(io, 100)).toBe("none");
  expect(io.switchTo).not.toHaveBeenCalled();
});
it("respects a manual switch while checking", async () => {
  const { io, start } = fixture();
  io.pool.mockResolvedValueOnce(start).mockResolvedValueOnce(null);
  expect(await rotate(io, 100)).toBe("changed");
  expect(io.switchTo).not.toHaveBeenCalled();
});
it("does not claim success when the login did not change", async () => {
  const { io } = fixture();
  io.switchTo.mockResolvedValue(undefined);
  expect(await rotate(io, 100)).toBe("unverified");
});
it("stops when disabled during a check", async () => {
  const { io } = fixture();
  io.active = vi.fn().mockReturnValueOnce(true).mockReturnValue(false);
  expect(await rotate(io, 100)).toBe("changed");
  expect(io.switchTo).not.toHaveBeenCalled();
});
