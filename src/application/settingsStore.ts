import { getSetting, setSetting } from '../platform/tauri/settingsGateway';
import { migrateLegacySettings, type OptionValues } from './outputOptions.mjs';

export interface AppSettings {
  format: string;
  overwrite: boolean;
  recycleOriginal: boolean;
  outputDirectory: string | null;
  familyFormats: Record<string, string>;
  /** Format options the user chose, per scope (see outputOptions.mjs). */
  optionValues: OptionValues;
}

const DEFAULT_SETTINGS: AppSettings = {
  format: "",
  overwrite: false,
  recycleOriginal: false,
  outputDirectory: null,
  // Format preferences are populated only after loading core capabilities.
  familyFormats: {},
  optionValues: {},
};

/** Fields of settings saved by 0.1.x that `optionValues` replaced. */
const LEGACY_KEYS = ["quality", "familyQualities", "resizeMode", "resizeWidth", "resizeHeight", "formatOptions"];

function withoutLegacy(saved: Record<string, unknown>): Partial<AppSettings> {
  const rest = { ...saved };
  for (const key of LEGACY_KEYS) delete rest[key];
  return rest as Partial<AppSettings>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export class SettingsManager {
  static async load(): Promise<AppSettings> {
    const read = () => getSetting<unknown>("app_settings");
    const saved = await read().catch(read);
    if (saved === undefined) return DEFAULT_SETTINGS;
    if (!isRecord(saved)
      || ("format" in saved && typeof saved.format !== "string")
      || ("overwrite" in saved && typeof saved.overwrite !== "boolean")
      || ("recycleOriginal" in saved && typeof saved.recycleOriginal !== "boolean")
      || ("outputDirectory" in saved && saved.outputDirectory !== null && typeof saved.outputDirectory !== "string")
      || ("familyFormats" in saved && (!isRecord(saved.familyFormats)
        || Object.values(saved.familyFormats).some(v => typeof v !== "string")))
      || ("optionValues" in saved && (!isRecord(saved.optionValues)
        || Object.values(saved.optionValues).some(scope => !isRecord(scope)
          || Object.values(scope).some(v => v !== null && typeof v === "object"))))
    ) {
      throw new Error("Invalid conversion settings. The saved settings were left unchanged.");
    }
    return {
      ...DEFAULT_SETTINGS,
      ...withoutLegacy(saved),
      optionValues: migrateLegacySettings(saved),
    };
  }

  /** Saves run one after another, so a later save never reads, merges and
   *  writes over an earlier one still in flight. */
  private static queue: Promise<void> = Promise.resolve();

  /** Rejects when the settings could not be written; the caller tells the user. */
  static save(settings: Partial<AppSettings>): Promise<void> {
    const run = this.queue.then(async () => {
      const current = await this.load();
      await setSetting('app_settings', { ...current, ...settings });
    });
    // The next save waits for this one, failed or not.
    this.queue = run.catch(() => undefined);
    return run;
  }
}
