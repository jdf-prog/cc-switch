import { QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, fireEvent } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { createTestQueryClient } from "../utils/testQueryClient";
import {
  ClaudeRotationSettings,
  useClaudeRotation,
} from "@/components/ClaudeRotation";

const mock = vi.hoisted(() => ({
  live: "a",
  mode: "direct",
  switched: vi.fn(),
  quota: vi.fn(),
  tick: () => {},
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (_: string, fn: () => void) => {
    mock.tick = fn;
    return () => {};
  },
}));
vi.mock("@/lib/query/quotaPolicy", () => ({
  useQuotaPolicy: () => ({ autoAllowed: true, manualOnly: false }),
}));
vi.mock("@/lib/query/subscription", () => ({
  invalidateClaudeOfficialLoginCaches: vi.fn(),
}));
vi.mock("@/lib/api/auth", () => ({
  authGetStatus: async () => ({
    accounts: ["a", "b", "bad"].map((id) => ({
      id,
      requires_reauth: id === "bad",
    })),
  }),
  getClaudeLoginSwitch: async () => ({ active: true, live: mock.live }),
}));
vi.mock("@/lib/api/proxy", () => ({
  proxyApi: {
    getAppMode: async () => ({
      mode: mock.mode,
      attached: false,
      directProviderId: mock.live + "-card",
    }),
  },
}));
vi.mock("@/lib/api/providers", () => ({
  providersApi: {
    getAll: async () =>
      ["a", "bad", "b"].map((id) => ({
        id: id + "-card",
        category: "official",
        settingsConfig: {},
        meta: {
          authBinding: {
            source: "managed_account",
            authProvider: "claude_official",
            accountId: id,
          },
        },
      })),
    switch: async (id: string, app: string) => {
      mock.switched(id, app);
      mock.live = "b";
    },
    updateTrayMenu: vi.fn(),
  },
}));
vi.mock("@/lib/api/subscription", () => ({
  subscriptionApi: {
    getClaudeAccountQuota: async (id: string) => {
      mock.quota(id);
      return {
        success: true,
        credentialStatus: "valid",
        queriedAt: Date.now(),
        tiers: [{ name: "five_hour", utilization: id === "a" ? 100 : 20 }],
      };
    },
  },
}));
function Harness() {
  useClaudeRotation();
  return <ClaudeRotationSettings />;
}
it("requires opt-in, ignores routing mode, skips revoked accounts and records verified switches without IDs", async () => {
  vi.useFakeTimers();
  const view = render(
    <QueryClientProvider client={createTestQueryClient()}>
      <Harness />
    </QueryClientProvider>,
  );
  try {
    const box = screen.getByRole("checkbox");
    expect(box).not.toBeChecked();
    mock.mode = "route";
    fireEvent.click(box);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    expect(mock.quota).not.toHaveBeenCalled();
    mock.mode = "direct";
    await act(async () => {
      vi.setSystemTime(Date.now() + 301000);
      mock.tick();
      mock.tick();
    });
    expect(mock.quota.mock.calls).toEqual([["a"], ["b"]]);
    expect(mock.switched.mock.calls).toEqual([["b-card", "claude"]]);
    const saved = localStorage.getItem("personal.claude.rotation.v1")!;
    expect(JSON.parse(saved).history[0].result).toBe("switched");
    expect(saved).not.toContain("b-card");
    fireEvent.click(box);
  } finally {
    view.unmount();
    vi.useRealTimers();
  }
});
