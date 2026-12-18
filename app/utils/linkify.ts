export interface TextSegment {
  type: "text" | "link";
  value: string;
}

const URL_RE = /https?:\/\/[^\s<>"'`]+/gi;
const TRAILING_PUNCT_RE = /[.,!?;:)\]]+$/;

/**
 * Splits plain text into text and safe http(s) link segments.
 * Strips common trailing punctuation that isn't part of the URL.
 */
export function linkifyText(input: string): TextSegment[] {
  if (!input) return [];
  const segments: TextSegment[] = [];
  let lastIndex = 0;

  for (const match of input.matchAll(URL_RE)) {
    const start = match.index ?? 0;
    let url = match[0];

    // Preserve balanced parentheses inside URLs (e.g. Wikipedia links).
    while (TRAILING_PUNCT_RE.test(url)) {
      const lastChar = url[url.length - 1];
      if (lastChar === ")") {
        const opens = (url.match(/\(/g) ?? []).length;
        const closes = (url.match(/\)/g) ?? []).length;
        if (closes <= opens) break;
      }
      url = url.slice(0, -1);
    }

    if (start > lastIndex) {
      segments.push({ type: "text", value: input.slice(lastIndex, start) });
    }
    if (url.length > 0) {
      segments.push({ type: "link", value: url });
    }
    lastIndex = start + url.length;
  }

  if (lastIndex < input.length) {
    segments.push({ type: "text", value: input.slice(lastIndex) });
  }
  return segments;
}

/** Opens an http(s) URL via Tauri opener plugin, falling back to window.open. */
export async function openExternalUrl(url: string): Promise<void> {
  if (!/^https?:\/\//i.test(url)) return;
  try {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } catch {
    if (typeof window !== "undefined") {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  }
}
