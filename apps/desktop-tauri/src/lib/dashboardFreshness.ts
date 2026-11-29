import type { LocaleKey } from "../i18n/keys";
import type { ProviderUsageSnapshot } from "../types/bridge";
import { formatRelativeUpdated } from "./relativeTime";

type FreshnessRow = Pick<
  ProviderUsageSnapshot,
  "updatedAt" | "error" | "staleError"
>;

export type DashboardFreshness =
  /** Nothing has been fetched yet. */
  | { kind: "never" }
  /** At least one provider's latest refresh succeeded. */
  | { kind: "updated"; updatedMs: number }
  /**
   * Every provider's latest refresh failed. `lastGoodMs` is the newest
   * reading still on screen, or null when there is none.
   */
  | { kind: "failed"; lastGoodMs: number | null };

function newestUpdatedMs(rows: FreshnessRow[]): number | null {
  let latest: number | null = null;
  for (const row of rows) {
    const ms = Date.parse(row.updatedAt);
    if (!Number.isNaN(ms) && (latest === null || ms > latest)) latest = ms;
  }
  return latest;
}

/**
 * What the dashboard status bar may claim about freshness.
 *
 * It used to take the newest `updatedAt` across every row. A failed fetch
 * stamps its error row with the time of the failure, so the bar read "Updated
 * just now" when every provider had just failed. Only a refresh that succeeded
 * counts as an update; a row that failed, or that still shows an earlier
 * reading after a failure, does not.
 */
export function dashboardFreshness(rows: FreshnessRow[]): DashboardFreshness {
  if (rows.length === 0) return { kind: "never" };
  const readable = rows.filter((row) => !row.error);
  const current = readable.filter((row) => !row.staleError);
  const currentMs = newestUpdatedMs(current);
  if (current.length > 0 && currentMs !== null) {
    return { kind: "updated", updatedMs: currentMs };
  }
  if (current.length > 0) return { kind: "never" };
  return { kind: "failed", lastGoodMs: newestUpdatedMs(readable) };
}

export function formatDashboardFreshness(
  freshness: DashboardFreshness,
  t: (key: LocaleKey) => string,
  nowMs: number = Date.now(),
): string {
  switch (freshness.kind) {
    case "never":
      return formatRelativeUpdated(null, t, nowMs);
    case "updated":
      return formatRelativeUpdated(freshness.updatedMs, t, nowMs);
    case "failed":
      // Under a minute the age reads "Updated just now", which would
      // contradict the failure it sits next to.
      return freshness.lastGoodMs === null ||
        nowMs - freshness.lastGoodMs < 60_000
        ? t("ProviderLastFetchFailed")
        : `${t("ProviderLastFetchFailed")} · ${formatRelativeUpdated(freshness.lastGoodMs, t, nowMs)}`;
  }
}
