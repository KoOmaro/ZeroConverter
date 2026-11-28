import type { QuickJobInfo } from "./renameConvert";
import type { OptionValues } from "./outputOptions.mjs";

export type QuickState =
  | { status: "ready"; info: QuickJobInfo; values: OptionValues; maxSide: string }
  | { status: "gone"; info: null; values: OptionValues; maxSide: string };

export function loadQuickState(
  info: Promise<QuickJobInfo | null>,
  savedValues: Promise<OptionValues>
): Promise<QuickState>;
