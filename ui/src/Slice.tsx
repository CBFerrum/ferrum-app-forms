// Narrowing the results by an answer (one condition: a question, a comparison, a value) and counting two questions across
// each other (a cross-tab). Both live in the address, so a view can be sent as a link, and the server does the counting:
// an anonymous form shows no group smaller than its minimum (the cell reads "fewer than {minimum}").

import { isolate, t } from "@ferrum/client";
import { Field } from "@ferrum/kit";
import type { Asked } from "./Responses";
import { kindLabel } from "./model";

/** What the address holds of it. */
export interface Slice {
  key: string;
  op: string;
  value: string;
  rows: string;
  columns: string;
}

export const sliceOf = (sp: URLSearchParams): Slice => ({ key: sp.get("fq") ?? "", op: sp.get("fo") ?? "eq", value: sp.get("fv") ?? "", rows: sp.get("xr") ?? "", columns: sp.get("xc") ?? "" });

/** The filter as the server takes it (JSON text of its conditions), none when it is not complete. */
export function filterOf(s: Slice): string | undefined {
  if (!s.key || (s.op !== "answered" && s.value.trim() === "")) return undefined;
  const numeric = (s.op === "gte" || s.op === "lte") && s.value.trim() !== "" && Number.isFinite(Number(s.value));
  return JSON.stringify([{ key: s.key, op: s.op, ...(s.op === "answered" ? {} : { value: numeric ? Number(s.value) : s.value.trim() }) }]);
}

/** Types a cross-tab counts by. */
const COUNTABLE = ["select", "dropdown", "multi_select", "likert", "checkbox", "rating", "nps"];

export interface Crosstab {
  rows: string[];
  columns: string[];
  cells: (number | null)[][];
  /** A total the server withheld (it would give a withheld cell away) is null. */
  row_totals?: (number | null)[];
  column_totals?: (number | null)[];
}

const OPS: [string, string][] = [
  ["eq", "is"],
  ["ne", "is not"],
  ["gte", "is at least"],
  ["lte", "is at most"],
  ["answered", "was answered"],
];

export function SliceBar({ asked, groups, slice, set }: { asked: Asked[]; groups: string[]; slice: Slice; set: (p: Record<string, string | null>) => void }) {
  const countable = asked.filter((a) => COUNTABLE.includes(a.type));
  return (
    <div className="fm-slice" role="group" aria-label={t("Narrow the results")}>
      <Field label={t("Only responses where")} htmlFor="slice-q">
        <select id="slice-q" className="select" value={slice.key} onChange={(e) => set({ fq: e.target.value || null, fv: null })}>
          <option value="">{t("Every response")}</option>
          {asked.map((a) => (
            <option key={a.key} value={a.key}>
              {isolate(`${a.label || a.key} (${kindLabel(a.type)})`)}
            </option>
          ))}
          {groups.map((g) => (
            <option key={g} value={g}>
              {isolate(g)}
            </option>
          ))}
        </select>
      </Field>
      {slice.key && (
        <>
          <Field label={t("Comparison")} htmlFor="slice-o">
            <select id="slice-o" className="select" value={slice.op} onChange={(e) => set({ fo: e.target.value === "eq" ? null : e.target.value })}>
              {OPS.map(([v, label]) => (
                <option key={v} value={v}>
                  {isolate(t(label))}
                </option>
              ))}
            </select>
          </Field>
          {slice.op !== "answered" && (
            <Field label={t("Value")} htmlFor="slice-v">
              <input id="slice-v" className="input" value={slice.value} onChange={(e) => set({ fv: e.target.value || null })} />
            </Field>
          )}
        </>
      )}
      <Field label={t("Count by (down the side)")} htmlFor="slice-r">
        <select id="slice-r" className="select" value={slice.rows} onChange={(e) => set({ xr: e.target.value || null })}>
          <option value="">{t("No cross-tab")}</option>
          {[...countable.map((a) => [a.key, a.label || a.key] as const), ...groups.map((g) => [g, g] as const)].map(([k, label]) => (
            <option key={k} value={k}>
              {isolate(label)}
            </option>
          ))}
        </select>
      </Field>
      {slice.rows && (
        <Field label={t("Count by (across the top)")} htmlFor="slice-c">
          <select id="slice-c" className="select" value={slice.columns} onChange={(e) => set({ xc: e.target.value || null })}>
            <option value="">{t("Choose a question")}</option>
            {[...countable.map((a) => [a.key, a.label || a.key] as const), ...groups.map((g) => [g, g] as const)]
              .filter(([k]) => k !== slice.rows)
              .map(([k, label]) => (
                <option key={k} value={k}>
                  {isolate(label)}
                </option>
              ))}
          </select>
        </Field>
      )}
    </div>
  );
}

/** A count, or a dash where the server withheld it (fewer than the minimum, or a total that would give one away). */
function cellOf(n: number | null | undefined, minimum: number | null) {
  return n === null || n === undefined ? (
    <span className="faint" title={minimum ? t("fewer than {minimum}", { minimum }) : undefined}>
      {"–"}
    </span>
  ) : (
    n
  );
}

/** Responses counted by one answer and another: each choice of a multi-select counts once. */
export function CrosstabTable({ data, minimum }: { data: Crosstab; minimum: number | null }) {
  return (
    <div className="fm-crosstab" role="region" aria-label={t("Cross-tab")} tabIndex={0}>
      <table className="table">
        <thead>
          <tr>
            <td />
            {data.columns.map((c) => (
              <th key={c} scope="col">
                {isolate(c)}
              </th>
            ))}
            {data.row_totals && <th scope="col">{t("Total")}</th>}
          </tr>
        </thead>
        <tbody>
          {data.rows.map((r, i) => (
            <tr key={r}>
              <th scope="row">{isolate(r)}</th>
              {data.cells[i].map((n, j) => (
                <td key={data.columns[j]} className="num">
                  {cellOf(n, minimum)}
                </td>
              ))}
              {data.row_totals && <td className="num">{cellOf(data.row_totals[i], minimum)}</td>}
            </tr>
          ))}
          {data.column_totals && (
            <tr>
              <th scope="row">{t("Total")}</th>
              {data.column_totals.map((n, j) => (
                <td key={data.columns[j]} className="num">
                  {cellOf(n, minimum)}
                </td>
              ))}
              {data.row_totals && <td />}
            </tr>
          )}
        </tbody>
      </table>
    </div>
  );
}
