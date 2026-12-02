// Earlier answers shown in later text (src/pipe.rs): `{{key}}`, `{{score}}` and `{{hidden.key}}` replaced by the answer as
// text. The page puts the result in a text node, never as markup; an unanswered one shows nothing.

/** `text` with each pipe replaced by `value(name)` ("" when it has none). */
export function fill(text: string, value: (name: string) => string | undefined): string {
  if (!text.includes("{{")) return text;
  return text.replace(/\{\{([^}]*)\}\}/g, (_, name: string) => value(name.trim()) ?? "");
}

/** The names a text pipes, in order. */
export function piped(text: string): string[] {
  return [...text.matchAll(/\{\{([^}]*)\}\}/g)].map((m) => m[1].trim());
}
