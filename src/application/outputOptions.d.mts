import type { TFunction } from "i18next";
import type { AppCapabilitiesDto, OptionSpecDto, OptionValue } from "./converterTypes";

/** Chosen values per scope ("image", "audio:mp3"), then per option key. */
export type OptionValues = Record<string, Record<string, OptionValue>>;

export function optionLabel(t: TFunction, spec: OptionSpecDto): string;
export function isRequiredWhenShown(spec: OptionSpecDto): boolean;
export function missingRequiredSpecs(
  sections: ReadonlyArray<{ family: string; target: string; specs: OptionSpecDto[] }>,
  values: OptionValues
): Array<{ family: string; target: string; spec: OptionSpecDto }>;

export function optionSpecsFor(
  capabilities: AppCapabilitiesDto | null,
  family: string,
  target: string
): OptionSpecDto[];

export function scopeKey(spec: OptionSpecDto, family: string, target: string): string;
export function isAllowed(spec: OptionSpecDto, value: unknown): boolean;
export function valueOf(spec: OptionSpecDto, values: OptionValues, family: string, target: string): OptionValue;
export function withValue(
  values: OptionValues,
  spec: OptionSpecDto,
  family: string,
  target: string,
  value: OptionValue
): OptionValues;
export function isVisible(
  spec: OptionSpecDto,
  specs: OptionSpecDto[],
  values: OptionValues,
  family: string,
  target: string
): boolean;
export function requestOptions(
  specs: OptionSpecDto[],
  values: OptionValues,
  family: string,
  target: string
): Record<string, OptionValue>;
export type NumberDraft = { value: number | null; error?: undefined } | { error: "integer" | "range"; value?: undefined };
export function parseNumberDraft(spec: OptionSpecDto, text: string, badInput?: boolean): NumberDraft;
/** A typed number that cannot be sent: the text as typed and why. */
export type DraftError = { text: string; error: "integer" | "range" };
export function draftKey(family: string, target: string, spec: OptionSpecDto): string;
export function liveDrafts(
  drafts: ReadonlyMap<string, DraftError>,
  sections: ReadonlyArray<{ family: string; target: string; specs: OptionSpecDto[] }>,
  values: OptionValues
): ReadonlyMap<string, DraftError>;
export function quickRequest(
  info: { family: string; target: string; options: OptionSpecDto[] },
  values: OptionValues,
  maxSideText: string,
  badInput?: boolean
):
  | { ok: true; options: Record<string, OptionValue> }
  | { ok: false; error: "integer" | "range"; min?: number; max?: number };
export function migrateLegacySettings(saved: unknown): OptionValues;
