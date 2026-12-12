import type { QuickJobInfo, QuickOptions } from "./renameConvert";
import type { OptionValues } from "./outputOptions.mjs";

export type QuickState =
  | { status: "ready"; info: QuickJobInfo; values: OptionValues; maxSide: string }
  | { status: "gone"; info: null; values: OptionValues; maxSide: string };

export function loadQuickState(
  info: Promise<QuickJobInfo | null>,
  savedValues: Promise<OptionValues>,
  read: (key: string) => Promise<unknown>
): Promise<QuickState>;

export function saveQuickChoices(
  info: QuickJobInfo,
  options: QuickOptions,
  write: (key: string, value: QuickOptions) => Promise<void>
): Promise<void>;
