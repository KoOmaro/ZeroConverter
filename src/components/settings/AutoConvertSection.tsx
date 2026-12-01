import React, { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertTriangle,
  Folder,
  FolderOpen,
  FolderPlus,
  RefreshCw,
  SlidersHorizontal,
  X,
} from "lucide-react";
import type { OptionSpecDto, OptionValue } from "../../application/converterTypes";
import {
  draftKey,
  liveDrafts,
  withValue,
  type DraftError,
  type OptionValues,
} from "../../application/outputOptions.mjs";
import {
  applyIcoFit256,
  buildRuleOptions,
  folderBaseName,
  icoNeedsFit256,
  optionValuesFromRule,
  primaryFamilyForTarget,
  writableTargetsByFamily,
  type WritableFamilyGroup,
} from "../../application/watchFolderRules.mjs";
import {
  useWatchFolders,
  type WatchFolderRuleDto,
  type WatchFolderRuleStatusDto,
} from "../../application/watchFolders";
import { OptionFields, optionLabel } from "../options/OptionFields";

const SLIDER_SAVE_DEBOUNCE_MS = 220;

interface AutoConvertSectionProps {
  open?: boolean;
  onOpenVideo: () => void;
  SectionTitle: React.FC<{ children: React.ReactNode }>;
  Row: React.FC<{
    title: string;
    description?: string;
    control: React.ReactNode;
    htmlFor?: string;
    dimmed?: boolean;
  }>;
  Switch: React.FC<{
    id: string;
    checked: boolean;
    onChange: (v: boolean) => void;
    disabled?: boolean;
    ariaLabel?: string;
  }>;
}

export const AutoConvertSection: React.FC<AutoConvertSectionProps> = ({
  open = true,
  onOpenVideo,
  SectionTitle,
  Row,
  Switch,
}) => {
  const { t } = useTranslation();
  const watch = useWatchFolders(open);
  const groups = useMemo(
    () => writableTargetsByFamily(watch.capabilities),
    [watch.capabilities],
  );

  return (
    <section>
      <SectionTitle>{t("settings.autoConvertSection")}</SectionTitle>

      <Row
        htmlFor="set-auto-convert"
        title={t("autoConvert.masterTitle")}
        description={t("autoConvert.masterDesc")}
        control={
          <Switch
            id="set-auto-convert"
            checked={!!watch.enabled}
            disabled={watch.enabled === null}
            onChange={watch.setEnabled}
          />
        }
      />

      <Row
        htmlFor="set-folder-badges"
        title={t("autoConvert.badgeTitle")}
        description={t("autoConvert.badgeDesc")}
        dimmed={watch.enabled === false}
        control={
          <Switch
            id="set-folder-badges"
            checked={!!watch.folderBadges}
            disabled={watch.folderBadges === null}
            onChange={watch.setFolderBadges}
          />
        }
      />

      <div
        className={`mt-3 rounded-control border border-border-subtle bg-surface-2/50 px-3.5 py-2.5 text-[12px] leading-relaxed text-text-tertiary transition-opacity duration-150 ${
          watch.enabled === false ? "opacity-50" : ""
        }`}
      >
        <span className="font-medium text-text-secondary">
          {t("autoConvert.explorerTipTitle")}:{" "}
        </span>
        {t("autoConvert.explorerTipBody", {
          example: "Inbox.webp!",
          bang: "!",
        })}
      </div>

      <div
        className={`mt-5 transition-opacity duration-150 ${
          watch.enabled === false ? "opacity-60" : ""
        }`}
      >
        <div className="flex items-center justify-between gap-4">
          <h4 className="text-[13px] font-medium text-text-primary">
            {t("autoConvert.foldersTitle")}
          </h4>
          <button
            type="button"
            data-press
            className="zc-btn zc-btn-sm zc-btn-secondary shrink-0"
            onClick={watch.addFolder}
          >
            <FolderPlus size={14} strokeWidth={1.75} aria-hidden="true" />
            {t("settings.addFolder")}
          </button>
        </div>

        {watch.error && (
          <p className="mt-2 text-[12px] text-danger" role="alert">
            {watch.error}
          </p>
        )}

        {watch.rules.length === 0 ? (
          <div className="mt-3 rounded-panel border border-border-subtle bg-surface-2/30 px-4 py-5 text-center">
            <p className="text-[13px] font-medium text-text-secondary">
              {t("autoConvert.emptyTitle")}
            </p>
            <p className="mt-1 text-[12px] text-text-tertiary">
              {t("autoConvert.emptyBody", { example: "Inbox.webp!" })}
            </p>
          </div>
        ) : (
          <ul
            className="mt-3 flex flex-col gap-2.5"
            aria-label={t("autoConvert.foldersTitle")}
          >
            {watch.rules.map((item) => (
              <FolderRuleCard
                key={item.id}
                item={item}
                masterEnabled={!!watch.enabled}
                groups={groups}
                capabilities={watch.capabilities}
                savedDefaults={watch.savedOptionDefaults}
                ffmpegAvailable={watch.ffmpegAvailable}
                onSave={watch.saveRule}
                onRemove={watch.removeRule}
                onOpenFolder={watch.openFolder}
                onScanNow={watch.scanNow}
                onOpenVideo={onOpenVideo}
                Switch={Switch}
              />
            ))}
          </ul>
        )}
      </div>
    </section>
  );
};

interface FolderRuleCardProps {
  item: WatchFolderRuleStatusDto;
  masterEnabled: boolean;
  groups: WritableFamilyGroup[];
  capabilities: ReturnType<typeof useWatchFolders>["capabilities"];
  savedDefaults: OptionValues;
  ffmpegAvailable: boolean;
  onSave: (rule: WatchFolderRuleDto, convertExisting?: boolean) => Promise<void>;
  onRemove: (id: string) => void;
  onOpenFolder: (id: string) => void;
  onScanNow: (id: string) => Promise<boolean>;
  onOpenVideo: () => void;
  Switch: AutoConvertSectionProps["Switch"];
}

const FolderRuleCard: React.FC<FolderRuleCardProps> = ({
  item,
  masterEnabled,
  groups,
  capabilities,
  savedDefaults,
  ffmpegAvailable,
  onSave,
  onRemove,
  onOpenFolder,
  onScanNow,
  onOpenVideo,
  Switch,
}) => {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [localValues, setLocalValues] = useState<OptionValues | null>(null);
  const [drafts, setDrafts] = useState<ReadonlyMap<string, DraftError>>(new Map());
  const draftsRef = useRef<ReadonlyMap<string, DraftError>>(drafts);
  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingOptionsRef = useRef<Record<string, OptionValue> | null>(null);
  const scanTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latestRuleRef = useRef(item);
  latestRuleRef.current = item;
  const onSaveRef = useRef(onSave);
  onSaveRef.current = onSave;

  const name = folderBaseName(item.path);
  const primary = primaryFamilyForTarget(capabilities, item.target_format);
  const family = primary?.family ?? "image";
  const specs = primary?.descriptor.options ?? [];
  const optionsPanelId = `watch-panel-${item.id}`;

  // Existing persisted rules render strictly from `item.options` + engine defaults
  // (never `savedDefaults` from the main window) so UI and backend stay 1:1.
  const persistedValues = useMemo(
    () => optionValuesFromRule(specs, family, item.target_format, item.options),
    [specs, family, item.target_format, item.options],
  );
  const effectiveValues = localValues ?? persistedValues;

  const missingDimensions = useMemo(() => {
    const built = buildRuleOptions(specs, effectiveValues, family, item.target_format);
    return built.ok ? [] : built.missing;
  }, [specs, effectiveValues, family, item.target_format]);

  const showIcoFit256 = useMemo(
    () => icoNeedsFit256(specs, effectiveValues, family, item.target_format),
    [specs, effectiveValues, family, item.target_format],
  );

  const toPlainRule = (
    patch: Partial<WatchFolderRuleDto>,
    base: WatchFolderRuleStatusDto = item,
  ): WatchFolderRuleDto => ({
    id: base.id,
    enabled: base.enabled,
    path: base.path,
    dir_id: base.dir_id ?? null,
    target_format: base.target_format,
    recycle_original: base.recycle_original,
    overwrite: base.overwrite,
    allow_large: base.allow_large,
    options: base.options ?? {},
    ...patch,
  });

  const flushPendingSave = (commit: boolean) => {
    if (saveTimerRef.current !== null) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    const opts = pendingOptionsRef.current;
    pendingOptionsRef.current = null;
    if (commit && opts !== null) {
      void onSaveRef.current(toPlainRule({ options: opts }, latestRuleRef.current));
    }
  };

  useEffect(
    () => () => {
      flushPendingSave(true);
      if (scanTimerRef.current !== null) {
        clearTimeout(scanTimerRef.current);
        scanTimerRef.current = null;
      }
    },
    [],
  );

  const scheduleSaveOptions = (options: Record<string, OptionValue>) => {
    pendingOptionsRef.current = options;
    if (saveTimerRef.current !== null) {
      clearTimeout(saveTimerRef.current);
    }
    saveTimerRef.current = setTimeout(() => {
      saveTimerRef.current = null;
      const toSend = pendingOptionsRef.current;
      pendingOptionsRef.current = null;
      setLocalValues(null);
      if (toSend !== null) {
        void onSaveRef.current(toPlainRule({ options: toSend }, latestRuleRef.current));
      }
    }, SLIDER_SAVE_DEBOUNCE_MS);
  };

  const resetDrafts = () => {
    const empty = new Map<string, DraftError>();
    draftsRef.current = empty;
    setDrafts(empty);
  };

  const handleTargetChange = (nextTarget: string) => {
    flushPendingSave(false);
    const nextPrimary = primaryFamilyForTarget(capabilities, nextTarget);
    const nextFamily = nextPrimary?.family ?? "image";
    const nextSpecs = nextPrimary?.descriptor.options ?? [];
    const seeded = optionValuesFromRule(
      nextSpecs,
      nextFamily,
      nextTarget,
      item.options,
      savedDefaults,
    );
    const built = buildRuleOptions(nextSpecs, seeded, nextFamily, nextTarget);
    setLocalValues(null);
    resetDrafts();
    void onSave(
      toPlainRule({
        target_format: nextTarget,
        options: built.ok ? built.options : {},
      }),
    );
  };

  const handleOptionChange = (spec: OptionSpecDto, value: OptionValue) => {
    const nextValues = withValue(effectiveValues, spec, family, item.target_format, value);
    const pruned = liveDrafts(
      draftsRef.current,
      [{ family, target: item.target_format, specs }],
      nextValues,
    );
    if (pruned !== draftsRef.current) {
      draftsRef.current = pruned;
      setDrafts(pruned);
    }
    const built = buildRuleOptions(specs, nextValues, family, item.target_format);
    if (built.ok && pruned.size === 0) {
      if (spec.control === "slider") {
        setLocalValues(nextValues);
        scheduleSaveOptions(built.options);
      } else {
        flushPendingSave(false);
        setLocalValues(null);
        void onSave(toPlainRule({ options: built.options }));
      }
    } else {
      flushPendingSave(false);
      setLocalValues(nextValues);
    }
  };

  const handleDraftError = (spec: OptionSpecDto, draft: DraftError | null) => {
    const next = new Map(draftsRef.current);
    const k = draftKey(family, item.target_format, spec);
    if (draft) next.set(k, draft);
    else next.delete(k);
    draftsRef.current = next;
    setDrafts(next);
  };

  const handleFitIco256 = () => {
    flushPendingSave(false);
    const nextValues = applyIcoFit256(specs, effectiveValues, family, item.target_format);
    resetDrafts();
    setLocalValues(null);
    const built = buildRuleOptions(specs, nextValues, family, item.target_format);
    if (built.ok) {
      void onSave(toPlainRule({ options: built.options }));
    }
  };

  const familyGroupLabel = (fam: string) =>
    fam === "audio"
      ? t("dialog.familyFiles_audio")
      : fam === "video"
        ? t("dialog.familyFiles_video")
        : t("dialog.familyFiles_image");

  const active = masterEnabled && item.enabled && !item.missing_paused;
  const statusNode = item.missing_paused ? (
    <span className="text-[11px] font-medium text-warning">
      {t("autoConvert.statusMissing")}
    </span>
  ) : !item.enabled || !masterEnabled ? (
    <span className="text-[11px] text-text-tertiary">
      {t("autoConvert.statusPaused")}
    </span>
  ) : item.active_jobs > 0 ? (
    <span className="text-[11px] font-medium text-accent-strong">
      {t("autoConvert.statusConverting", { active: String(item.active_jobs) })}
    </span>
  ) : item.watching ? (
    <span className="text-[11px] text-accent-strong">
      {t("autoConvert.statusWatching")}
    </span>
  ) : (
    <span
      className="text-[11px] text-warning"
      title={t("autoConvert.notWatchedTitle")}
    >
      {t("settings.notWatched")}
    </span>
  );

  return (
    <li className="rounded-panel border border-border-subtle bg-surface-2/40 p-3.5 transition-colors duration-150">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <Folder
              size={15}
              strokeWidth={1.8}
              aria-hidden="true"
              className={active ? "shrink-0 text-accent-strong" : "shrink-0 text-text-tertiary"}
            />
            <span className="truncate text-[13px] font-semibold text-text-primary">
              {name}
            </span>
            {statusNode}
            {item.needs_ffmpeg && !ffmpegAvailable && (
              <button
                type="button"
                onClick={onOpenVideo}
                className="inline-flex items-center gap-1 rounded-control border border-border-subtle bg-surface-3 px-1.5 py-0.5 text-[11px] text-warning hover:border-border-strong"
              >
                <AlertTriangle size={11} strokeWidth={2} aria-hidden="true" />
                {t("autoConvert.needsFfmpeg")}
              </button>
            )}
          </div>
          <p
            className="mt-0.5 truncate font-mono text-[11px] text-text-tertiary"
            title={item.path}
            dir="ltr"
            style={{ textAlign: "start" }}
          >
            {item.path}
          </p>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <button
            type="button"
            data-press
            className="zc-btn zc-btn-sm zc-btn-secondary !h-7 !px-2 text-[12px]"
            onClick={() => onOpenFolder(item.id)}
            aria-label={t("autoConvert.showFolderLabel", { name })}
            title={t("autoConvert.showFolderLabel", { name })}
          >
            <FolderOpen size={13} strokeWidth={1.75} aria-hidden="true" />
            {t("autoConvert.showFolder")}
          </button>
          <Switch
            id={`watch-enable-${item.id}`}
            checked={item.enabled}
            ariaLabel={t("autoConvert.toggleFolder", { name })}
            onChange={(next) => {
              flushPendingSave(true);
              void onSave(toPlainRule({ enabled: next }));
            }}
          />
          <button
            type="button"
            data-press="icon"
            className="zc-icon-btn !h-7 !w-7"
            onClick={() => {
              flushPendingSave(false);
              onRemove(item.id);
            }}
            aria-label={t("autoConvert.removeFolder", { name })}
            title={t("autoConvert.removeFolder", { name })}
          >
            <X size={14} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>
      </div>

      <div className="mt-3 flex flex-wrap items-end gap-2.5 border-t border-border-layout pt-3">
        <div className="min-w-[116px] space-y-1">
          <label
            htmlFor={`watch-fmt-${item.id}`}
            className="block text-[11px] font-medium text-text-tertiary"
          >
            {t("autoConvert.targetLabel")}
          </label>
          <select
            id={`watch-fmt-${item.id}`}
            value={item.target_format}
            onChange={(e) => handleTargetChange(e.target.value)}
            className="zc-field !h-8 text-[12px] font-medium"
          >
            {groups.length === 0 ? (
              <option value={item.target_format}>
                {item.target_format.toUpperCase()}
              </option>
            ) : (
              groups.map((grp) => (
                <optgroup key={grp.family} label={familyGroupLabel(grp.family)}>
                  {grp.formats.map((f) => (
                    <option key={f.id} value={f.id}>
                      {f.id.toUpperCase()}
                    </option>
                  ))}
                </optgroup>
              ))
            )}
          </select>
        </div>

        <div className="min-w-[175px] flex-1 space-y-1">
          <label
            htmlFor={`watch-orig-${item.id}`}
            className="block text-[11px] font-medium text-text-tertiary"
          >
            {t("autoConvert.originalsLabel")}
          </label>
          <select
            id={`watch-orig-${item.id}`}
            value={item.recycle_original ? "recycle" : "keep"}
            onChange={(e) => {
              flushPendingSave(true);
              void onSave(
                toPlainRule({ recycle_original: e.target.value === "recycle" }),
              );
            }}
            className="zc-field !h-8 text-[12px]"
          >
            <option value="keep">{t("autoConvert.keepOriginals")}</option>
            <option value="recycle">{t("autoConvert.recycleOriginals")}</option>
          </select>
        </div>

        <button
          type="button"
          data-press
          aria-expanded={expanded}
          aria-controls={expanded ? optionsPanelId : undefined}
          aria-label={`${t("autoConvert.optionsBtn")} · ${name}`}
          onClick={() => setExpanded((v) => !v)}
          className={`zc-btn zc-btn-sm zc-btn-secondary !h-8 shrink-0 text-[12px] ${
            expanded ? "border-border-strong bg-surface-3" : ""
          }`}
        >
          <SlidersHorizontal size={13} strokeWidth={1.75} aria-hidden="true" />
          {t("autoConvert.optionsBtn")}
        </button>
      </div>

      {item.target_format === "ico" && (
        <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-control border border-border-subtle bg-surface-3/40 px-2.5 py-1.5">
          <span className="text-[11.5px] text-text-secondary">
            {t("rail.icoLimit")}
          </span>
          {showIcoFit256 && (
            <button
              type="button"
              data-press
              onClick={handleFitIco256}
              className="zc-btn zc-btn-sm zc-btn-secondary !h-6 !px-2 text-[11px]"
            >
              {t("rail.fitTo256")}
            </button>
          )}
        </div>
      )}

      {expanded && (
        <div
          id={optionsPanelId}
          className="mt-3 space-y-3 border-t border-border-layout pt-3"
        >
          {specs.length > 0 && (
            <div className="space-y-2.5">
              <OptionFields
                specs={specs}
                values={effectiveValues}
                family={family}
                target={item.target_format}
                onChange={handleOptionChange}
                onDraftError={handleDraftError}
                drafts={drafts}
                idPrefix={`watch-opt-${item.id}`}
              />
              {missingDimensions.length > 0 && (
                <p className="text-[12px] text-warning" role="status">
                  {t("hint.missingOption", {
                    label: optionLabel(t, missingDimensions[0]),
                    min: missingDimensions[0].min ?? 1,
                    max: missingDimensions[0].max ?? 16384,
                  })}
                </p>
              )}
            </div>
          )}

          <div className="flex flex-col gap-1.5">
            <label className="flex cursor-pointer items-center gap-2.5 py-0.5">
              <input
                type="checkbox"
                checked={item.overwrite}
                onChange={(e) => {
                  flushPendingSave(true);
                  void onSave(toPlainRule({ overwrite: e.target.checked }));
                }}
                className="zc-check"
              />
              <span className="text-[12px] text-text-secondary">
                {t("autoConvert.overwriteLabel")}
              </span>
            </label>
            <label className="flex cursor-pointer items-center gap-2.5 py-0.5">
              <input
                type="checkbox"
                checked={item.allow_large}
                onChange={(e) => {
                  flushPendingSave(true);
                  void onSave(toPlainRule({ allow_large: e.target.checked }));
                }}
                className="zc-check"
              />
              <span className="text-[12px] text-text-secondary">
                {t("autoConvert.allowLargeLabel")}
              </span>
            </label>
          </div>

          <div className="flex items-center justify-end pt-1">
            <button
              type="button"
              data-press
              disabled={!active || scanning}
              aria-label={`${t("autoConvert.scanNow")} · ${name}`}
              onClick={async () => {
                setScanning(true);
                const ok = await onScanNow(item.id);
                if (!ok) {
                  setScanning(false);
                  return;
                }
                if (scanTimerRef.current !== null) {
                  clearTimeout(scanTimerRef.current);
                }
                scanTimerRef.current = setTimeout(() => {
                  scanTimerRef.current = null;
                  setScanning(false);
                }, 900);
              }}
              className="zc-btn zc-btn-sm zc-btn-secondary text-[12px]"
            >
              <RefreshCw
                size={13}
                strokeWidth={1.75}
                aria-hidden="true"
                className={scanning ? "animate-spin" : ""}
              />
              {scanning ? t("autoConvert.scanStarted") : t("autoConvert.scanNow")}
            </button>
          </div>
        </div>
      )}
    </li>
  );
};
