import { useCallback, useEffect, useRef, useState } from "react";
import i18n from "../i18n";
import { converterGateway } from "../platform/tauri/converterGateway";
import { pickFolder } from "../platform/tauri/dialogGateway";
import { renameGateway } from "../platform/tauri/renameGateway";
import {
  watchFoldersGateway,
  type WatchFolderRuleDto,
  type WatchFolderRuleStatusDto,
} from "../platform/tauri/watchFoldersGateway";
import type { AppCapabilitiesDto } from "./converterTypes";
import { createLatestOnly } from "./latestOnly.mjs";
import type { OptionValues } from "./outputOptions.mjs";
import { SettingsManager } from "./settingsStore";
import {
  buildRuleOptions,
  inferTargetFromFolderPath,
  optionValuesFromRule,
  primaryFamilyForTarget,
} from "./watchFolderRules.mjs";

export type { WatchFolderRuleDto, WatchFolderRuleStatusDto };

/**
 * Live state and mutations for continuous auto-convert ("watch") folders.
 * When `active` is false (e.g. Settings dialog closed), background event/focus
 * subscriptions pause so background conversions cost zero renderer work.
 */
export function useWatchFolders(active = true) {
  const [enabled, setEnabledState] = useState<boolean | null>(null);
  const [folderBadges, setFolderBadgesState] = useState<boolean | null>(null);
  const [rules, setRules] = useState<WatchFolderRuleStatusDto[]>([]);
  const [capabilities, setCapabilities] = useState<AppCapabilitiesDto | null>(null);
  const [savedOptionDefaults, setSavedOptionDefaults] = useState<OptionValues>({});
  const [ffmpegAvailable, setFfmpegAvailable] = useState<boolean>(false);
  const [error, setError] = useState<string | null>(null);
  const statusGateRef = useRef(createLatestOnly());
  // Saves and removals of one rule run in the order they were made, so a
  // slow save can never land after that rule was removed.
  const ruleOpsRef = useRef(new Map<string, Promise<unknown>>());
  const inOrder = useCallback(<T>(id: string, op: () => Promise<T>): Promise<T> => {
    const ops = ruleOpsRef.current;
    const next = (ops.get(id) ?? Promise.resolve()).catch(() => {}).then(op);
    ops.set(id, next);
    const forget = () => {
      if (ops.get(id) === next) ops.delete(id);
    };
    next.then(forget, forget);
    return next;
  }, []);

  const refresh = useCallback(() => {
    const token = statusGateRef.current.begin();
    watchFoldersGateway
      .status()
      .then((s) => {
        if (!statusGateRef.current.isCurrent(token)) return;
        setEnabledState(s.enabled);
        setFolderBadgesState(s.folder_badges);
        setFfmpegAvailable(Boolean(s.ffmpeg_available));
        setRules(s.rules ?? []);
      })
      .catch(() => {
        if (!statusGateRef.current.isCurrent(token)) return;
        setEnabledState(null);
      });
  }, []);

  useEffect(() => {
    converterGateway
      .getAppCapabilities()
      .then(setCapabilities)
      .catch(() => {});
    SettingsManager.load()
      .then((s) => setSavedOptionDefaults(s.optionValues ?? {}))
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (!active) {
      statusGateRef.current.cancel();
      return;
    }
    refresh();
    window.addEventListener("focus", refresh);
    let unlisten: (() => void) | undefined;
    let disposed = false;
    watchFoldersGateway
      .onChanged(() => refresh())
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      statusGateRef.current.cancel();
      window.removeEventListener("focus", refresh);
      unlisten?.();
    };
  }, [active, refresh]);

  const onSaveError = useCallback(
    (e: unknown) => {
      setError(String(e));
      refresh();
    },
    [refresh],
  );

  const setEnabled = useCallback(
    (value: boolean) => {
      setEnabledState(value);
      watchFoldersGateway.setEnabled(value).then(() => {
        setError(null);
        refresh();
      }, onSaveError);
    },
    [onSaveError, refresh],
  );

  const setFolderBadges = useCallback(
    (value: boolean) => {
      setFolderBadgesState(value);
      watchFoldersGateway.setBadges(value).then(() => {
        setError(null);
        refresh();
      }, onSaveError);
    },
    [onSaveError, refresh],
  );

  const addFolder = useCallback(async () => {
    setError(null);
    const picked = await pickFolder(i18n.t("autoConvert.pickFolder"));
    if (!picked) return;
    try {
      const [appSettings, renameStatus] = await Promise.all([
        SettingsManager.load().catch(() => null),
        renameGateway.status().catch(() => null),
      ]);
      const target = inferTargetFromFolderPath(picked, capabilities, "webp");
      const primary = primaryFamilyForTarget(capabilities, target);
      const specs = primary?.descriptor.options ?? [];
      const seededValues = optionValuesFromRule(
        specs,
        primary?.family ?? "image",
        target,
        {},
        appSettings?.optionValues ?? savedOptionDefaults,
      );
      const built = buildRuleOptions(
        specs,
        seededValues,
        primary?.family ?? "image",
        target,
      );
      const recycleDefault = renameStatus
        ? !renameStatus.keep_original
        : Boolean(appSettings?.recycleOriginal);
      await watchFoldersGateway.saveRule(
        {
          id: "",
          enabled: true,
          path: picked,
          target_format: target,
          recycle_original: recycleDefault,
          overwrite: Boolean(appSettings?.overwrite),
          allow_large: false,
          options: built.ok ? built.options : {},
        },
        false,
      );
      setError(null);
      refresh();
    } catch (e) {
      setError(String(e));
      refresh();
    }
  }, [capabilities, refresh, savedOptionDefaults]);

  const saveRule = useCallback(
    async (rule: WatchFolderRuleDto, convertExisting = false) => {
      setRules((prev) =>
        prev.map((item) => (item.id === rule.id ? { ...item, ...rule } : item)),
      );
      try {
        await inOrder(rule.id, () => watchFoldersGateway.saveRule(rule, convertExisting));
        setError(null);
        refresh();
      } catch (e) {
        onSaveError(e);
      }
    },
    [inOrder, onSaveError, refresh],
  );

  const removeRule = useCallback(
    (id: string) => {
      setRules((prev) => prev.filter((r) => r.id !== id));
      inOrder(id, () => watchFoldersGateway.removeRule(id)).then(() => {
        setError(null);
        refresh();
      }, onSaveError);
    },
    [inOrder, onSaveError, refresh],
  );

  const openFolder = useCallback(
    (id: string) => {
      watchFoldersGateway.openFolder(id).catch(onSaveError);
    },
    [onSaveError],
  );

  const scanNow = useCallback(
    async (id: string): Promise<boolean> => {
      try {
        await watchFoldersGateway.scanNow(id);
        setError(null);
        return true;
      } catch (e) {
        onSaveError(e);
        return false;
      }
    },
    [onSaveError],
  );

  return {
    enabled,
    setEnabled,
    folderBadges,
    setFolderBadges,
    rules,
    capabilities,
    savedOptionDefaults,
    ffmpegAvailable,
    addFolder,
    saveRule,
    removeRule,
    openFolder,
    scanNow,
    error,
  };
}
