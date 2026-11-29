import { describe, expect, it } from "vitest";

import type { LocaleKey } from "../i18n/keys";
import {
  dashboardFreshness,
  formatDashboardFreshness,
} from "./dashboardFreshness";

const t = (key: LocaleKey) => key;
const NOW = Date.parse("2026-07-21T12:00:00Z");

function row(
  updatedAt: string,
  extra: { error?: string | null; staleError?: string | null } = {},
) {
  return { updatedAt, error: null, staleError: null, ...extra };
}

describe("dashboardFreshness", () => {
  it("reports the newest successful refresh", () => {
    const freshness = dashboardFreshness([
      row("2026-07-21T11:50:00Z"),
      row("2026-07-21T11:59:30Z"),
    ]);

    expect(freshness).toEqual({
      kind: "updated",
      updatedMs: Date.parse("2026-07-21T11:59:30Z"),
    });
    expect(formatDashboardFreshness(freshness, t, NOW)).toBe("UpdatedJustNow");
  });

  it("does not say updated when every provider just failed", () => {
    // Error rows are stamped with the time of the failure, which is "now".
    const freshness = dashboardFreshness([
      row("2026-07-21T11:59:58Z", { error: "Timeout" }),
      row("2026-07-21T11:59:59Z", { error: "Not signed in" }),
    ]);

    expect(freshness).toEqual({ kind: "failed", lastGoodMs: null });
    expect(formatDashboardFreshness(freshness, t, NOW)).toBe(
      "ProviderLastFetchFailed",
    );
  });

  it("ignores a failed provider's timestamp next to a healthy one", () => {
    const freshness = dashboardFreshness([
      row("2026-07-21T11:40:00Z"),
      row("2026-07-21T11:59:59Z", { error: "Timeout" }),
    ]);

    expect(freshness).toEqual({
      kind: "updated",
      updatedMs: Date.parse("2026-07-21T11:40:00Z"),
    });
    expect(formatDashboardFreshness(freshness, t, NOW)).toBe(
      "UpdatedMinutesAgo".replace("{}", "20"),
    );
  });

  it("reports the failure and the age of the readings still shown", () => {
    const freshness = dashboardFreshness([
      row("2026-07-21T11:30:00Z", { staleError: "Timeout" }),
      row("2026-07-21T11:45:00Z", { staleError: "HTTP 429" }),
      row("2026-07-21T11:59:59Z", { error: "Not signed in" }),
    ]);

    expect(freshness).toEqual({
      kind: "failed",
      lastGoodMs: Date.parse("2026-07-21T11:45:00Z"),
    });
    expect(formatDashboardFreshness(freshness, t, NOW)).toBe(
      "ProviderLastFetchFailed · UpdatedMinutesAgo",
    );
  });

  it("does not pair a failure with 'updated just now'", () => {
    const freshness = dashboardFreshness([
      row("2026-07-21T11:59:40Z", { staleError: "Timeout" }),
    ]);

    expect(formatDashboardFreshness(freshness, t, NOW)).toBe(
      "ProviderLastFetchFailed",
    );
  });

  it("does not count a kept reading as a fresh update", () => {
    const freshness = dashboardFreshness([
      row("2026-07-21T11:00:00Z"),
      row("2026-07-21T11:58:00Z", { staleError: "Timeout" }),
    ]);

    expect(freshness).toEqual({
      kind: "updated",
      updatedMs: Date.parse("2026-07-21T11:00:00Z"),
    });
  });

  it("says never updated before the first fetch", () => {
    expect(dashboardFreshness([])).toEqual({ kind: "never" });
    expect(formatDashboardFreshness({ kind: "never" }, t, NOW)).toBe(
      "NeverUpdated",
    );
    // A healthy row with no usable timestamp is not a failure.
    expect(dashboardFreshness([row("")])).toEqual({ kind: "never" });
  });
});
