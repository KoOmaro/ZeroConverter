import type { FileMetadata } from "./converterTypes";
import type { PendingFile } from "./converterStore";

export function applyMetadata(
  files: PendingFile[],
  results: FileMetadata[],
  probedPaths: string[],
  thumbnailUrl?: (path: string) => string | undefined
): PendingFile[];

export function markProbeFailed(files: PendingFile[], probedPaths: string[]): PendingFile[];
