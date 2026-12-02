// A calculated question's formula, in the page (the server's is Ferrum's `ferrum_calc::formula`, which decides): `+ - * /`,
// parentheses, numbers, `[key]` references and `round(x[, places])`, `abs`, `min`, `max`, `coalesce`. Exact: numbers are
// kept as fractions of big integers, so 0.1 + 0.2 is 0.3. Anything missing, or a division by zero, is empty (null).

/** A fraction n/d, d > 0. */
interface Q {
  n: bigint;
  d: bigint;
}

type F =
  | { t: "num"; v: Q }
  | { t: "ref"; key: string }
  | { t: "neg"; x: F }
  | { t: "op"; op: string; a: F; b: F }
  | { t: "call"; f: "round" | "abs" | "min" | "max" | "coalesce"; args: F[] };

const MAX_TEXT = 500;
const MAX_DEPTH = 32;
const ARITY: Record<string, [number, number]> = { round: [1, 2], abs: [1, 1], min: [2, 10], max: [2, 10], coalesce: [1, 10] };

const gcd = (a: bigint, b: bigint): bigint => {
  a = a < 0n ? -a : a;
  b = b < 0n ? -b : b;
  while (b) [a, b] = [b, a % b];
  return a || 1n;
};
const q = (n: bigint, d: bigint): Q => {
  if (d < 0n) [n, d] = [-n, -d];
  const g = gcd(n, d);
  return { n: n / g, d: d / g };
};

/** A decimal written as text ("12.50", "-3", "1e2" is not one) as a fraction; null when it is not a number. */
export function parseDecimal(text: string): Q | null {
  const m = /^\s*(-)?(\d*)(?:\.(\d*))?\s*$/.exec(text);
  if (!m || (!m[2] && !m[3])) return null;
  const frac = m[3] ?? "";
  const n = BigInt((m[2] || "0") + frac) * (m[1] ? -1n : 1n);
  return q(n, 10n ** BigInt(frac.length));
}

const cmp = (a: Q, b: Q) => (a.n * b.d < b.n * a.d ? -1 : a.n * b.d > b.n * a.d ? 1 : 0);

/** `x` rounded to `places`, halves away from zero. */
export function roundQ(x: Q, places: number): Q {
  const scale = 10n ** BigInt(places);
  const num = x.n * scale;
  const neg = num < 0n;
  const abs = neg ? -num : num;
  let whole = abs / x.d;
  if ((abs % x.d) * 2n >= x.d) whole += 1n;
  return q(neg ? -whole : whole, scale);
}

/** `x` rounded to `places` as the server keeps it: decimal text without trailing zeros ("17.5", "4", "-0.13"). */
export function show(x: Q, places: number): string {
  const r = roundQ(x, places);
  const scale = 10n ** BigInt(places);
  const scaled = (r.n * scale) / r.d;
  const neg = scaled < 0n;
  const digits = (neg ? -scaled : scaled).toString().padStart(places + 1, "0");
  const text = (places ? `${digits.slice(0, -places)}.${digits.slice(-places)}` : digits).replace(/\.?0+$/, (m) => (m.startsWith(".") || places ? "" : m));
  return neg && scaled !== 0n ? `-${text}` : text;
}

/** The exact sum of decimals written as text; null for none. */
export function sum(values: string[]): string | null {
  const qs = values.map(parseDecimal).filter((v): v is Q => v !== null);
  if (!qs.length) return null;
  const total = qs.reduce((a, b) => q(a.n * b.d + b.n * a.d, a.d * b.d));
  return show(total, 12);
}

/** A formula read, or the reason it is not one. `known` says whether a reference names something it may read. */
export function parseFormula(text: string, known: (key: string) => boolean): F | string {
  if (text.length > MAX_TEXT) return `a formula is at most ${MAX_TEXT} characters`;
  let at = 0;
  let depth = 0;
  const space = () => {
    while (at < text.length && /\s/.test(text[at])) at++;
  };
  const peek = () => (space(), text[at]);
  const fail = (m: string): never => {
    throw new Error(m);
  };
  const expect = (c: string) => (peek() === c ? at++ : fail(`expected '${c}' at ${at + 1}`));
  const expr = (): F => {
    if (++depth > MAX_DEPTH) fail("the formula is nested too deeply");
    let left = term();
    for (let c = peek(); c === "+" || c === "-"; c = peek()) {
      at++;
      left = { t: "op", op: c, a: left, b: term() };
    }
    depth--;
    return left;
  };
  const term = (): F => {
    let left = unary();
    for (let c = peek(); c === "*" || c === "/"; c = peek()) {
      at++;
      left = { t: "op", op: c, a: left, b: unary() };
    }
    return left;
  };
  const unary = (): F => {
    if (peek() === "-") {
      at++;
      if (++depth > MAX_DEPTH) fail("the formula is nested too deeply");
      const x = unary();
      depth--;
      return { t: "neg", x };
    }
    return primary();
  };
  const primary = (): F => {
    const c = peek();
    if (c === undefined) return fail("the formula ends too soon");
    if (c === "(") {
      at++;
      const x = expr();
      expect(")");
      return x;
    }
    if (c === "[") {
      const end = text.indexOf("]", at + 1);
      if (end < 0) fail("a '[' has no closing ']'");
      const key = text.slice(at + 1, end).trim();
      at = end + 1;
      if (!known(key)) fail(`[${key}] is not an earlier question`);
      return { t: "ref", key };
    }
    if (/[0-9.]/.test(c)) {
      const start = at;
      while (at < text.length && /[0-9.]/.test(text[at])) at++;
      const v = parseDecimal(text.slice(start, at));
      return v ? { t: "num", v } : fail(`'${text.slice(start, at)}' is not a number`);
    }
    if (/[A-Za-z]/.test(c)) {
      const start = at;
      while (at < text.length && /[A-Za-z0-9_]/.test(text[at])) at++;
      const name = text.slice(start, at).toLowerCase();
      const arity = ARITY[name];
      if (!arity) fail(`unknown function ${name}`);
      expect("(");
      const args = [expr()];
      while (peek() === ",") {
        at++;
        args.push(expr());
      }
      expect(")");
      if (args.length < arity[0] || args.length > arity[1]) fail(`${name} takes ${arity[0]} to ${arity[1]} values`);
      return { t: "call", f: name as "round", args };
    }
    return fail(`unexpected '${c}' at ${at + 1}`);
  };
  try {
    const f = expr();
    space();
    if (at < text.length) return `unexpected '${text[at]}' at ${at + 1}`;
    return f;
  } catch (e) {
    return (e as Error).message;
  }
}

/** The formula's value over `row` (key → number or decimal text); null when anything it needs is missing. */
export function evalFormula(f: F, row: Record<string, unknown>): Q | null {
  switch (f.t) {
    case "num":
      return f.v;
    case "ref": {
      const v = row[f.key];
      return typeof v === "number" && Number.isFinite(v) ? parseDecimal(String(v)) : typeof v === "string" ? parseDecimal(v) : null;
    }
    case "neg": {
      const x = evalFormula(f.x, row);
      return x && { n: -x.n, d: x.d };
    }
    case "op": {
      const a = evalFormula(f.a, row);
      const b = evalFormula(f.b, row);
      if (!a || !b) return null;
      if (f.op === "+") return q(a.n * b.d + b.n * a.d, a.d * b.d);
      if (f.op === "-") return q(a.n * b.d - b.n * a.d, a.d * b.d);
      if (f.op === "*") return q(a.n * b.n, a.d * b.d);
      return b.n === 0n ? null : q(a.n * b.d, a.d * b.n);
    }
    case "call": {
      if (f.f === "coalesce") {
        for (const a of f.args) {
          const v = evalFormula(a, row);
          if (v) return v;
        }
        return null;
      }
      const vals = f.args.map((a) => evalFormula(a, row));
      if (f.f === "round") {
        if (!vals[0]) return null;
        const p = vals[1] ?? { n: 0n, d: 1n };
        if (!p || p.d !== 1n || p.n < 0n || p.n > 12n) return null;
        return roundQ(vals[0], Number(p.n));
      }
      if (vals.some((v) => !v)) return null;
      const all = vals as Q[];
      if (f.f === "abs") return { n: all[0].n < 0n ? -all[0].n : all[0].n, d: all[0].d };
      return all.reduce((m, v) => ((f.f === "min" ? cmp(v, m) < 0 : cmp(v, m) > 0) ? v : m));
    }
  }
}
