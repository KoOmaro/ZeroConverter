/**
 * Keeps only the newest of several overlapping async answers. Pure and
 * runtime-independent, tested with node:test.
 *
 *   const latest = createLatestOnly();
 *   const token = latest.begin();
 *   const answer = await ask();
 *   if (latest.isCurrent(token)) apply(answer);
 */
export function createLatestOnly() {
  let generation = 0;
  return {
    /** A token for a new question; every earlier token stops being current. */
    begin: () => ++generation,
    /** True while no newer question was asked and nothing was cancelled. */
    isCurrent: (token) => token === generation,
    /** Drops whatever is in flight. */
    cancel: () => {
      generation += 1;
    },
  };
}
