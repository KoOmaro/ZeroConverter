import { useCallback, useEffect, useRef, useState } from "react";
import type { QueueSummaryDto } from "./converterTypes";
import i18n from "../i18n";
import { navigationGateway } from "../platform/tauri/navigationGateway";
import {
  receiptGateway,
  type ActivityEntry,
  type NotificationPrefs,
  type Receipt,
  type ReceiptTone,
} from "../platform/tauri/receiptGateway";

export type { ActivityEntry, NotificationPrefs, Receipt, ReceiptTone };

export const NOTIFICATION_SOUNDS = [
  { id: "silver" },
  { id: "satin" },
  { id: "bloom" },
  { id: "felt" },
];

/** Desktop notification preferences, stored by the Rust side. */
export function useNotificationPrefs() {
  const [prefs, setPrefs] = useState<NotificationPrefs | null>(null);

  useEffect(() => {
    receiptGateway.prefs().then(setPrefs).catch(() => setPrefs(null));
  }, []);

  const update = useCallback(
    (change: Partial<NotificationPrefs>) => {
      if (!prefs) return;
      const next = { ...prefs, ...change };
      setPrefs(next);
      receiptGateway.setPrefs(next).catch(() => {});
    },
    [prefs],
  );

  const preview = useCallback(() => {
    receiptGateway.preview().catch(() => {});
  }, []);

  return { prefs, update, preview };
}

/** Asks for a card in the corner of the screen (shown only when enabled). */
export function notifyDesktop(receipt: Receipt) {
  receiptGateway.show(receipt).catch(() => {});
}

export const receiptPage = {
  current: receiptGateway.current,
  painted: receiptGateway.painted,
  setHover: receiptGateway.setHover,
  dismiss: receiptGateway.dismiss,
  openLog: receiptGateway.openLog,
  onShow: receiptGateway.onShow,
};

/**
 * Recent desktop notifications and background errors kept by the Rust side.
 * Tracks unread warnings/failures since the user last opened the Activity dialog.
 */
export function useActivityLog(open: boolean) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [lastSeenId, setLastSeenId] = useState<number>(0);

  const refresh = useCallback(() => {
    receiptGateway
      .activityList()
      .then((list) => setEntries(Array.isArray(list) ? list : []))
      .catch(() => {});
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    refresh();
    try {
      receiptGateway
        .onActivityUpdated(() => {
          if (!disposed) refresh();
        })
        .then((fn) => (disposed ? fn() : (unlisten = fn)))
        .catch(() => {});
    } catch {
      /* not running inside Tauri */
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refresh]);

  useEffect(() => {
    if (open && entries.length > 0) {
      setLastSeenId((prev) => Math.max(prev, entries[0].id));
    }
  }, [open, entries]);

  const clear = useCallback(() => {
    receiptGateway
      .activityClear()
      .then(() => setEntries([]))
      .catch(() => {});
  }, []);

  const unreadIssues = entries.filter(
    (e) => e.id > lastSeenId && (e.tone === "warning" || e.tone === "failure"),
  );
  const unreadTone: "failure" | "warning" | null = unreadIssues.some((e) => e.tone === "failure")
    ? "failure"
    : unreadIssues.length > 0
      ? "warning"
      : null;

  return { entries, unreadCount: unreadIssues.length, unreadTone, clear, refresh };
}

/** Opens the Activity dialog when the user clicks a desktop notification card. */
export function useActivityRequests(open: () => void) {
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    navigationGateway
      .takeActivityRequest()
      .then((wanted) => wanted && !disposed && open())
      .catch(() => {});
    try {
      navigationGateway
        .onOpenActivity(() => {
          navigationGateway.takeActivityRequest().catch(() => {});
          open();
        })
        .then((fn) => (disposed ? fn() : (unlisten = fn)))
        .catch(() => {});
    } catch {
      /* not running inside Tauri */
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open]);
}

/**
 * When a batch finishes while ZeroConverter is in the background, show a
 * desktop card: the artist does not have to keep checking the window.
 */
export function useBatchCompletionNotice(summary: QueueSummaryDto | null) {
  // Terminal jobs stay in the queue until it is cleared. Keep the last
  // settled counts, even if the first active snapshot already has results.
  const run = useRef({ active: false, before: summary });
  useEffect(() => {
    if (!summary) return;
    if (summary.status === "Active" || summary.status === "Draining" || summary.queued > 0) {
      run.current.active = true;
      run.current.before ??= summary;
      return;
    }
    const { active, before } = run.current;
    run.current = { active: false, before: summary };
    if (!active || !before || summary.status !== "Completed" || document.hasFocus()) return;
    const completed = summary.completed - before.completed;
    const failed = summary.failed - before.failed;
    const cancelled = summary.cancelled - before.cancelled;
    if (completed + failed === 0) return;
    notifyDesktop({
      tone: completed === 0 ? "failure" : failed || cancelled ? "warning" : "success",
      title: failed === 0
        ? i18n.t("notice.allDone", { count: completed })
        : completed === 0
          ? i18n.t("notice.allFailed", { count: failed })
          : i18n.t("notice.someFailed", { done: completed, failed }),
      body: cancelled
        ? `${i18n.t("status.cancelled")}: ${cancelled}`
        : i18n.t(failed ? "notice.failedBody" : "notice.allDoneBody"),
    });
  }, [summary]);
}
