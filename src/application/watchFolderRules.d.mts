import type { AppCapabilitiesDto, OptionSpecDto, OptionValue } from "./converterTypes";
import type { OptionValues } from "./outputOptions.mjs";

export interface WritableTargetFormat {
  id: string;
  needsFfmpeg: boolean;
  options: OptionSpecDto[];
}

export interface WritableFamilyGroup {
  family: string;
  formats: WritableTargetFormat[];
}

export function primaryFamilyForTarget(
  capabilities: AppCapabilitiesDto | null,
  target: string
): { family: string; descriptor: { id: string; needs_ffmpeg?: boolean; options?: OptionSpecDto[] } } | null;

export function writableTargetsByFamily(
  capabilities: AppCapabilitiesDto | null
): WritableFamilyGroup[];

export function folderBaseName(folderPath: string): string;

export function inferTargetFromFolderPath(
  folderPath: string,
  capabilities: AppCapabilitiesDto | null,
  preferred?: string
): string;

export function optionValuesFromRule(
  specs: OptionSpecDto[],
  family: string,
  target: string,
  ruleOptions: Record<string, OptionValue> | undefined,
  savedDefaults?: OptionValues
): OptionValues;

export function buildRuleOptions(
  specs: OptionSpecDto[],
  values: OptionValues,
  family: string,
  target: string
):
  | { ok: true; options: Record<string, OptionValue> }
  | { ok: false; missing: OptionSpecDto[] };

export function icoNeedsFit256(
  specs: OptionSpecDto[],
  values: OptionValues,
  family: string,
  target: string
): boolean;

export function applyIcoFit256(
  specs: OptionSpecDto[],
  values: OptionValues,
  family: string,
  target: string
): OptionValues;

export interface SavedRuleFields {
  id: string;
  enabled: boolean;
  path: string;
  dir_id?: [number, number] | null;
  target_format: string;
  recycle_original: boolean;
  overwrite: boolean;
  allow_large: boolean;
  options: Record<string, OptionValue>;
}

export function ruleForSave(
  base: SavedRuleFields,
  patch: Partial<SavedRuleFields>,
  pendingOptions?: Record<string, OptionValue> | null
): SavedRuleFields & { dir_id: [number, number] | null };
