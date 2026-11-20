import { describe, expect, it } from "vitest";
import { evalFormula, parseFormula, show } from "./formula";
import vectors from "./formula.vectors.json";

describe("a calculated answer in the page", () => {
  it("gives what the server gives (src/answers.rs formula_vectors_match_the_page)", () => {
    for (const v of vectors) {
      const f = parseFormula(v.formula, () => true);
      if (typeof f === "string") throw new Error(`${v.formula}: ${f}`);
      const x = evalFormula(f, v.row as Record<string, unknown>);
      expect(x ? show(x, v.decimals) : null, v.formula).toBe(v.value);
    }
  });
  it("names mistakes", () => {
    expect(parseFormula("[a] +", () => true)).toContain("ends too soon");
    expect(parseFormula("sqrt([a])", () => true)).toContain("unknown function sqrt");
    expect(parseFormula("[later] * 2", (k) => k !== "later")).toContain("[later]");
  });
});
