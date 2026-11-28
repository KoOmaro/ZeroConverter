import type { AppCapabilitiesDto } from "./converterTypes";

export interface SubmitGuard {
  enter(): boolean;
  leave(): void;
  isBusy(): boolean;
}

export function createSubmitGuard(): SubmitGuard;
export function targetNeedsFfmpeg(capabilities: AppCapabilitiesDto | null, family: string, target: string): boolean;
export function ffmpegNeed(
  capabilities: AppCapabilitiesDto | null,
  items: Array<{ family: string; target: string }>
): { video: boolean; format: string } | null;
export function submittedIds<T extends { id: string; status: string }>(pending: T[], submitted: T[]): Set<string>;
export function submittedRemainder<T extends { id: string }>(pending: T[], submittedIds: ReadonlySet<string>): T[];
