// A form being answered, page by page or one question at a time as the form says. Questions
// appear and go away with the answers before them (the server decides the same way, and is the
// judge); each page is checked when the person moves on, in plain words under the question;
// what they typed is kept in the tab, so a page that expired or was reloaded loses nothing; and
// sending is safe to repeat (the same session sends once). The builder previews a form here too.

import { ArrowLeft, ArrowRight, Lock, Send } from "lucide-react";
import { type CSSProperties, type FormEvent, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError, errorMessage, formatDateTime, t as tr, isolate } from "@ferrum/client";
import { Spinner } from "@ferrum/kit";
import { accentVars } from "./accent";
import { Notice, Thanks } from "./Done";
import { Field, useBase } from "./Fields";
import { type Answers, check, clearDraft, initial, loadDraft, normalize, pagesOf, payload, type Raw, refusedAnswers, saveDraft, uploadBytes, UPLOAD_LIMIT, walk, zonedNow } from "./flow";
import { answerable, type PForm, type PQuestion, type Receipt } from "./model";
import { fill } from "./pipe";
import { answerText } from "./stats";
import { ALREADY, closedState, loginPath, Refreshed } from "./site";

export interface RunnerProps {
  form: PForm;
  prefill?: Record<string, unknown>;
  /** The workspace's time zone: what `today` and `now` mean to the conditions, and date-times. */
  zone: string;
  workspace?: string;
  /** Sends the answers (and the hidden field's value, which people leave empty). */
  send: (answers: Record<string, unknown>, honeypot: string) => Promise<Receipt>;
  /** Where the answers are kept while the page is open. */
  keep?: { tenant: string; slug: string };
  /** The builder's view: nothing is kept or sent, and a quiz offers no link. */
  preview?: boolean;
  /** The address of a quiz result for its token, to come back to. */
  resultLink?: (token: string) => string;
  /** The answers kept for this respondent on the server, opened by the link they were given to finish. */
  resumed?: { answers: Record<string, unknown>; page?: string | null } | null;
  /** Keeps the answers so far on the server and gives the link to finish by (a form that allows it). */
  later?: (answers: Record<string, unknown>, page: string, email: string) => Promise<{ link: string; mailed: boolean }>;
  /** The address that changes a response, for its token (a form that allows it). */
  editLink?: (token: string) => string;
  /** The form's other languages: choosing one opens the form in it (none: its own). */
  onLanguage?: (code: string | null) => void;
}

/** "Save and finish later": nothing yet, the email asked for, or saved (with the link). */
type Later = null | { email: string; busy: boolean; link: string | null; mailed: boolean };

/** A language by its own name, as the browser knows it. */
function languageName(code: string): string {
  try {
    return new Intl.DisplayNames([code], { type: "language" }).of(code) ?? code;
  } catch {
    return code;
  }
}

type Phase = { kind: "filling" } | { kind: "sending" } | { kind: "done"; receipt: Receipt } | { kind: "ended"; already: boolean; message: string };

const hide = (e: { currentTarget: HTMLElement }) => (e.currentTarget.hidden = true);

const reducedMotion = () => typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

export function Runner({ form, prefill, zone, workspace, send, keep, preview, resultLink, resumed, later, editLink, onLanguage }: RunnerProps) {
  const base = useBase();
  const layout = form.layout ?? "pages";
  // What the server kept for this person's link wins over what the tab kept.
  const kept = useMemo(() => (keep && !preview && !resumed ? loadDraft(keep.tenant, keep.slug) : null), [keep, preview, resumed]);
  const [answers, setAnswers] = useState<Answers>(() => ({ ...initial(form, { ...(prefill ?? {}), ...(resumed?.answers ?? {}) }, zone), ...(kept?.answers ?? {}) }));
  const [pageId, setPageId] = useState<string | null>(resumed?.page ?? kept?.page ?? null);
  const [laterState, setLaterState] = useState<Later>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [phase, setPhase] = useState<Phase>({ kind: "filling" });
  const [banner, setBanner] = useState<{ tone: "error" | "info"; text: ReactNode } | null>(null);
  const [honeypot, setHoneypot] = useState("");
  const [restored, setRestored] = useState(() => !!kept && Object.keys(kept.answers).length > 0);
  const section = useRef<HTMLElement>(null);

  const walked = useMemo(() => walk(form, answers, zonedNow(zone)), [form, answers, zone]);
  const shown = walked.shown;
  // Labels and help may show earlier answers ({{key}}): as text, never markup.
  const pipedQuestion = useCallback(
    (q: PQuestion): PQuestion => {
      if (!q.label.includes("{{") && !q.help_text?.includes("{{")) return q;
      const value = (name: string) => {
        const p = form.questions.find((x) => x.key === name);
        if (!p) return undefined;
        if (p.type === "calculated") return walked.computed[name];
        const n = normalize(p, answers[name]);
        return n.kind === "ok" ? answerText(p.type, n.value, p.rows) : undefined;
      };
      return { ...q, label: fill(q.label, value), help_text: q.help_text ? fill(q.help_text, value) : q.help_text };
    },
    [form, answers, walked],
  );
  const pages = useMemo(() => pagesOf(form, shown, layout), [form, shown, layout]);
  const index = Math.max(0, pages.findIndex((p) => p.id === pageId));
  const page = pages[index] ?? { id: "end", title: null, items: [] };
  const last = index >= pages.length - 1;
  const many = pages.length > 1;
  const sending = phase.kind === "sending";

  const setAnswer = useCallback((key: string, v: Raw) => {
    setAnswers((a) => ({ ...a, [key]: v }));
    setErrors((e) => {
      if (!(key in e)) return e;
      const { [key]: _fixed, ...rest } = e;
      return rest;
    });
  }, []);

  // Leaving a typed answer: a mistake shows now, an empty answer waits for Next.
  const commit = (key: string) => {
    const q = form.questions.find((x) => x.key === key);
    const n = q ? normalize(q, answers[key]) : null;
    if (q && n?.kind === "error") setErrors((e) => ({ ...e, [key]: n.message }));
  };

  // What was typed stays in the tab (not in preview, and never an upload).
  useEffect(() => {
    if (!keep || preview || phase.kind === "done") return;
    const t = setTimeout(() => saveDraft(keep.tenant, keep.slug, { answers, page: page.id }), 300);
    return () => clearTimeout(t);
  }, [answers, page.id, keep, preview, phase.kind]);

  const focusQuestion = useCallback(
    (key: string) => {
      const el = document.getElementById(`${base}-${key}`);
      if (!el) return;
      el.scrollIntoView({ block: "center", behavior: reducedMotion() ? "auto" : "smooth" });
      el.querySelector<HTMLElement>("input:not([type=hidden]), select, textarea, button")?.focus({ preventScroll: true });
    },
    [base],
  );

  // The top: the page's, or in the builder's preview the phone's own scroll.
  const toTop = () => {
    const behavior = reducedMotion() ? "auto" : "smooth";
    const box = preview ? section.current?.closest<HTMLElement>("[data-scroll]") : null;
    if (box) box.scrollTo({ top: 0, behavior });
    else if (!preview) window.scrollTo({ top: 0, behavior });
  };

  // A new page starts at its top, with focus on it for keyboards and screen readers.
  const arrived = useRef(false);
  useEffect(() => {
    if (!arrived.current) {
      arrived.current = true;
      return;
    }
    toTop();
    section.current?.focus({ preventScroll: true });
    if (layout === "single" && typeof matchMedia === "function" && matchMedia("(pointer: fine)").matches) {
      section.current?.querySelector<HTMLElement>("input:not([type=hidden]):not([type=radio]):not([type=checkbox]), textarea, select")?.focus({ preventScroll: true });
    }
  }, [page.id, layout, preview]);

  const go = (i: number) => {
    const to = pages[i];
    if (!to) return;
    setBanner(null);
    setPageId(to.id);
  };

  // Keeps what is answered so far on the server (checked answer by answer there; files are never kept).
  const saveLater = async () => {
    if (!later || !laterState) return;
    setLaterState({ ...laterState, busy: true });
    setBanner(null);
    try {
      const now = await payload(form, shown.map((s, i) => s && form.questions[i].type !== "file"), answers);
      const saved = await later(now, page.id, laterState.email.trim());
      setLaterState({ ...laterState, busy: false, link: saved.link, mailed: saved.mailed });
    } catch (e) {
      setLaterState({ ...laterState, busy: false });
      setBanner({ tone: "error", text: e instanceof ApiError && e.status === 429 ? tr("Too many saves just now. Wait a moment, then try again.") : e instanceof ApiError && e.status === 409 ? tr("These answers were changed in another tab or window. Reload this page to see them.") : errorMessage(e) });
    }
  };

  const submit = async () => {
    setPhase({ kind: "sending" });
    setBanner(null);
    try {
      if (uploadBytes(form, shown, answers) > UPLOAD_LIMIT) throw new Error(tr("The files are too large to send together. Remove one, or choose smaller files."));
      const receipt = await send(await payload(form, shown, answers), honeypot);
      if (keep && !preview) clearDraft(keep.tenant, keep.slug);
      setPhase({ kind: "done", receipt });
      if (!preview) window.scrollTo({ top: 0 });
    } catch (e) {
      setPhase({ kind: "filling" });
      fail(e);
    }
  };

  const fail = (e: unknown) => {
    if (e instanceof Refreshed) {
      setBanner({ tone: "info", text: tr("This page had been open for a long time, so it was refreshed. Your answers are still here: press Send once more.") });
      return;
    }
    if (!(e instanceof ApiError)) {
      setBanner({ tone: "error", text: errorMessage(e) });
      return;
    }
    if (e.status === 422) {
      const refused = refusedAnswers(form, e.fields, pages);
      const n = Object.keys(refused.errors).length;
      if (refused.first) {
        setErrors(refused.errors);
        if (refused.pageId) setPageId(refused.pageId);
        setBanner({ tone: "error", text: (n === 1 ? tr("One answer could not be accepted. Please look again.") : tr("{n} answers could not be accepted. Please look again.", { n })) });
        const first = refused.first;
        setTimeout(() => focusQuestion(first), 60);
      } else setBanner({ tone: "error", text: refused.rest[0] ?? e.message });
    } else if (e.status === 409) setPhase({ kind: "ended", already: e.message === ALREADY, message: e.message });
    else if (e.status === 401)
      setBanner({
        tone: "error",
        text: (
          <>
            {tr("You need to sign in to answer this form.")} <a href={loginPath(window.location.pathname + window.location.search)}>{tr("Sign in")}</a>
          </>
        ),
      });
    else if (e.status === 0) setBanner({ tone: "error", text: tr("We could not reach the server. Your answers are safe here: check your connection and press Send again.") });
    else if (e.status === 429) setBanner({ tone: "error", text: tr("Too many tries just now. Wait a moment, then press Send again.") });
    else setBanner({ tone: "error", text: e.message });
  };

  const advance = async () => {
    if (phase.kind !== "filling") return;
    const found = check(form, page.items, answers);
    const keys = Object.keys(found);
    if (keys.length) {
      setErrors(found);
      setBanner({ tone: "error", text: keys.length === 1 ? tr("One question needs another look.") : tr("{length} questions need another look.", { length: keys.length }) });
      const first = page.items.map((i) => form.questions[i].key).find((k) => k in found);
      if (first) focusQuestion(first);
      return;
    }
    if (last) await submit();
    else go(index + 1);
  };

  // One question at a time: choosing an answer moves on (except from the last question, which
  // sends), after a beat so the choice is seen.
  const advancing = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const latest = useRef(advance);
  latest.current = advance;
  useEffect(() => () => clearTimeout(advancing.current), []);
  useEffect(() => clearTimeout(advancing.current), [page.id]);
  const picked = layout === "single" && !last ? () => (clearTimeout(advancing.current), (advancing.current = setTimeout(() => void latest.current(), reducedMotion() ? 120 : 320))) : undefined;

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void advance();
  };

  const accent = accentVars(form.theme.accent_color) as CSSProperties | undefined;
  const footer = workspace ? (form.access === "Internal" ? tr("Only for people in {workspace}.", { workspace }) : tr("Collected for {workspace}.", { workspace })) : undefined;

  if (phase.kind === "done") {
    return (
      <Frame accent={accent} footer={footer} preview={preview}>
        <Thanks
          receipt={phase.receipt}
          form={form}
          preview={preview}
          resultLink={phase.receipt.result_token && resultLink && !preview ? resultLink(phase.receipt.result_token) : undefined}
          editLink={phase.receipt.edit_token && editLink && !preview ? editLink(phase.receipt.edit_token) : undefined}
          onAgain={() => {
            setAnswers(initial(form, prefill ?? {}, zone));
            setPageId(null);
            setErrors({});
            setPhase({ kind: "filling" });
          }}
        />
      </Frame>
    );
  }
  if (phase.kind === "ended") {
    const closed = closedState(phase.message);
    return (
      <Frame accent={accent} footer={footer} preview={preview}>
        <Notice icon={<Lock size={26} />} title={phase.already ? tr("You have already responded") : closed.title}>
          <p>{phase.already ? tr("This form takes one response from each person, and yours was received. Thank you.") : closed.body}</p>
        </Notice>
      </Frame>
    );
  }

  const firstPage = index === 0;
  const single = layout === "single";
  return (
    <Frame accent={accent} footer={footer} preview={preview}>
      <form className="fr-form" onSubmit={onSubmit} noValidate>
        {many && (
          <div className="fr-top">
            <div className="fr-progress" role="progressbar" aria-label={tr("Progress")} aria-valuemin={1} aria-valuemax={pages.length} aria-valuenow={index + 1} aria-valuetext={single ? tr("Question {value} of {length}", { value: index + 1, length: pages.length }) : tr("Page {value} of {length}", { value: index + 1, length: pages.length })}>
              <span style={{ width: `${((index + 1) / pages.length) * 100}%` }} />
            </div>
            <p className="fr-step faint">
              {single ? tr("Question {value} of {length}", { value: index + 1, length: pages.length }) : tr("Page {value} of {length}", { value: index + 1, length: pages.length })}
            </p>
          </div>
        )}
        <p className="sr-only" aria-live="polite">
          {many ? (single ? tr("Question {value} of {length}{value2}", { value: index + 1, length: pages.length, value2: page.title ? `: ${page.title}` : "" }) : tr("Page {value} of {length}{value2}", { value: index + 1, length: pages.length, value2: page.title ? `: ${page.title}` : "" })) : ""}
        </p>
        {firstPage ? (
          <header className="fr-head">
            {form.theme.logo && <img className="fr-logo" src={form.theme.logo} alt={workspace ?? ""} onError={hide} />}
            <h1 className="fr-title">{isolate(form.title)}</h1>
            {form.description && <p className="fr-desc">{isolate(form.description)}</p>}
            {onLanguage && !!form.languages?.length && (
              <label className="fr-lang">
                <span className="sr-only">{tr("Language")}</span>
                <select className="select" value={form.language ?? ""} onChange={(e) => onLanguage(e.target.value || null)}>
                  <option value="">{tr("Original language")}</option>
                  {form.languages.map((code) => (
                    <option key={code} value={code}>
                      {isolate(languageName(code))}
                    </option>
                  ))}
                </select>
              </label>
            )}
            {(form.anonymous || form.closes_at) && (
              <p className="fr-facts faint">
                {form.anonymous && (
                  <span>
                    <Lock size={13} aria-hidden="true" /> {tr("Your answers are kept without your name, email or network address, and with the day only.")}
                  </span>
                )}
                {form.closes_at && <span>{tr("Open until")} {isolate(formatDateTime(form.closes_at))}.</span>}
              </p>
            )}
          </header>
        ) : (
          <p className="fr-running faint">{isolate(form.title)}</p>
        )}
        {restored && (
          <p className="fr-restored">
            {tr("We kept the answers you had typed.")}{isolate(" ")}
            <button
              type="button"
              className="link-btn"
              onClick={() => {
                setAnswers(initial(form, prefill ?? {}, zone));
                setPageId(null);
                setErrors({});
                setRestored(false);
                if (keep) clearDraft(keep.tenant, keep.slug);
              }}
            >
              {tr("Start again")}
            </button>
          </p>
        )}
        <section key={page.id} ref={section} className="fr-page" tabIndex={-1} aria-label={page.title ?? (many ? (single ? tr("Question {value}", { value: index + 1 }) : tr("Page {value}", { value: index + 1 })) : form.title)}>
          {page.title && <h2 className="fr-page-title">{isolate(page.title)}</h2>}
          {page.items.some((i) => form.questions[i].required && form.questions[i].type !== "checkbox") && (
            <p className="fr-legend faint">
              <span className="req" aria-hidden="true">
                *
              </span>{isolate(" ")}
              {tr("needs an answer")}
            </p>
          )}
          {!page.items.length && <p className="muted">{tr("Nothing more to ask. Press Send to finish.")}</p>}
          <div className="fr-questions">
            {page.items.map((i) => {
              const q = pipedQuestion(form.questions[i]);
              return (
                <Field
                  key={q.key}
                  q={q}
                  computed={walked.computed[q.type === "payment" ? (q.amount_question ?? q.key) : q.key]}
                  currency={form.payment?.currency}
                  id={`${base}-${q.key}`}
                  zone={zone}
                  value={answers[q.key]}
                  error={errors[q.key]}
                  onChange={(v) => setAnswer(q.key, v)}
                  onCommit={() => answerable(q.type) && commit(q.key)}
                  onPick={picked}
                />
              );
            })}
          </div>
        </section>
        {/* A field only bots fill in: people never see it, and the server keeps what it catches apart. */}
        <div className="fr-hp" aria-hidden="true">
          <label>
            {tr("Leave this field empty")}
            <input type="text" name="hp_site" tabIndex={-1} autoComplete="off" value={honeypot} onChange={(e) => setHoneypot(e.target.value)} />
          </label>
        </div>
        {banner && (
          <p className="fr-banner" data-tone={banner.tone} role={banner.tone === "error" ? "alert" : "status"}>
            {banner.text}
          </p>
        )}
        {later && !preview && (
          <div className="fr-later">
            {!laterState ? (
              <button type="button" className="link-btn" onClick={() => setLaterState({ email: "", busy: false, link: null, mailed: false })}>
                {tr("Save and finish later")}
              </button>
            ) : laterState.link ? (
              <div className="fr-later-saved" role="status">
                <p>{laterState.mailed ? tr("We sent the link to your email. Anyone with it can see your answers: keep it to yourself.") : tr("Your answers are saved. Anyone with this link can see them: keep it to yourself.")}</p>
                <input className="input" readOnly value={laterState.link} aria-label={tr("Link to finish later")} onFocus={(e) => e.currentTarget.select()} />
                <button
                  type="button"
                  className="btn btn-default btn-sm"
                  onClick={() => {
                    const link = laterState.link ?? "";
                    navigator.clipboard?.writeText(link).then(
                      () => setBanner({ tone: "info", text: tr("Link copied") }),
                      () => setBanner({ tone: "info", text: link }),
                    );
                  }}
                >
                  {tr("Copy the link")}
                </button>
              </div>
            ) : (
              <div className="fr-later-form">
                <label>
                  <span>{tr("Your email, to send the link to (optional)")}</span>
                  <input className="input" type="email" autoComplete="email" value={laterState.email} onChange={(e) => setLaterState({ ...laterState, email: e.target.value })} />
                </label>
                <button type="button" className="btn btn-default btn-sm" disabled={laterState.busy} aria-busy={laterState.busy || undefined} onClick={() => void saveLater()}>
                  {laterState.busy ? tr("Saving…") : tr("Save")}
                </button>
                <button type="button" className="link-btn" disabled={laterState.busy} onClick={() => setLaterState(null)}>
                  {tr("Cancel")}
                </button>
              </div>
            )}
          </div>
        )}
        <div className="fr-bar">
          {index > 0 && (
            <button type="button" className="btn btn-default btn-md" disabled={sending} onClick={() => go(index - 1)}>
              <ArrowLeft size={16} aria-hidden="true" />
              {tr("Back")}
            </button>
          )}
          <span className="spacer" />
          <button type="submit" className="btn btn-primary btn-md" disabled={sending} aria-busy={sending || undefined}>
            {sending ? <Spinner small /> : last ? <Send size={16} aria-hidden="true" /> : null}
            {sending ? tr("Sending…") : last ? tr("Send") : tr("Next")}
            {!sending && !last && <ArrowRight size={16} aria-hidden="true" />}
          </button>
        </div>
      </form>
    </Frame>
  );
}

/** The page's sheet: the form's colour, a column that holds its width, who is asking. */
export function Frame({ accent, footer, preview, children }: { accent?: CSSProperties; footer?: string; preview?: boolean; children: ReactNode }) {
  const note = footer && !preview ? <p className="fr-foot faint">{isolate(footer)}</p> : null;
  return (
    <div className="fr" style={accent} data-preview={preview ? "" : undefined}>
      {preview && <p className="fr-preview">{tr("Preview. Nothing you answer here is sent or kept.")}</p>}
      {/* The page's one main region; in the builder's preview it is inside the builder's. */}
      {preview ? (
        <div className="fr-sheet">{children}</div>
      ) : (
        <main className="fr-sheet" id="main">
          {children}
          {note}
        </main>
      )}
    </div>
  );
}
