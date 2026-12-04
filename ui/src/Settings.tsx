// A form's settings: who may answer and how often, when, what happens after, who is told, how it
// looks, how a quiz is marked, and the record each response can create. Whatever the server
// refuses on save shows under the setting it is about.

import { Plus, Trash2, Upload, X } from "lucide-react";
import { type ReactNode, useId, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, docPath, errorMessage, fromZonedInput, shownTimeZone, t as tr, isolate, toZonedInput } from "@ferrum/client";
import { Field, Spinner, toast } from "@ferrum/kit";
import { useEntityMeta, useMetaIndex } from "@ferrum/records";
import { alwaysShown, fits, lines, type QRow } from "./rows";
import type { Fields, MapRow } from "./formdoc";
import { hexOf } from "./accent";

function Section({ title, hint, children }: { title: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <section className="fm-section">
      <h2 className="fm-section-title">{isolate(title)}</h2>
      {hint && <p className="muted fm-section-hint">{hint}</p>}
      <div className="fm-section-body">{children}</div>
    </section>
  );
}

export function Seg<T extends string>({ value, options, onChange, label }: { value: T; options: [T, string][]; onChange: (v: T) => void; label: string }) {
  return (
    <div className="segmented" role="group" aria-label={label}>
      {options.map(([v, text]) => (
        <button key={v} type="button" aria-pressed={value === v} onClick={() => onChange(v)}>
          {isolate(text)}
        </button>
      ))}
    </div>
  );
}

// ───────────────────────────── the record a response creates ─────────────────────────────

const OWN = ["Form", "FormResponse", "FormsSettings"];
/** A line of the mapping that takes a fixed value: it has neither a question nor, yet, a value
 *  (a blank is sent as nothing, so the line only waits to be filled in). */
const FIXED = "\u0001fixed";

function Mapping({ fields, set, rows, error }: { fields: Fields; set: (p: Partial<Fields>) => void; rows: QRow[]; error?: string }) {
  const index = useMetaIndex().data;
  const entity = useEntityMeta(fields.target_entity || undefined).data;
  const id = useId();
  const targets = (index?.entities ?? []).filter((e) => (e.kind === "master" || e.kind === "document") && e.permissions.create !== "none" && !OWN.includes(e.name));
  const writable = (entity?.fields ?? []).filter((f) => !f.read_only && !f.computed && f.can_write !== false && f.type !== "table" && f.type !== "secret" && !f.hidden);
  const questions = rows.filter((r) => r.question_type !== "page_break" && r.question_type !== "statement");
  const map = fields.field_map;
  const setRow = (i: number, p: Partial<MapRow>) => set({ field_map: map.map((r, j) => (j === i ? { ...r, ...p } : r)) });
  const missing = writable.filter((f) => f.required && !f.default && !f.default_expr && !map.some((m) => m.target_field === f.name));
  return (
    <div className="fm-stack">
      <Field label={tr("Create a record from each response")} htmlFor={`${id}-entity`} hint={tr("Each response can become, for example, a lead or a ticket.")} error={error}>
        <select id={`${id}-entity`} className="select" value={fields.target_entity} onChange={(e) => set({ target_entity: e.target.value, field_map: e.target.value === fields.target_entity ? map : [] })}>
          <option value="">{tr("No record")}</option>
          {fields.target_entity && !targets.some((t) => t.name === fields.target_entity) && <option value={fields.target_entity}>{isolate(fields.target_entity)}</option>}
          {targets.map((t) => (
            <option key={t.name} value={t.name}>
              {isolate(t.label)}
            </option>
          ))}
        </select>
      </Field>
      {fields.target_entity && (
        <>
          {!entity ? (
            <p className="muted">{tr("Loading the fields…")}</p>
          ) : (
            <>
              <table className="fm-map">
                <thead>
                  <tr>
                    <th scope="col">{tr("Field of the")} {isolate(entity.label.toLowerCase())}</th>
                    <th scope="col">{tr("Filled from")}</th>
                    <th scope="col">
                      <span className="sr-only">{tr("Remove")}</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {map.map((m, i) => {
                    const f = writable.find((x) => x.name === m.target_field);
                    return (
                      <tr key={i}>
                        <td>
                          <select className="select" aria-label={tr("Field")} value={m.target_field} onChange={(e) => setRow(i, { target_field: e.target.value })}>
                            <option value="">{tr("Choose a field…")}</option>
                            {m.target_field && !writable.some((f) => f.name === m.target_field) && <option value={m.target_field}>{isolate(m.target_field)}</option>}
                            {writable.map((f) => (
                              <option key={f.name} value={f.name}>
                                {isolate(f.label)}
                                {f.required ? " *" : ""}
                              </option>
                            ))}
                          </select>
                        </td>
                        <td>
                          <div className="fm-from">
                            <select className="select" aria-label={tr("Filled from")} value={m.question || (m.value ? FIXED : "")} onChange={(e) => setRow(i, e.target.value === FIXED ? { question: "", value: m.value || " " } : { question: e.target.value, value: "" })}>
                              <option value="">{tr("Choose…")}</option>
                              <option value={FIXED}>{tr("A fixed value")}</option>
                              {questions
                                .filter((q) => q.key === m.question || !f || fits(f, q))
                                .map((q) => (
                                  <option key={q.uid} value={q.key}>
                                    {q.label.trim() || q.key}
                                  </option>
                                ))}
                            </select>
                            {!m.question && m.value !== "" && <input className="input" aria-label={tr("Fixed value")} value={m.value.trim() === "" ? "" : m.value} onChange={(e) => setRow(i, { value: e.target.value || " " })} placeholder={tr("The value")} />}
                          </div>
                        </td>
                        <td>
                          <button type="button" className="icon-btn" aria-label={tr("Remove this line")} onClick={() => set({ field_map: map.filter((_, j) => j !== i) })}>
                            <Trash2 size={16} aria-hidden="true" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
              <div className="row">
                <button type="button" className="btn btn-default btn-sm" onClick={() => set({ field_map: [...map, { target_field: "", question: "", value: "" }] })}>
                  <Plus size={14} aria-hidden="true" /> {tr("Fill another field")}
                </button>
              </div>
              {missing.length > 0 && <p className="field-hint">{tr("Still needed by the")} {isolate(entity.label.toLowerCase())}: {isolate(missing.map((f) => f.label).join(", "))}.</p>}
            </>
          )}
        </>
      )}
    </div>
  );
}

// ───────────────────────────── the settings ─────────────────────────────

export interface SettingsProps {
  fields: Fields;
  set: (patch: Partial<Fields>) => void;
  rows: QRow[];
  formId: string;
  /** What the server refused, by setting. */
  errors: Record<string, string>;
}

/** Where a payment question is paid: Payments' account, and how long its page stays open. Shown only where Payments answers. */
function PaymentSettings({ id, f, set, errors }: { id: string; f: Fields; set: (p: Partial<Fields>) => void; errors: Record<string, string | undefined> }) {
  const accounts = useQuery({
    queryKey: ["payment-accounts"],
    queryFn: ({ signal }) => api.get<{ rows?: { id: string; account_name?: string | null }[] }>(docPath("PaymentAccount"), undefined, signal),
    retry: false,
    staleTime: 60_000,
  });
  if (accounts.isPending) return <Spinner />;
  if (accounts.isError) return null;
  const list = accounts.data?.rows ?? [];
  return (
    <Section title={tr("Payment")} hint={tr("A payment question is paid through one of Payments' accounts, in its currency.")}>
      <Field label={tr("Payment account")} htmlFor={`${id}-account`} error={errors.fpay_account}>
        <select id={`${id}-account`} className="select" value={f.fpay_account} onChange={(e) => set({ fpay_account: e.target.value })}>
          <option value="">{tr("Choose an account")}</option>
          {list.map((a) => (
            <option key={a.id} value={a.id}>
              {isolate(a.account_name || a.id)}
            </option>
          ))}
        </select>
      </Field>
      <Field label={tr("Payment page stays open (minutes)")} htmlFor={`${id}-minutes`} error={errors.payment_minutes}>
        <input id={`${id}-minutes`} className="input num" type="number" min={5} max={10080} inputMode="numeric" value={f.payment_minutes ?? ""} onChange={(e) => set({ payment_minutes: e.target.value === "" ? null : Number(e.target.value) })} />
      </Field>
    </Section>
  );
}

export function Settings({ fields: f, set, rows, formId, errors }: SettingsProps) {
  const id = useId();
  const [busy, setBusy] = useState(false);
  const emails = rows.filter((r) => r.question_type === "email");
  const upload = async (file: File | undefined) => {
    if (!file) return;
    if (!file.type.startsWith("image/")) {
      toast(tr("Choose a picture: PNG, JPG, GIF or WebP."), "error");
      return;
    }
    setBusy(true);
    try {
      const fd = new FormData();
      fd.append("file", file);
      fd.append("public", "true");
      fd.append("entity", "Form");
      fd.append("record_id", formId);
      const made = await api.post<{ id: string }>("/api/files", fd);
      set({ logo: `/files/public/${made.id}` });
    } catch (e) {
      toast(errorMessage(e), "error");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fm-settings">
      <Section title={tr("About this form")}>
        <Field label={tr("Description")} htmlFor={`${id}-description`} hint={tr("Shown under the title, before the first question.")} error={errors.description}>
          <textarea id={`${id}-description`} className="textarea" rows={3} maxLength={5000} value={f.description} onChange={(e) => set({ description: e.target.value })} />
        </Field>
        <div className="fm-grid">
          <Field label={tr("It is a")} error={errors.kind}>
            <Seg label={tr("Kind")} value={f.kind} options={[["Form", "Form"], ["Survey", "Survey"], ["Quiz", "Quiz"]]} onChange={(kind) => set({ kind })} />
          </Field>
          <Field label={tr("People go through it")} error={errors.layout}>
            <Seg label={tr("Layout")} value={f.layout} options={[["Pages", tr("Page by page")], ["One question at a time", tr("One question at a time")]]} onChange={(layout) => set({ layout })} />
          </Field>
        </div>
        <p className="field-hint">{tr("Page by page: page breaks end a page, and a form without any is one page.")}</p>
      </Section>

      <Section title={tr("Who can answer")}>
        <Field label={tr("Access")} error={errors.access}>
          <Seg label={tr("Access")} value={f.access} options={[["Public", tr("Anyone with the link")], ["Internal", tr("People signed in to this workspace")]]} onChange={(access) => set({ access, one_response_per: access === "Public" && f.one_response_per === "User" ? "" : f.one_response_per })} />
        </Field>
        <label className="check-field">
          <input type="checkbox" checked={f.anonymous} onChange={(e) => set({ anonymous: e.target.checked, ...(e.target.checked && f.one_response_per === "Email" ? { one_response_per: "" as const } : {}) })} />
          <span>{tr("Anonymous: keep no email, name or address with the answers")}</span>
        </label>
        {errors.anonymous && <p className="field-error">{isolate(errors.anonymous)}</p>}
        <Field label={tr("Limit each person to one response")} htmlFor={`${id}-one`} error={errors.one_response_per}>
          <select id={`${id}-one`} className="select" value={f.one_response_per} onChange={(e) => set({ one_response_per: e.target.value as Fields["one_response_per"] })}>
            <option value="">{tr("No limit")}</option>
            {!f.anonymous && <option value="Email">{tr("One per email address")}</option>}
            {f.access === "Internal" && <option value="User">{tr("One per signed-in person")}</option>}
          </select>
        </Field>
        {(f.one_response_per === "Email" || f.autoresponder) && !f.anonymous && (
          <Field
            label={tr("Which question holds their email")}
            htmlFor={`${id}-email`}
            hint={emails.length ? tr("It has to be required and shown to everyone.") : tr("Add an Email question first.")}
            error={errors.email_question}
          >
            <select id={`${id}-email`} className="select" value={f.email_question} onChange={(e) => set({ email_question: e.target.value })}>
              <option value="">{f.access === "Internal" && f.one_response_per === "Email" ? tr("The signed-in person's email") : tr("Choose a question…")}</option>
              {emails.map((q) => (
                <option key={q.uid} value={q.key} disabled={!q.required || !alwaysShown(rows, q.key)}>
                  {q.label.trim() || q.key}
                  {!q.required ? tr(" (not required)") : !alwaysShown(rows, q.key) ? tr(" (not always shown)") : ""}
                </option>
              ))}
            </select>
          </Field>
        )}
      </Section>

      {/* Times are shown and taken on the page's clock: the person's own zone, else the workspace's (the browser's while neither is known). */}
      <Section title={tr("When")} hint={tr("Times are in {zone}.", { zone: (shownTimeZone() ?? Intl.DateTimeFormat().resolvedOptions().timeZone).replace(/_/g, " ") })}>
        <div className="fm-grid">
          <Field label={tr("Opens")} htmlFor={`${id}-opens`} hint={tr("Blank: as soon as it is published.")} error={errors.opens_at}>
            <input id={`${id}-opens`} className="input" type="datetime-local" value={toZonedInput(f.opens_at)} onChange={(e) => set({ opens_at: fromZonedInput(e.target.value) })} />
          </Field>
          <Field label={tr("Closes")} htmlFor={`${id}-closes`} hint={tr("Blank: it stays open.")} error={errors.closes_at}>
            <input id={`${id}-closes`} className="input" type="datetime-local" value={toZonedInput(f.closes_at)} onChange={(e) => set({ closes_at: fromZonedInput(e.target.value) })} />
          </Field>
          <Field label={tr("Closes after")} htmlFor={`${id}-limit`} hint={tr("Responses. Blank: no limit.")} error={errors.response_limit}>
            <input id={`${id}-limit`} className="input num" type="number" min={1} inputMode="numeric" value={f.response_limit ?? ""} onChange={(e) => set({ response_limit: e.target.value === "" ? null : Number(e.target.value) })} />
          </Field>
        </div>
        <details className="fm-more">
          <summary>{tr("Spam protection")}</summary>
          <Field label={tr("Seconds a person needs to fill it in")} htmlFor={`${id}-fill`} hint={tr("Responses sent sooner are kept apart as spam. 0 turns it off.")} error={errors.min_fill_seconds}>
            <input id={`${id}-fill`} className="input num" type="number" min={0} max={3600} inputMode="numeric" value={f.min_fill_seconds ?? ""} onChange={(e) => set({ min_fill_seconds: e.target.value === "" ? null : Number(e.target.value) })} />
          </Field>
        </details>
      </Section>

      <Section title={tr("After someone answers")}>
        <Field label={tr("Thank-you message")} htmlFor={`${id}-thanks`} hint={tr("Blank: “Thank you! Your response was recorded.”")} error={errors.confirmation_message}>
          <textarea id={`${id}-thanks`} className="textarea" rows={3} maxLength={2000} value={f.confirmation_message} onChange={(e) => set({ confirmation_message: e.target.value })} />
        </Field>
        <Field label={tr("Then send them to")} htmlFor={`${id}-redirect`} hint={tr("A web address, such as your website. Blank: they stay on the thank-you.")} error={errors.redirect_url}>
          <input id={`${id}-redirect`} className="input" type="url" inputMode="url" placeholder="https://" value={f.redirect_url} onChange={(e) => set({ redirect_url: e.target.value })} />
        </Field>
        <Field label={tr("When it is closed, say")} htmlFor={`${id}-closed`} hint={tr("Shown to anyone who opens the link after it has closed or filled up.")} error={errors.closed_message}>
          <textarea id={`${id}-closed`} className="textarea" rows={2} maxLength={2000} value={f.closed_message} onChange={(e) => set({ closed_message: e.target.value })} />
        </Field>
      </Section>

      {rows.some((r) => r.question_type === "payment") && <PaymentSettings id={id} f={f} set={set} errors={errors} />}
      <Section title={tr("Coming back")} hint={tr("Nothing is kept for a person on an anonymous form, so these need a form that is not anonymous.")}>
        <label className="check-field">
          <input type="checkbox" checked={f.allow_save && !f.anonymous} disabled={f.anonymous} onChange={(e) => set({ allow_save: e.target.checked })} />
          <span>{tr("Let people save their answers and finish later, from a link")}</span>
        </label>
        {errors.allow_save && <p className="field-error">{isolate(errors.allow_save)}</p>}
        <Field label={tr("After sending, people can change their response")} htmlFor={`${id}-edit`} hint={tr("The answers they replace are kept. Not for forms with a file upload.")} error={errors.allow_edit}>
          <select id={`${id}-edit`} className="select" value={f.allow_edit} disabled={f.anonymous} onChange={(e) => set({ allow_edit: e.target.value as Fields["allow_edit"] })}>
            <option value="No">{tr("Never")}</option>
            <option value="Until Closed">{tr("Until the form closes")}</option>
            <option value="For Days">{tr("For a number of days")}</option>
          </select>
        </Field>
        {f.allow_edit === "For Days" && (
          <Field label={tr("Days after sending")} htmlFor={`${id}-edit-days`} error={errors.edit_days}>
            <input id={`${id}-edit-days`} className="input num" type="number" min={1} max={365} inputMode="numeric" value={f.edit_days ?? ""} onChange={(e) => set({ edit_days: e.target.value === "" ? null : Number(e.target.value) })} />
          </Field>
        )}
        <Field label={tr("Other languages")} htmlFor={`${id}-languages`} hint={tr("Codes separated by commas, such as fr, ar, hi. Then write the form's texts in each (Translate).")} error={errors.languages}>
          <input id={`${id}-languages`} className="input" value={f.languages} maxLength={200} onChange={(e) => set({ languages: e.target.value })} />
        </Field>
        {errors.translations && <p className="field-error">{isolate(errors.translations)}</p>}
      </Section>

      {f.kind === "Survey" && (
        <Section title={tr("Surveys other apps send")} hint={tr("Another app can ask a person for this survey about a ticket, an order or a visit, and hear the score back.")}>
          <div className="fm-grid">
            <Field label={tr("The score it gives back")} htmlFor={`${id}-metric`} error={errors.survey_metric}>
              <select id={`${id}-metric`} className="select" value={f.survey_metric} onChange={(e) => set({ survey_metric: e.target.value as Fields["survey_metric"], ...(e.target.value === "None" ? { metric_question: "" } : {}) })}>
                <option value="None">{tr("None")}</option>
                <option value="NPS">{tr("NPS (0 to 10)")}</option>
                <option value="CSAT">{tr("CSAT (a rating)")}</option>
                <option value="CES">{tr("CES (a rating)")}</option>
              </select>
            </Field>
            {f.survey_metric !== "None" && (
              <Field label={tr("Read from")} htmlFor={`${id}-metric-q`} error={errors.metric_question}>
                <select id={`${id}-metric-q`} className="select" value={f.metric_question} onChange={(e) => set({ metric_question: e.target.value })}>
                  <option value="">{tr("Choose a question…")}</option>
                  {rows.filter((r) => r.question_type === (f.survey_metric === "NPS" ? "nps" : "rating")).map((q) => (
                    <option key={q.uid} value={q.key}>
                      {q.label.trim() || q.key}
                    </option>
                  ))}
                </select>
              </Field>
            )}
          </div>
          <div className="fm-grid">
            <Field label={tr("Link works for (days)")} htmlFor={`${id}-inv-days`} hint={tr("Blank: 14.")} error={errors.invitation_days}>
              <input id={`${id}-inv-days`} className="input num" type="number" min={1} max={365} inputMode="numeric" value={f.invitation_days ?? ""} onChange={(e) => set({ invitation_days: e.target.value === "" ? null : Number(e.target.value) })} />
            </Field>
            <Field label={tr("Do not ask a person again within (days)")} htmlFor={`${id}-cool`} hint={tr("Blank or 0: no wait.")} error={errors.survey_cooldown_days}>
              <input id={`${id}-cool`} className="input num" type="number" min={0} max={3650} inputMode="numeric" value={f.survey_cooldown_days ?? ""} onChange={(e) => set({ survey_cooldown_days: e.target.value === "" ? null : Number(e.target.value) })} />
            </Field>
          </div>
          <Field label={tr("Words in the invitation")} htmlFor={`${id}-inv-msg`} error={errors.invitation_message}>
            <textarea id={`${id}-inv-msg`} className="textarea" rows={2} maxLength={2000} value={f.invitation_message} onChange={(e) => set({ invitation_message: e.target.value })} />
          </Field>
          {f.anonymous && (
            <Field label={tr("Groups results can be split by")} htmlFor={`${id}-groups`} hint={tr("Keys such as department, location, separated by commas. The invitation names them; no link can.")} error={errors.group_fields}>
              <input id={`${id}-groups`} className="input" value={f.group_fields} maxLength={500} onChange={(e) => set({ group_fields: e.target.value })} />
            </Field>
          )}
        </Section>
      )}

      <Section title={tr("Who is told")}>
        <label className="check-field">
          <input type="checkbox" checked={f.notify_on_response} onChange={(e) => set({ notify_on_response: e.target.checked })} />
          <span>{tr("Tell the owner of the form about each response")}</span>
        </label>
        <Field label={tr("Also tell")} htmlFor={`${id}-notify`} hint={tr("Email addresses of people in this workspace, one per line. They need to be able to read the responses.")} error={errors.notify_users}>
          <textarea id={`${id}-notify`} className="textarea" rows={2} defaultValue={f.notify_users.join("\n")} onChange={(e) => set({ notify_users: lines(e.target.value) })} />
        </Field>
        <label className="check-field">
          <input type="checkbox" checked={f.autoresponder} onChange={(e) => set({ autoresponder: e.target.checked })} />
          <span>{tr("Send each person an email thanking them")}</span>
        </label>
        {errors.autoresponder && <p className="field-error">{isolate(errors.autoresponder)}</p>}
        {f.autoresponder && (
          <>
            <Field label={tr("Subject")} htmlFor={`${id}-subject`} error={errors.autoresponder_subject}>
              <input id={`${id}-subject`} className="input" maxLength={200} value={f.autoresponder_subject} onChange={(e) => set({ autoresponder_subject: e.target.value })} />
            </Field>
            <Field label={tr("Message")} htmlFor={`${id}-message`} hint={tr("Plain text. It goes to the address in their email answer, at most once a day.")} error={errors.autoresponder_message}>
              <textarea id={`${id}-message`} className="textarea" rows={4} maxLength={5000} value={f.autoresponder_message} onChange={(e) => set({ autoresponder_message: e.target.value })} />
            </Field>
          </>
        )}
      </Section>

      <Section title={tr("Look")}>
        <div className="fm-grid">
          <Field label={tr("Colour")} htmlFor={`${id}-colour`} hint={tr("For buttons and progress. Any colour stays readable.")} error={errors.accent_color}>
            <div className="row">
              {/* ui-lint-allow raw-color: the form owner's own theme colour (data), shown in a colour picker; not interface chrome */}
              <input id={`${id}-colour`} type="color" value={hexOf(f.accent_color) ?? "#2f5bea"} onChange={(e) => set({ accent_color: e.target.value })} aria-label={tr("Colour")} />
              {f.accent_color && (
                <button type="button" className="btn btn-ghost btn-sm" onClick={() => set({ accent_color: null })}>
                  {tr("Use the default")}
                </button>
              )}
            </div>
          </Field>
          <Field label={tr("Logo")} htmlFor={`${id}-logo`} hint={tr("A picture shown above the title.")} error={errors.logo}>
            <div className="fm-logo">
              {f.logo && <img src={f.logo} alt="" />}
              <label className="btn btn-default btn-sm">
                <Upload size={14} aria-hidden="true" />
                {busy ? tr("Uploading…") : f.logo ? tr("Change") : tr("Upload")}
                <input id={`${id}-logo`} type="file" accept="image/*" className="sr-only" disabled={busy} onChange={(e) => (void upload(e.target.files?.[0]), (e.target.value = ""))} />
              </label>
              {f.logo && (
                <button type="button" className="btn btn-ghost btn-sm" onClick={() => set({ logo: null })}>
                  <X size={14} aria-hidden="true" /> {tr("Remove")}
                </button>
              )}
            </div>
          </Field>
        </div>
      </Section>

      {f.kind === "Quiz" && (
        <Section title={tr("Marking")} hint={tr("Mark the right answer on each question, then set what counts as a pass.")}>
          <Field label={tr("Pass mark (%)")} htmlFor={`${id}-pass`} hint={tr("Blank: no pass or fail, just the score.")} error={errors.passing_score}>
            <input id={`${id}-pass`} className="input num" type="number" min={0} max={100} inputMode="decimal" value={f.passing_score} onChange={(e) => set({ passing_score: e.target.value })} />
          </Field>
          <label className="check-field">
            <input type="checkbox" checked={f.reveal_answers} onChange={(e) => set({ reveal_answers: e.target.checked })} />
            <span>{tr("Show people the right answers with their result")}</span>
          </label>
        </Section>
      )}

      <Section title={tr("Records")} hint={tr("Turn each response into a record somewhere else in Ferrum.")}>
        <Mapping fields={f} set={set} rows={rows} error={errors.target_entity ?? errors.field_map ?? errors.target_field} />
      </Section>
    </div>
  );
}
