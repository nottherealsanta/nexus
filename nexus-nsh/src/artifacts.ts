// Stored artifacts fetched for display. A user's image is stored by reference (API 1.7): the message names its
// artifact, and the bytes are fetched once, when a thumbnail first shows it, then kept as a data URL (as the TUI does).
import { signal } from "nsh";
import { requestDataUrl } from "./core/transport";

/** id -> data URL, or null when the fetch failed (shown empty, not retried). */
export const fetchedArtifacts = signal<Record<string, string | null>>({});
const asked = new Set<string>();
/** Reload window: fetched bytes are dropped and fetched again when a thumbnail shows them. */
export function resetArtifacts() { asked.clear(); fetchedArtifacts.set({}); }

/** The bytes to show an image part from: its own data URL, or its fetched artifact (undefined until it arrives). */
export function imageSrc(part: { data_url?: string | null; artifact?: string | null }): string | undefined {
  if (part.data_url) return part.data_url;
  if (!part.artifact) return undefined;
  const id = part.artifact;
  const got = fetchedArtifacts()[id];
  if (got === undefined && !asked.has(id)) {
    asked.add(id);
    requestDataUrl(`/api/artifact/${encodeURIComponent(id)}`)
      .then((url) => fetchedArtifacts.update((all) => ({ ...all, [id]: url })))
      .catch(() => fetchedArtifacts.update((all) => ({ ...all, [id]: null })));
  }
  return got ?? undefined;
}
