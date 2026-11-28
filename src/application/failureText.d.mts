import type { JobFailureDto } from "./converterTypes";

export function failureKeys(failure: JobFailureDto | null | undefined): {
  advice: string | null;
  kind: string | null;
  stage: string | null;
};
