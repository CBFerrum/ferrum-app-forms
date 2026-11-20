// The form's texts in each other language it offers, beside the form's own. What a respondent sends stays the form's own
// option value, so answers and results read alike whatever language was shown; only the words change. A form cannot be
// published while a text is missing in a language it offers, and what is missing is listed here.

import { isolate, t as tr } from "@ferrum/client";
import type { Fields, Lang } from "./formdoc";
import type { QRow } from "./rows";

/** The other languages a form offers: its codes, each once. */
export function languagesOf(text: string): string[] {
  const seen: string[] = [];
  for (const c of text.split(",").map((x) => x.trim()).filter(Boolean)) if (!seen.some((s) => s.toLowerCase() === c.toLowerCase())) seen.push(c);
  return seen;
}

/** What is still to write in one language: the form's title, and each question's label, help and options and rows. */
export function missingIn(lang: Lang | undefined, f: Pick<Fields, "title">, rows: QRow[]): number {
  let n = lang?.title?.trim() ? 0 : f.title.trim() ? 1 : 0;
  for (const r of rows) {
    const q = lang?.questions?.[r.key];
    if (r.label.trim() && !q?.label?.trim()) n++;
    if (r.help_text.trim() && !q?.help_text?.trim()) n++;
    for (const [base, mine] of [[r.options, q?.options], [r.matrix_rows, q?.matrix_rows]] as const) {
      if (base.length && (mine ?? []).filter((x) => x.trim()).length < base.length) n++;
    }
  }
  return n;
}

function name(code: string): string {
  try {
    return new Intl.DisplayNames([code], { type: "language" }).of(code) ?? code;
  } catch {
    return code;
  }
}

export function Translate({ fields: f, set, rows }: { fields: Fields; set: (p: Partial<Fields>) => void; rows: QRow[] }) {
  const codes = languagesOf(f.languages);
  const all = f.translations;
  const change = (code: string, next: Lang) => set({ translations: { ...all, [code]: next } });
  if (!codes.length) {
    return (
      <p className="muted fm-section-hint">{tr("Add the languages in Settings (Coming back), such as fr, ar, hi. Then write the form's texts in each here.")}</p>
    );
  }
  const texts = rows.filter((r) => r.question_type !== "page_break" || r.label.trim());
  return (
    <div className="fm-translate">
      {codes.map((code) => {
        const lang = all[code] ?? {};
        const left = missingIn(lang, f, rows);
        const setQ = (key: string, patch: Partial<NonNullable<Lang["questions"]>[string]>) => change(code, { ...lang, questions: { ...(lang.questions ?? {}), [key]: { ...(lang.questions?.[key] ?? {}), ...patch } } });
        const list = (base: string[], mine: string[] | undefined, put: (v: string[]) => void, label: string) =>
          base.map((b, i) => (
            <label key={`${label}-${i}`} className="fm-tr-row">
              <span className="faint">{isolate(b)}</span>
              <input className="input" value={mine?.[i] ?? ""} dir="auto" onChange={(e) => put(base.map((_, j) => (j === i ? e.target.value : (mine?.[j] ?? ""))))} aria-label={`${label}: ${b}`} />
            </label>
          ));
        return (
          <section key={code} className="fm-section" dir="auto">
            <h2 className="fm-section-title">
              {isolate(name(code))} <span className="faint">{isolate(code)}</span>
              <span className="fm-count" data-tone={left ? "warn" : "ok"}>{left ? tr("{left} still to write", { left }) : tr("Complete")}</span>
            </h2>
            <label className="fm-tr-row">
              <span className="faint">{isolate(f.title)}</span>
              <input className="input" value={lang.title ?? ""} dir="auto" aria-label={tr("Title")} onChange={(e) => change(code, { ...lang, title: e.target.value })} />
            </label>
            {f.confirmation_message.trim() && (
              <label className="fm-tr-row">
                <span className="faint">{isolate(f.confirmation_message)}</span>
                <input className="input" value={lang.confirmation_message ?? ""} dir="auto" aria-label={tr("Thank-you message")} onChange={(e) => change(code, { ...lang, confirmation_message: e.target.value })} />
              </label>
            )}
            {texts.map((r) => {
              const q = lang.questions?.[r.key] ?? {};
              return (
                <fieldset key={r.uid} className="fm-tr-q">
                  <legend>{isolate(r.key)}</legend>
                  {r.label.trim() && (
                    <label className="fm-tr-row">
                      <span className="faint">{isolate(r.label)}</span>
                      <input className="input" value={q.label ?? ""} dir="auto" aria-label={tr("Label")} onChange={(e) => setQ(r.key, { label: e.target.value })} />
                    </label>
                  )}
                  {r.help_text.trim() && (
                    <label className="fm-tr-row">
                      <span className="faint">{isolate(r.help_text)}</span>
                      <input className="input" value={q.help_text ?? ""} dir="auto" aria-label={tr("Help")} onChange={(e) => setQ(r.key, { help_text: e.target.value })} />
                    </label>
                  )}
                  {list(r.options, q.options, (v) => setQ(r.key, { options: v }), tr("Option"))}
                  {list(r.matrix_rows, q.matrix_rows, (v) => setQ(r.key, { matrix_rows: v }), tr("Row"))}
                </fieldset>
              );
            })}
          </section>
        );
      })}
    </div>
  );
}
