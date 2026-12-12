import React, { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { quickJob, type QuickJobInfo } from "../../application/renameConvert";
import { draftKey, liveDrafts, missingRequiredSpecs, quickRequest, withValue, type DraftError, type OptionValues } from "../../application/outputOptions.mjs";
import { OptionFields } from "../options/OptionFields";

interface QuickConvertProps {
  id: string;
}

/**
 * The small window a `+` rename opens (`photo.webp+`): the options the engine
 * marks `quick` for this target, starting from the last confirmed choices,
 * plus the longest side for formats that can be resized. Enter converts, Esc
 * cancels.
 */
export const QuickConvert: React.FC<QuickConvertProps> = ({ id }) => {
  const { t } = useTranslation();
  // Nothing is shown or sent until the job and the saved values are both in.
  const [status, setStatus] = useState<"loading" | "ready" | "gone">("loading");
  const [busy, setBusy] = useState(false);
  const [info, setInfo] = useState<QuickJobInfo | null>(null);
  const [values, setValues] = useState<OptionValues>({});
  const [maxSide, setMaxSide] = useState<string>("");
  // The field's own "cannot read this" flag (letters in a number field).
  const [maxSideBad, setMaxSideBad] = useState(false);
  // Option fields whose typed text cannot be sent yet, by `draftKey`.
  const [drafts, setDrafts] = useState<ReadonlyMap<string, DraftError>>(new Map());
  const headerRef = useRef<HTMLDivElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const footerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let cancelled = false;
    setStatus("loading");
    quickJob.load(id).then((state) => {
      if (cancelled) return;
      setInfo(state.info);
      setValues(state.values);
      setMaxSide(state.maxSide);
      setStatus(state.status);
    });
    return () => {
      cancelled = true;
    };
  }, [id]);
  const ready = status === "ready" && info !== null;

  const specs = (info?.options ?? []).filter((spec) => spec.quick);
  const resizable = (info?.options ?? []).some((spec) => spec.key === "resize_mode");
  const maxSideLimit = info?.options.find((spec) => spec.key === "resize_width")?.max;

  const request = ready ? quickRequest(info, values, maxSide, maxSideBad) : null;
  const sizeError = request && !request.ok
    ? request.error === "range" && request.max !== undefined
      ? t("option.invalidRange", { min: request.min, max: request.max })
      : t("option.invalidInteger")
    : null;
  // Only drafts of options still shown block; one hidden by its switch is forgotten.
  const section = ready ? [{ family: info.family, target: info.target, specs }] : [];
  const blocking = ready ? liveDrafts(drafts, section, values) : drafts;
  const missing = ready ? missingRequiredSpecs(section, values) : [];
  const canConvert = !!request?.ok && blocking.size === 0 && missing.length === 0;
  useEffect(() => {
    if (ready) setDrafts((prev) => liveDrafts(prev, section, values));
  }, [ready, values]);

  const confirm = () => {
    if (busy || !info || !request?.ok || !canConvert) return;
    setBusy(true);
    quickJob.confirm(id, info, request.options).catch(() => setBusy(false));
  };
  const cancel = () => {
    if (busy) return;
    setBusy(true);
    quickJob.cancel(id).catch(() => setBusy(false));
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") cancel();
      // A focused button or menu answers Enter itself (Cancel must stay Cancel).
      const t = e.target as HTMLElement | null;
      const ownsEnter = !!t?.closest("button, select, a, textarea, [role='button']");
      if (e.key === "Enter" && !ownsEnter) confirm();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const stem = info?.name.replace(/\.[^.]+$/, "") ?? "";

  // The window takes the height of what it shows: more options (WebP lossy
  // adds a quality slider) must never push Convert out of view.
  useEffect(() => {
    const body = bodyRef.current;
    if (!body) return;
    const fit = () =>
      quickJob.fitWindow(
        WINDOW_WIDTH,
        (headerRef.current?.offsetHeight ?? 0) + body.offsetHeight + (footerRef.current?.offsetHeight ?? 0),
      );
    const observer = new ResizeObserver(fit);
    observer.observe(body);
    fit();
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (info) quickJob.titleWindow(`${stem}.${info.target} · ZeroConverter`);
  }, [info, stem]);

  return (
    <div className="flex h-screen flex-col bg-titlebar text-text-primary select-none">
      <div ref={headerRef} data-tauri-drag-region className="flex h-11 shrink-0 items-center gap-2 ps-4 pe-1.5">
        <img src="/zeroconverter-mark.svg" alt="" width={16} height={16} className="pointer-events-none h-4 w-4" />
        <span className="pointer-events-none flex-1 font-brand text-[13px] font-semibold">ZeroConverter</span>
        <button
          type="button"
          onClick={cancel}
          disabled={busy}
          aria-label={t("quick.cancel")}
          title={t("quick.cancel")}
          className="grid h-8 w-8 place-items-center rounded-control text-text-secondary transition-colors duration-150 hover:bg-surface-2 hover:text-text-primary"
        >
          <X size={15} aria-hidden="true" />
        </button>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
      <div ref={bodyRef} className="space-y-5 px-4 pb-4">
        {ready ? (
          <p className="truncate text-[15px] font-medium" title={info.name}>
            <span className="text-text-secondary">{stem}.</span>
            <span className="font-mono text-text-tertiary">{info.source}</span>
            <span className="px-2 text-text-tertiary">→</span>
            <span className="font-mono text-accent-strong">{info.target}</span>
          </p>
        ) : (
          <p className="text-[13px] text-text-tertiary" role="status">
            {status === "loading" ? t("quick.loading") : t("quick.gone")}
          </p>
        )}

        {ready && info.large_bytes && (
          <p className="text-[12px] leading-snug text-warning" role="note">
            {t("quick.largeFile", { size: formatLargeSize(info.large_bytes) })}
          </p>
        )}

        {ready && specs.length > 0 && (
          <OptionFields
            idPrefix="quick"
            disabled={busy}
            specs={specs}
            values={values}
            family={info.family}
            target={info.target}
            onChange={(spec, value) => setValues((prev) => withValue(prev, spec, info.family, info.target, value))}
            onDraftError={(spec, draft) =>
              setDrafts((prev) => {
                const key = draftKey(info.family, info.target, spec);
                if (!draft && !prev.has(key)) return prev;
                const next = new Map(prev);
                if (draft) next.set(key, draft);
                else next.delete(key);
                return next;
              })
            }
            drafts={drafts}
          />
        )}

        {ready && resizable && (
          <div className="space-y-1.5">
            <div className="flex items-center justify-between gap-2">
              <label htmlFor="quick-size" className="type-control-label text-text-secondary">{t("quick.longestSide")}</label>
              <button
                type="button"
                disabled={busy || (!maxSide && !maxSideBad)}
                onClick={() => { setMaxSide(""); setMaxSideBad(false); }}
                className="text-[12px] text-accent-strong hover:underline disabled:invisible"
              >
                {t("quick.original")}
              </button>
            </div>
            <input
              id="quick-size"
              disabled={busy}
              type="number"
              inputMode="numeric"
              autoComplete="off"
              min="1"
              max={maxSideLimit}
              placeholder={t("quick.original")}
              value={maxSide}
              onChange={(e) => {
                setMaxSide(e.target.value);
                setMaxSideBad(e.target.validity.badInput);
              }}
              aria-invalid={sizeError ? true : undefined}
              aria-describedby={sizeError ? "quick-size-error" : undefined}
              className="zc-field font-mono"
              autoFocus={specs.length === 0}
            />
            {sizeError && (
              <p id="quick-size-error" role="alert" className="text-[12px] leading-snug text-danger">
                {sizeError}
              </p>
            )}
          </div>
        )}
      </div>
      </div>

      <div ref={footerRef} className="flex shrink-0 justify-end gap-2 px-4 pb-4 pt-1">
        <button
          type="button"
          onClick={cancel}
          disabled={busy}
          className="h-8 rounded-control px-3 text-[13px] text-text-secondary transition-colors duration-150 hover:bg-surface-2 hover:text-text-primary"
        >
          {t("quick.cancel")}
        </button>
        <button
          type="button"
          onClick={confirm}
          disabled={busy || !canConvert}
          className="h-8 rounded-control bg-accent px-4 text-[13px] font-medium text-on-accent transition-colors duration-150 hover:bg-accent-hover disabled:opacity-40"
        >
          {t("quick.convert")}
        </button>
      </div>
    </div>
  );
};

/** Matches the width the window opens at (`open_quick_window`). */
const WINDOW_WIDTH = 380;

function formatLargeSize(bytes: number): string {
  const gb = bytes / 1024 ** 3;
  return gb >= 1 ? `${gb.toFixed(1)} GB` : `${Math.round(bytes / 1024 ** 2)} MB`;
}
