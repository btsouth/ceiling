import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SettingsSnapshot, TaskbarWidgetStatus } from "../types/bridge";
import FloatBarSettingsSection from "./SettingsSection";

vi.mock("../hooks/useLocale", () => ({
  useLocale: () => ({
    t: (key: string) =>
      (
        {
          TaskbarWidgetShownOnOne: "Shown on 1 taskbar.",
          TaskbarWidgetShownOnMany: "Shown on {} taskbars.",
          TaskbarWidgetNoFit: "Hidden: no free space on the taskbar.",
          TaskbarWidgetWaitingLandmarks:
            "Waiting for taskbar landmarks (Start button not found). A taskbar mod may be interfering.",
          TaskbarWidgetNoProviders: "No enabled providers to show.",
          StripShowProvider: "Show {} on taskbar strip",
          StripMoveUp: "Move {} up",
          StripMoveDown: "Move {} down",
          StripTaskbarAccount: "Taskbar account for {}",
        } as Record<string, string>
      )[key] ?? key,
  }),
}));

const getDirectoryAccounts = vi.fn();
const getTaskbarWidgetStatus = vi.fn();
vi.mock("../lib/tauri", () => ({
  getDirectoryAccounts: () => getDirectoryAccounts(),
  getTaskbarWidgetStatus: () => getTaskbarWidgetStatus(),
}));

const statusListeners = vi.hoisted(() => [] as Array<() => void>);
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((event: string, handler: () => void) => {
    if (event === "taskbar-widget-status-changed") statusListeners.push(handler);
    return Promise.resolve(() => {});
  }),
}));

const settings = {
  floatBarEnabled: true,
  taskbarWidgetEnabled: true,
  taskbarWidgetAllMonitors: false,
  floatBarOpacity: 90,
  floatBarScale: 100,
  floatBarOrientation: "horizontal",
  floatBarStyle: "floating",
  taskbarWidgetOpenOnHover: true,
  floatBarDensity: "standard",
  floatBarInformationMode: "exact",
  floatBarSelectionMode: "pinned",
  floatBarForegroundDetection: true,
  floatBarContrast: "auto",
  floatBarShowCost: false,
  floatBarShowResetInline: false,
  floatBarDarkText: false,
  floatBarClickThrough: false,
  floatBarProviderIds: [],
    taskbarAccountByProvider: {},
  enabledProviders: ["codex", "claude", "cursor", "grok"],
  providerOrder: ["codex", "claude", "cursor", "grok"],
} as unknown as SettingsSnapshot;

describe("FloatBar settings", () => {
  beforeEach(() => {
    getDirectoryAccounts.mockResolvedValue([]);
    getTaskbarWidgetStatus.mockResolvedValue({ kind: "active", taskbars: 1 });
    statusListeners.length = 0;
  });

  it("does not offer the legacy API-equivalent cost toggle", () => {
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={vi.fn()} />,
    );

    expect(screen.queryByText("FloatBarShowCost")).not.toBeInTheDocument();
  });

  it("shows independent taskbar and floating bar controls", () => {
    render(
      <FloatBarSettingsSection
        settings={settings}
        saving={false}
        set={vi.fn()}
      />,
    );

    expect(screen.getByText("TaskbarUsageTitle")).toBeInTheDocument();
    expect(screen.getByText("ShowTaskbarUsage")).toBeInTheDocument();
    expect(screen.getByText("FloatingBarTitle")).toBeInTheDocument();
    expect(screen.getByText("ShowFloatingBar")).toBeInTheDocument();
    expect(screen.getByText("OpenOnHover")).toBeInTheDocument();
    expect(screen.getByText("ShowOnAllMonitors")).toBeInTheDocument();
    expect(screen.getByText("FloatBarOrientation")).toBeInTheDocument();
    expect(screen.getByText("FloatBarDensity")).toBeInTheDocument();
    expect(screen.queryByText("Placement")).not.toBeInTheDocument();
  });

  it("persists the taskbar hover preference", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection
        settings={settings}
        saving={false}
        set={set}
      />,
    );

    fireEvent.click(screen.getByRole("checkbox", { name: "OpenOnHover" }));
    expect(set).toHaveBeenCalledWith({ taskbarWidgetOpenOnHover: false });
  });

  it("toggles the taskbar without changing the floating bar", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={set} />,
    );

    fireEvent.click(screen.getByRole("checkbox", { name: "ShowTaskbarUsage" }));
    expect(set).toHaveBeenCalledWith({ taskbarWidgetEnabled: false });
    expect(set).not.toHaveBeenCalledWith(expect.objectContaining({ floatBarEnabled: false }));
  });

  it("lists enabled providers for the taskbar strip and can pin a custom order", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={set} />,
    );

    expect(screen.getByText("StripProvidersTitle")).toBeInTheDocument();
    expect(
      screen.getByRole("checkbox", { name: "Show Grok on taskbar strip" }),
    ).toBeChecked();

    fireEvent.click(
      screen.getByRole("button", { name: "Move Grok up" }),
    );
    expect(set).toHaveBeenCalledWith({
      floatBarProviderIds: ["codex", "claude", "grok", "cursor"],
    });
  });

  it("keeps the strip provider controls usable for a floating-bar-only setup", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection
        settings={{ ...settings, taskbarWidgetEnabled: false, floatBarEnabled: true }}
        saving={false}
        set={set}
      />,
    );

    const grok = screen.getByRole("checkbox", { name: "Show Grok on taskbar strip" });
    expect(grok).toBeEnabled();
    expect(screen.getByRole("checkbox", { name: "ShowResetTimeInline" })).toBeEnabled();

    fireEvent.click(grok);
    expect(set).toHaveBeenCalledWith({
      floatBarProviderIds: ["codex", "claude", "cursor"],
    });
  });

  it("disables the strip provider controls when neither strip surface is on", () => {
    render(
      <FloatBarSettingsSection
        settings={{ ...settings, taskbarWidgetEnabled: false, floatBarEnabled: false }}
        saving={false}
        set={vi.fn()}
      />,
    );

    expect(
      screen.getByRole("checkbox", { name: "Show Grok on taskbar strip" }),
    ).toBeDisabled();
    expect(screen.getByRole("checkbox", { name: "ShowResetTimeInline" })).toBeDisabled();
  });

  it("restores automatic strip order", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection
        settings={{
          ...settings,
          floatBarProviderIds: ["grok", "cursor"],
        }}
        saving={false}
        set={set}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "StripUseAutomaticOrder" }));
    expect(set).toHaveBeenCalledWith({ floatBarProviderIds: [] });
  });

  it("does not uncheck the last remaining strip provider", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection
        settings={{
          ...settings,
          floatBarProviderIds: ["grok"],
        }}
        saving={false}
        set={set}
      />,
    );

    const checkbox = screen.getByRole("checkbox", {
      name: "Show Grok on taskbar strip",
    });
    expect(checkbox).toBeChecked();
    expect(checkbox).toBeDisabled();
    fireEvent.click(checkbox);
    expect(set).not.toHaveBeenCalled();
    const hint = screen.getByText("StripKeepAtLeastOne");
    expect(hint).toBeInTheDocument();
    // The lock has to explain itself to a screen reader too, not only on screen.
    expect(checkbox).toHaveAttribute("aria-describedby", hint.id);
  });

  /// Automatic order with one enabled provider also lands on a single strip
  /// entry, but there are no choices to restore and the button that would
  /// restore them is hidden, so the custom-mode copy would be a dead end.
  it("explains the locked checkbox without offering automatic order twice", () => {
    render(
      <FloatBarSettingsSection
        settings={{
          ...settings,
          floatBarProviderIds: [],
          enabledProviders: ["grok"],
          providerOrder: ["grok"],
        }}
        saving={false}
        set={vi.fn()}
      />,
    );

    expect(
      screen.queryByRole("button", { name: "StripUseAutomaticOrder" }),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("StripKeepAtLeastOne")).not.toBeInTheDocument();
    const hint = screen.getByText("StripAlwaysOneProvider");
    const checkbox = screen.getByRole("checkbox", {
      name: "Show Grok on taskbar strip",
    });
    expect(checkbox).toBeDisabled();
    expect(checkbox).toHaveAttribute("aria-describedby", hint.id);
  });

  it("persists floating-bar provider selection mode", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={set} />,
    );

    fireEvent.click(screen.getByText("SelectionModePinned"));
    fireEvent.click(screen.getByRole("option", { name: "SelectionModeActive" }));
    expect(set).toHaveBeenCalledWith({ floatBarSelectionMode: "active" });
    expect(
      screen.getByRole("checkbox", { name: "WatchFocusedApp" }),
    ).toBeDisabled();
  });

  it("lets the user turn off foreground detection in an active mode", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection
        settings={{ ...settings, floatBarSelectionMode: "active" }}
        saving={false}
        set={set}
      />,
    );

    fireEvent.click(screen.getByRole("checkbox", { name: "WatchFocusedApp" }));
    expect(set).toHaveBeenCalledWith({ floatBarForegroundDetection: false });
  });

  it("persists the all-monitors preference independently", () => {
    const set = vi.fn();
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={set} />,
    );

    fireEvent.click(screen.getByRole("checkbox", { name: "ShowOnAllMonitors" }));
    expect(set).toHaveBeenCalledWith({ taskbarWidgetAllMonitors: true });
  });

  it("lets multi-account Codex pin which seat the strip shows", async () => {
    getDirectoryAccounts.mockResolvedValue([
      {
        providerId: "codex",
        displayName: "Codex",
        envVar: "CODEX_HOME",
        activeIndex: 0,
        followingCli: false,
        ambientDir: "C:\\codex",
        accounts: [
          {
            id: "personal-id",
            label: "Personal",
            configDir: "C:\\codex-personal",
            tint: null,
            isActive: true,
            signedIn: true,
            email: "me@home.test",
            organization: null,
            plan: "plus",
            addedAt: "Jan 1, 2026",
            lastUsed: null,
          },
          {
            id: "work-id",
            label: "Work",
            configDir: "C:\\codex-work",
            tint: null,
            isActive: false,
            signedIn: true,
            email: "me@job.test",
            organization: null,
            plan: "team",
            addedAt: "Jan 1, 2026",
            lastUsed: null,
          },
        ],
      },
    ]);
    const set = vi.fn();
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={set} />,
    );

    const select = await screen.findByRole("combobox", {
      name: "Taskbar account for Codex",
    });
    fireEvent.change(select, { target: { value: "work-id" } });
    expect(set).toHaveBeenCalledWith({
      taskbarAccountByProvider: { codex: "work-id" },
    });
  });

  it("lets a floating-bar-only user pin which seat the bar shows", async () => {
    getDirectoryAccounts.mockResolvedValue([
      {
        providerId: "codex",
        displayName: "Codex",
        envVar: "CODEX_HOME",
        activeIndex: 0,
        followingCli: false,
        ambientDir: "C:\\codex",
        accounts: ["personal", "work"].map((name, index) => ({
          id: `${name}-id`,
          label: name,
          configDir: `C:\\codex-${name}`,
          tint: null,
          isActive: index === 0,
          signedIn: true,
          email: `${name}@example.test`,
          organization: null,
          plan: "plus",
          addedAt: "Jan 1, 2026",
          lastUsed: null,
        })),
      },
    ]);
    render(
      <FloatBarSettingsSection
        settings={{ ...settings, taskbarWidgetEnabled: false, floatBarEnabled: true }}
        saving={false}
        set={vi.fn()}
      />,
    );

    expect(
      await screen.findByRole("combobox", { name: "Taskbar account for Codex" }),
    ).toBeEnabled();
  });

  it("does not show an account picker for single-account providers", async () => {
    getDirectoryAccounts.mockResolvedValue([
      {
        providerId: "codex",
        displayName: "Codex",
        envVar: "CODEX_HOME",
        activeIndex: 0,
        followingCli: false,
        ambientDir: "C:\\codex",
        accounts: [
          {
            id: "only",
            label: "Only",
            configDir: "C:\\codex",
            tint: null,
            isActive: true,
            signedIn: true,
            email: null,
            organization: null,
            plan: null,
            addedAt: "Jan 1, 2026",
            lastUsed: null,
          },
        ],
      },
    ]);
    render(
      <FloatBarSettingsSection
        settings={settings}
        saving={false}
        set={vi.fn()}
      />,
    );
    await waitFor(() => expect(getDirectoryAccounts).toHaveBeenCalled());
    expect(
      screen.queryByRole("combobox", { name: /Taskbar account/ }),
    ).not.toBeInTheDocument();
  });

  it("shows how many taskbars the widget is active on", async () => {
    getTaskbarWidgetStatus.mockResolvedValue({ kind: "active", taskbars: 2 });
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={vi.fn()} />,
    );

    expect(await screen.findByRole("status")).toHaveTextContent(
      "Shown on 2 taskbars.",
    );
  });

  it.each<[TaskbarWidgetStatus, string]>([
    [
      { kind: "noFit" },
      "Hidden: no free space on the taskbar.",
    ],
    [
      { kind: "waitingLandmarks" },
      "Waiting for taskbar landmarks (Start button not found). A taskbar mod may be interfering.",
    ],
    [{ kind: "noProviders" }, "No enabled providers to show."],
  ])("surfaces the %o status as a status row", async (status, text) => {
    getTaskbarWidgetStatus.mockResolvedValue(status);
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={vi.fn()} />,
    );

    expect(await screen.findByRole("status")).toHaveTextContent(text);
  });

  it("ignores a stale status read that resolves after a newer one", async () => {
    let resolveFirst!: (status: TaskbarWidgetStatus) => void;
    let resolveSecond!: (status: TaskbarWidgetStatus) => void;
    getTaskbarWidgetStatus.mockClear();
    getTaskbarWidgetStatus
      .mockReturnValueOnce(
        new Promise<TaskbarWidgetStatus>((resolve) => {
          resolveFirst = resolve;
        }),
      )
      .mockReturnValueOnce(
        new Promise<TaskbarWidgetStatus>((resolve) => {
          resolveSecond = resolve;
        }),
      );
    render(
      <FloatBarSettingsSection settings={settings} saving={false} set={vi.fn()} />,
    );

    await waitFor(() => expect(statusListeners.length).toBeGreaterThan(0));
    statusListeners[0]();
    await waitFor(() => expect(getTaskbarWidgetStatus).toHaveBeenCalledTimes(2));

    resolveSecond({ kind: "noFit" });
    expect(await screen.findByRole("status")).toHaveTextContent(
      "Hidden: no free space on the taskbar.",
    );

    resolveFirst({ kind: "active", taskbars: 3 });
    await act(async () => {});
    expect(screen.getByRole("status")).toHaveTextContent(
      "Hidden: no free space on the taskbar.",
    );
  });

  it("hides the status row when the native widget is disabled or unavailable", async () => {
    for (const status of [{ kind: "disabled" }, { kind: "unavailable" }] as const) {
      getTaskbarWidgetStatus.mockResolvedValue(status);
      const { unmount } = render(
        <FloatBarSettingsSection settings={settings} saving={false} set={vi.fn()} />,
      );

      await waitFor(() => expect(getTaskbarWidgetStatus).toHaveBeenCalled());
      expect(screen.queryByRole("status")).not.toBeInTheDocument();
      unmount();
    }
  });

  it("hides the status row when Show Taskbar Usage is off, even with an active status", async () => {
    getTaskbarWidgetStatus.mockResolvedValue({ kind: "active", taskbars: 1 });
    render(
      <FloatBarSettingsSection
        settings={{ ...settings, taskbarWidgetEnabled: false }}
        saving={false}
        set={vi.fn()}
      />,
    );

    await waitFor(() => expect(getTaskbarWidgetStatus).toHaveBeenCalled());
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});
