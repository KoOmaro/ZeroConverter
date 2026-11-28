export interface LatestOnly {
  begin(): number;
  isCurrent(token: number): boolean;
  cancel(): void;
}

export function createLatestOnly(): LatestOnly;
