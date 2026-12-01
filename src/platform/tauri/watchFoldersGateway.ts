import { listen } from "@tauri-apps/api/event";
import { transportInvoke } from "./ipc";
import type { OptionValue } from "../../application/converterTypes";

export interface WatchFolderRuleDto {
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

export interface WatchFolderRuleStatusDto extends WatchFolderRuleDto {
  watching: boolean;
  missing_paused: boolean;
  active_jobs: number;
  needs_ffmpeg: boolean;
}

export interface WatchFoldersStatusDto {
  enabled: boolean;
  folder_badges: boolean;
  ffmpeg_available: boolean;
  rules: WatchFolderRuleStatusDto[];
}

export const watchFoldersGateway = {
  status: () => transportInvoke<WatchFoldersStatusDto>("watch_folders_status"),
  setEnabled: (enabled: boolean) =>
    transportInvoke<void>("watch_folders_set_enabled", { enabled }),
  setBadges: (enabled: boolean) =>
    transportInvoke<void>("watch_folders_set_badges", { enabled }),
  saveRule: (rule: WatchFolderRuleDto, convertExisting = false) =>
    transportInvoke<WatchFolderRuleDto>("watch_folders_save_rule", {
      rule,
      convertExisting,
    }),
  removeRule: (id: string) =>
    transportInvoke<void>("watch_folders_remove_rule", { id }),
  scanNow: (id: string) =>
    transportInvoke<void>("watch_folders_scan_now", { id }),
  openFolder: (id: string) =>
    transportInvoke<void>("watch_folders_open_folder", { id }),
  onChanged: (handler: () => void) =>
    listen("watch-folders://changed", () => handler()),
};
