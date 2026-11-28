export interface ThumbnailCache {
  get(size: number, path: string): string | undefined;
  ticket(size: number, path: string): number;
  set(size: number, path: string, url: string, ticket?: number): void;
  forget(paths: Iterable<string>): void;
  readonly size: number;
}

export function createThumbnailCache(capacity: number): ThumbnailCache;
