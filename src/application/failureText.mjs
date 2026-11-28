/**
 * Catalog keys for a failed job, so the window says what happened and what to
 * do in the user's language. The engine's own message (English) stays as the
 * detail. Pure, tested with node:test.
 *
 * `kind` and `stage` are the engine's JobFailureKind / JobStage names
 * (core/jobs/types.rs). Anything else maps to null: show the engine's text.
 */
const KINDS = new Set(["Io", "Format", "Decode", "Validation", "Internal"]);
const STAGES = new Set(["Validate", "Plan", "Execute"]);

export function failureKeys(failure) {
  const kind = failure && KINDS.has(failure.kind) ? failure.kind : null;
  const stage = failure && STAGES.has(failure.stage) ? failure.stage : null;
  return {
    advice: kind && `failure.advice.${kind}`,
    kind: kind && `failure.kind.${kind}`,
    stage: stage && `failure.stage.${stage}`,
  };
}
