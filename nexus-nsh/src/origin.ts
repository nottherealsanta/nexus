/**
 * How a message the user did not type says who sent it: `via Manager`, `via Browser`, or `via <Origin>`
 * for a new origin. The first letter is capitalised and the rest is kept as Core wrote it.
 */
export function originLabel(origin: string | null | undefined): string | null {
  const text = (origin ?? "").trim();
  if (!text) return null;
  return `via ${text[0].toUpperCase()}${text.slice(1)}`;
}
