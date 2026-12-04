<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg">
  <img alt="Ferrum Forms: forms, surveys and quizzes whose answers go straight into your records" src="docs/assets/banner-light.svg" width="100%">
</picture>

<br>

[![Version](https://img.shields.io/badge/version-0.11.0-30a67d?style=flat-square)](CHANGELOG.md)
[![Licence: AGPL-3.0](https://img.shields.io/badge/licence-AGPL--3.0-blue?style=flat-square)](LICENSE)
[![Ferrum platform](https://img.shields.io/badge/runs%20on-Ferrum-2f5bea?style=flat-square)](https://github.com/CBFerrum/Ferrum)
[![CI](https://github.com/CBFerrum/ferrum-app-forms/actions/workflows/ci.yml/badge.svg)](https://github.com/CBFerrum/ferrum-app-forms/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-server-b7410e?style=flat-square&logo=rust)
![PostgreSQL](https://img.shields.io/badge/PostgreSQL-data-336791?style=flat-square&logo=postgresql&logoColor=white)
![React](https://img.shields.io/badge/React%20%2B%20TypeScript-interface-0ea5e9?style=flat-square&logo=react&logoColor=white)
![Tests](https://img.shields.io/badge/tests-65%20Rust%20%C2%B7%2092%20interface-16a34a?style=flat-square)

### Build a form, survey or quiz, share a link, and turn every answer into a record.

Ferrum Forms is for teams that collect information from customers, applicants, members and staff, and want it to land in the same system as the rest of their business instead of in a separate survey tool. It replaces Google Forms, Microsoft Forms, Typeform, Jotform and SurveyMonkey for most uses, and it can create a lead, a ticket or any other record from each response.

[💡 Why](#-why-ferrum-forms) · [📸 Screenshots](#-screenshots) · [✨ Features](#-features) · [📊 Compare](#-how-it-compares) · [📍 Roadmap](#-roadmap) · [🚀 Install](#-install) · [🔧 Develop](#-develop)

</div>

## 💡 Why Ferrum Forms

- 🔗 **Answers become records.** Map a form's questions to the fields of any record type (a Lead, a Ticket, a Customer) and each response creates one, checked against the live schema so a form can never promise something the record would refuse.
- ✅ **Checked on the server.** Every answer is validated and normalised on the server against the form, hidden questions are not required, and nobody, not even an administrator or an automation, can write a response around those checks.
- 🕵️ **Privacy built in.** Anonymous forms keep no email, name, user or address, and a person's personal-data request reaches their responses.
- 🏠 **Self-hosted, open source, AGPL-3.0.** No per-response limits and no per-seat fee; the data stays on your servers.
- 🧠 **Real logic.** 25 question types, conditions over earlier answers written as rules or as CEL, calculated totals, jumps to a later page or an ending, quizzes with scores and pass marks, NPS, matrices and rankings.
- 📱 **A respondent page that works anywhere.** No sign-in, page by page or one question at a time, from a phone to a desktop, with a keyboard, wearing your colour and logo.
- 💳 **Payment and signature in the form.** A form can end with a payment through Payments or a signature through Sign, and nothing follows the response until the money is taken or the signing is done.
- 🤖 **For people and agents.** Forms and responses are Ferrum records in the REST and MCP APIs, and an agent can enter a response on a person's behalf under the same checks. Every action declares what an agent may do with it.

## 🎯 At a glance

| | |
|---|---|
| 📦 **Version** | 0.11.0 |
| 🖥️ **Kind** | Its own interface at `/forms/` (builder, results) and a respondent page at `/forms/f/{workspace}/{form}`, with Ferrum's records screens for the rest |
| ➕ **What it adds** | 3 packages: `forms` (10 entities and tables: Form, Form Question, Form Field Map, Form Notify User, Form Response, Form Response Revision, Form Template, Form Draft, Survey Invitation, and Forms Settings), `forms_sign` and `forms_payments` (the connectors with Sign and Payments); 3 roles (Forms Manager, Forms User and the visitor role for the public operations), 3 reports, 12 starting-point templates, 4 messages, 1 event (`survey_answered`), a launcher app, a Create menu entry, an assistant |
| 🧱 **Depends on** | The platform's `core` package. Nothing else is required; the signature and payment questions need their connectors |
| 🤝 **Works with** | Mail (owner emails, autoresponses, survey invitations), Sign (the signature question), Payments (the payment question), any app that sends a survey about an event, and any record type a response can create |
| 🌍 **Languages** | English, Arabic, Hindi (the app's own screens; a form's questions have one language each) |
| 🧪 **Tests** | 65 Rust test functions and 92 interface tests, counted from the source |
| 📄 **Licence** | AGPL-3.0-only |

## 📸 Screenshots

<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-forms-dark.webp"><img alt="Forms — all forms" src="docs/assets/screens/forms-forms-light.webp" width="100%"></picture>
<p align="center"><b>📋 Forms — all forms</b><br><sub>See your forms with their status and number of responses.</sub></p>

<table>
<tr>
<td width="50%" valign="top">
<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-new-form-dark.webp"><img alt="Forms — new form" src="docs/assets/screens/forms-new-form-light.webp"></picture>
<p><b>📋 Forms — new form</b><br><sub>Start a form and choose its questions.</sub></p>
</td>
<td width="50%" valign="top">
<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-builder-dark.webp"><img alt="Forms — the form builder" src="docs/assets/screens/forms-builder-light.webp"></picture>
<p><b>📋 Forms — the form builder</b><br><sub>Add questions, set which are required and preview the form.</sub></p>
</td>
</tr>
<tr>
<td width="50%" valign="top">
<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-results-dark.webp"><img alt="Forms — results" src="docs/assets/screens/forms-results-light.webp"></picture>
<p><b>📋 Forms — results</b><br><sub>Read the responses a form collected and a summary per question.</sub></p>
</td>
<td width="50%" valign="top">
<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-responses-list-dark.webp"><img alt="Forms — responses" src="docs/assets/screens/forms-responses-list-light.webp"></picture>
<p><b>📋 Forms — responses</b><br><sub>Browse every response to every form.</sub></p>
</td>
</tr>
</table>

### 📱 On a phone

<p align="center">
<picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/screens/forms-forms-phone-dark.webp"><img alt="Forms — all forms" src="docs/assets/screens/forms-forms-phone-light.webp" width="260"></picture>
</p>
<p align="center"><sub>See your forms with their status and number of responses.</sub></p>

> [!TIP]
> The screenshots follow your GitHub theme: switch between light and dark to see both.

## ✨ Features

### 🧱 Building

- **Three kinds.** A Form, a Survey or a Quiz. All share one engine. A form is a Draft, then Published, then Closed, and takes responses only while Published.
- **25 question types.** Short text, long text, email, phone, number, decimal, date, time, date and time, single choice, multiple choice, checkbox, dropdown, rating, NPS (0 to 10), Likert, matrix, ranking, file upload, page break, statement, calculated, ending, payment and signature.
- **Calculated questions.** A total worked out in exact decimals from earlier answers, a choice's number (an option's price or weight) and a quiz's score so far, for example `[price] * [quantity] + [delivery]`, with `round`, `abs`, `min`, `max` and `coalesce`. It can show to the respondent as a running total or be kept with the response only.
- **Jumps and endings.** A page break can send the respondent on to a later page or an ending, chosen by an answer or by the score; an ending can send them to an address of your choice. The ending reached is kept with the response. Texts can show earlier answers (piping).
- **A payment question.** A form can end with one payment: a fixed amount or a calculated question gives the amount, worked out on the server in the currency of the form's Payments account. It comes after every question the respondent answers, cannot be hidden and cannot sit beside a signature question.
- **A signature question.** A form can end with one question the respondent signs: Forms makes a PDF of their answers and the statement and Sign asks them to sign it. It needs an email question, a PDF service and Sign's public address; the form cannot be anonymous and its responses cannot be changed after sending.
- **A builder, not a grid.** Add questions from a list of the types, open one to write it, and move it by dragging, with Alt and the arrow keys, or from its menu. Options are written one per line.
- **Checks on every question.** Required, help text, default value, minimum and maximum, minimum and maximum length, a pattern with its own error message (patterns run in linear time), an "other" option, and for files the accepted types and the biggest size.
- **Show only if.** A question or a whole page can depend on earlier answers. Write it as rules (a question, what to compare, a value) or as any other condition in CEL, for example `answers.country == 'IN' && answers.age >= 18`. A condition can read only earlier questions, so loops are impossible. The server evaluates every condition again.
- **The form says what is wrong with it first.** Each card shows its problems before the server does, and what the server refuses lands on the card or the setting it is about. Saving checks the whole definition and returns every problem at once.
- **Preview** as a phone or a computer sees it.
- **Publish, close, reopen and duplicate** from one page.
- **Start from a template.** A blank form, a contact form, an event registration, a feedback survey or a quiz.
- **A form closes itself** when its closing time passes or its response limit is reached.
- **Languages.** A form can offer other languages (up to ten); its title, texts, questions, options and rows are translated in the builder's Translate page, and publishing needs every text in each language. What respondents choose is kept in the form's own option value.
- **Wears the workspace's brand.** A form can name a Brand: its page takes the brand's colours, typeface and logo, and the form's own colour or logo goes over them.
- **Other sites may show a form.** *Allow Embedding* on a published public form names the sites that may show it in a frame (up to ten); the Share tab has the box and the code to paste.

### ⚙️ Settings

- **Who can answer.** Public (anyone with the link) or Internal (signed-in users only, at the same link).
- **When and how often.** An opening and closing time, a response limit that holds exactly under concurrency, and one response per email or one per signed-in user.
- **The respondent's page.** Pages or one question at a time, an accent colour and a logo, a thank-you message, an address to send people to next, and a message for a closed form.
- **Anonymous mode.** A response to an anonymous form keeps no respondent email, name, user id or network address, no session, no time taken and no values from the link (an anonymous form takes no hidden fields and no prefilled answers), and it keeps only the day it came, not the moment; nobody is notified per response, since the moment would say who answered. The audit trail and events never name the respondent. On an anonymous form only "one response per user" is allowed, which records that someone took part but never which response is theirs.
  What it does not cover, plainly: the platform stamps every record with the exact moment it was made (its `created_at`, its audit entry and its event), and those stamps can be read by someone with the right to read responses through the API, and by anyone with access to the database or the server's logs. Forms never shows or exports those moments for an anonymous form, but it cannot remove them. Free-text answers can also give away who wrote them.
- **Who is told.** The owner and a list of workspace users are notified of each response, in the app and, when email is set up, by email. Users who may not read the response are skipped.
- **An email to the respondent.** A fixed plain-text autoresponse to the address in a chosen email question, at most one per address and form a day, never for spam or anonymous forms.
- **Saving and coming back.** Respondents may keep unfinished answers on the server and finish by a link (sent by email when they ask); a draft is deleted when they send and after Forms Settings' draft days. Not on anonymous forms; files are not kept in a draft.
- **Changing a response.** A form may let respondents change their response by the link they get after sending: not at all, until the form closes, or for a number of days. What each change replaced is kept as a revision. Not on anonymous forms.
- **Quiz settings.** A pass mark (checked exactly) and whether the result reveals the correct answers.
- **Hidden fields.** Name the keys a link may pass (such as a campaign, a source or a record id). They are kept with the response, not shown to the respondent, mappable to record fields and erased with the respondent's personal data.

### 📝 Answering

- **No sign-in.** A form's link opens a page anyone can fill in, with a progress bar and Back and Next, page by page (page breaks end a page) or one question at a time.
- **Questions come and go** as the answers before them say. Mistakes are explained under the question in plain words.
- **Nothing lost by accident.** What was typed is kept in the tab if the page reloads or runs out, files can be attached, and a Send that is safe to press twice stores one response.
- **Clear states.** A closed form, a full one, one that is not open yet, and a link that leads nowhere each say so.
- **Quizzes show their result** with points per question, and a link to come back to it for 30 days. Answers are never revealed before submitting, and only afterwards if the form says so.
- **Prefilled links.** A question that allows it can be filled from `?key=value` in the link. Invalid values are ignored.
- **Signed prefill.** A Prefill Link action makes a link that carries signed values for a number of days, so a respondent cannot tamper with them. Only a signed link's hidden values fill a choice, a linked record or another field beyond plain text in the record a form makes.
- **The way back after signing or paying.** The respondent returns to the form's page afterwards, and sending again gives them their signing link or payment page again. A payment page stays open for the form's minutes (60 by default).
- **Phones and keyboards.** It works at 375 pixels and with the keyboard alone.
- **A respondent's own clock.** A public form keeps the respondent's time zone.

### 🧾 Answers into records

- **Pick a record type and map the fields.** Each response can create a record of any master or document type, setting the fields you map from answers (or a fixed value). The mapping is checked against the live schema on every save: the type is installed, the field exists and is writable, the saving user may create that record and write that field, every required field is mapped, fixed values are valid, and the answer's type fits the field. Answers and a link's unsigned values never set a link, an owner, a read-only or a grouped field, and an unsigned hidden value sets plain text only: the record is written with the engine's rights, so a respondent must not decide whose record it is.
- **Exact fits.** Text and long text answers to text fields, email and phone to their fields, numbers and ratings to numbers, dates, checkboxes, choices to select fields whose options all exist, a file to an attachment field, anything to a JSON field, and fixed values only for links.
- **Created once.** After the response is stored, the record is created once and linked from the response (a refusal is kept, with its reason, on the response). The record's own workflow applies, so a response that creates a record of a type with approvals gets them.
- **Make the record later.** A person can create the record from a response by hand.
- **Find or create, and lines.** Finding an existing record or making one and linking another is configuration (an automation on Form Response), and is tested.
- **Payment and signature wait for the money or the signing.** The response waits (Pending) and nothing follows it, no record and no notices, until the money is taken (Payments' events are read back, each once, and the upkeep reads the payments it waits for) or Sign says the request ended: signed (Sign's sealed file is kept as the response's own copy), or declined, withdrawn or out of time. Failed or expired, the owner is told once and no record is made; a response set aside voids its payment or request. A Pending payment holds its place against the response limit and gives it back when it fails.
- **Hand entry.** "Enter a Response" puts in a response by hand (from a phone call, a paper form or an agent) with the same checks, limits and duplicate rules, without the opening hours and spam traps. The audit trail names the person who entered it.

### 📊 Results

- **A summary for a period.** Responses, how many finished (per view), the average and median time, and for quizzes the average score, passed and failed.
- **A chart for each question.** Bars for choices, columns for ratings, a score for NPS (promoters, passives, detractors and the NPS), averages for Likert and numbers, a table for grids, the average rank for rankings, and the words people wrote.
- **Every response to read,** with Reviewed and Spam marks and "make the record", in a panel that moves from one response to the next.
- **Filters and cross-tabs.** Results can be filtered by answers (equals, not equal, in, at least, at most, answered; up to 10 conditions) and cross-tabbed: the count of one choice, rating or yes-or-no question against another. An anonymous form shows no group smaller than Forms Settings' minimum (5 by default) and nothing that finds one by subtraction.
- **Export to a spreadsheet or CSV** (a spreadsheet by default) keeps the period, the status and the filter (up to 100,000 rows) with one column per question.
- **Reports.** Three reports for the Reports screen: Forms Overview, Form Question Summary and Form Response Trend.
- **Exact figures.** Percentages and averages are exact decimals rounded half away from zero to two places, and spam never counts.

### 🛡️ Abuse protection and spam

- **Honeypot and minimum fill time.** A hidden field real people leave empty, and responses sent sooner after opening than a limit (3 seconds by default) are kept as spam.
- **Rate limit.** A limit on responses per hour (30 by default), set in Forms Settings.
- **Proof of work.** An optional small computation the respondent's browser does before sending (18 bits by default), per form. The check is the platform's own.
- **Spam is held, not lost.** Responses marked as spam stay for 30 days (a setting), free the respondent's one-response claim, and get no notifications, no autoresponse and no record until they are marked "not spam".

### 📬 Surveys other apps send

- **Send a Survey.** Another app (or a person, or an agent) asks someone to answer a published form about an event, such as a solved ticket: one invitation per form, event and person. Delivery is by email (Forms mails the link) or by a link the caller carries; it can be scheduled, carries a language, prefilled answers and the record the survey is about.
- **Invitations.** Each is Scheduled, Sent, Answered, Cancelled or Expired; the link is signed and works for a number of days (14 by default); a reminder goes out before it ends; a person is not asked again within the form's cool-down days. Cancel withdraws one.
- **A score that goes back.** A survey can name its metric: NPS (0 to 10), CSAT or CES, read from a rating or NPS question. The `survey_answered` event carries ids, the score and the event key, never an answer or a person's name.
- **Anonymous surveys.** An anonymous survey keeps only coarse groups (department, location) copied from the invitation, never the person, and its invitations never show Answered.
- **Starting points.** Four ship for the surveys other apps send: IT support satisfaction, appointment feedback, a course evaluation and a site visit inspection checklist.

### 🔌 For a custom front end

- Two operations are open to anyone through the platform's customer door (a visitor role, a guard and a rate): `forms.form.open` (a published public form's definition) and `forms.form_response.submit_answers`. This is the first slice of a per-form interface; the rest of the operations need a signed-in person.

### 🔐 Privacy, roles and languages

- **Roles.** Forms User (builds forms and works the responses of the forms they own) and Forms Manager (every form and response, ownership and settings), and a visitor role that can only open a published public form and send answers.
- **Agents.** Every action declares what an agent may do with it: publishing a form, allowing embedding, and changes to a form's owner, access or anonymity and to the anonymous minimum stay a person's decision; survey invitations are marked as mail that leaves the installation; withdrawing an invitation is destructive.
- **Respondents need no role.** Anyone with the link answers public forms, and any signed-in user answers internal ones.
- **Personal data.** A request by email exports and erases a person's responses, including their answers, hidden values, quiz detail and address hash.
- **Languages.** The builder, results and respondent page come in English, Arabic and Hindi, with right to left mirrored.
- **Assistant.** It knows what a Form, a Response, a Quiz and an NPS mean and suggests "How many responses did each form get this week?".

## 🧭 How it works

### From a form to a record

```mermaid
flowchart LR
    B["Builder - questions, logic, settings"] --> P["Published form"]
    P --> L["Link or internal page"]
    L --> R["Respondent"]
    R --> V{"Server checks answers"}
    V -->|invalid| E["Errors under the question"]
    V -->|valid| S["Response stored"]
    S --> N["Notifications and autoresponse"]
    S --> REC["Record created from the field map"]
    S --> A["Results and reports"]
```

A respondent opens the link and gets the form's definition. On submit, the server validates every answer again, drops answers to hidden questions and stores the response. Once it is stored, the record is created once, people are told and the results update.

### Inside Ferrum

```mermaid
flowchart LR
    subgraph Browser
        UI["Forms interface - /forms/"]
        RP["Respondent page - no sign-in"]
    end
    subgraph Server["Ferrum server"]
        API["REST, MCP, public endpoints"]
        K["Kernel - permissions, RLS, audit"]
        APP["Forms - 10 entities, 3 roles"]
        OB[("Outbox")]
    end
    DB[("PostgreSQL")]
    UI --> API --> K --> DB
    RP --> API
    K <--> APP
    K --> OB --> EV["Record creation, mail, - webhooks, automations"]
```

Forms is ordinary Ferrum metadata and Rust, so its records get lists, forms, search, permissions, a change history and the REST and MCP APIs. Record creation, notifications and mail run from the outbox at least once and are idempotent, and the same events reach webhooks and automations.

## 🧱 Data model

| Entity | What it is | Key fields and states |
|---|---|---|
| Form | A form, survey or quiz | title, kind (Form, Survey, Quiz), status (Draft, Published, Closed), address, owner, access (Public or Internal), anonymous, opening and closing times, response limit, one response per (Email or User), hidden fields, layout, accent colour, logo, passing score, target record type |
| Form Question | A question (a row of a form) | key, label, type (21), required, help text, options, matrix rows, bounds, pattern, default, visible if, allow prefill, accepted files, points, correct answer |
| Form Field Map | One mapped field of the record to create | target field, question or fixed value |
| Form Notify User | A user told of each response | email |
| Form Template | A starting point for a new form (12 ship) | name, kind, questions, layout, survey metric |
| Form Draft | A respondent's unfinished answers | answers, page, email, expires at |
| Form Response Revision | The answers a change replaced | revision, answers |
| Survey Invitation | One person asked to answer a survey about one event | event, recipient, status (Scheduled, Sent, Answered, Cancelled, Expired), send at, expires at, groups |
| Form Response | One response, never changed after it is sent | form, status (New, Reviewed, Spam), source (Public Link, Signed In, Manual Entry), submitted at, respondent email and name, answers, hidden values, score, quiz result, completion seconds, spam reason, record created |
| Forms Settings | One per workspace | spam retention days (30), responses per hour (30), proof-of-work bits (18), draft days (30), drafts per hour (20), anonymous minimum group (5) |

### 👥 Roles

| Role | What it can do |
|---|---|
| **Forms User** | Creates forms, surveys and quizzes; edits, publishes, closes, duplicates and deletes the forms they own (created or named as owner); reads, reviews, marks as spam, deletes and exports the responses of those forms |
| **Forms Manager** | Every form and every response, changes a form's owner, edits Forms Settings and keeps the templates |
| **Forms Visitor** | For anyone on the internet: opens a published public form and sends answers through its two public operations |

Nobody creates, edits or imports responses through the generic API, so every response was checked against its form.

### 🎬 Actions

| Entity | Action | What it does |
|---|---|---|
| Form | Publish | Publishes a Draft or Closed form (refused with the reasons when the definition is not ready) |
| Form | Close | Stops accepting responses |
| Form | Duplicate | A Draft copy owned by the caller |
| Form | Enter a Response | Enters a response by hand, with the same checks |
| Form | Prefill Link | A link carrying signed values for a number of days |
| Form | Allow Embedding | Names the sites that may show a published public form in a frame |
| Form | Send a Survey | Invites a person to answer a survey about an event, once per event and person |
| Form | Results, Export | Counts, charts, filters and cross-tabs; a spreadsheet or CSV of responses |
| Form Template | Use This Template | Makes a Draft form from a template, owned by the caller |
| Survey Invitation | Cancel | Withdraws an invitation so its link no longer opens the form |
| Form Response | Mark Reviewed, Mark Spam, Not Spam | Moves a response between states |
| Form Response | Create Record | Makes the mapped record for a response that has none |

### 📊 Reports and jobs

- **Reports:** Forms Overview (per form: responses, spam, views, completion, average time, last response), Form Question Summary (each question and its options, values and statistics) and Form Response Trend (responses per day).
- **Every minute:** close published forms past their closing time, delete spam older than the retention period, delete drafts past their days, mail scheduled invitations and their reminders, read back the payments responses wait for, and forget autoresponse limits older than two days.
- **Messages** (editable in Settings, Messages): the link to finish a form, a survey invitation, a survey reminder and the link to change a response.

## 🔌 Integrations

| With | How | Needs |
|---|---|---|
| Any record type | Each response can create a record through the field map; automations can find or make records and link them | The record type's app |
| Mail (Comms) | Owner and recipient emails, the autoresponse, resume and edit links and survey invitations are Communications | The Mail app, or the server's own mailer |
| Sign | The signature question: a PDF of the answers is signed through Sign; the respondent comes back to the form (package `forms_sign`) | Sign 0.7 or later, a PDF service, Sign's public address |
| Payments | The payment question: the response waits Pending and the respondent is sent to Payments' page; its events are read back (package `forms_payments`, a payment account on the form) | Payments 0.3 or later and a payment account |
| Any app that asks for a survey | Send a Survey after an event (a solved ticket, an appointment, a course) and hear the score by the `survey_answered` event | The app calls the operation |
| Brand and embedding | A form wears a brand and may be framed by the sites it names | A Brand record |
| Webhooks and automations | Response events reach them through the outbox | Platform webhooks |
| Respondent page | A public link or a signed-in internal link | A public URL |

## 📊 How it compares

Forms is compared with Google Forms, Microsoft Forms, Typeform, Jotform, SurveyMonkey and Formbricks, the open-source option.

| Capability | Ferrum Forms | Google Forms | Microsoft Forms | Typeform | Jotform | SurveyMonkey | Formbricks |
|---|:-:|:-:|:-:|:-:|:-:|:-:|:-:|
| Wide choice of question types | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Conditional logic on questions and pages | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Jump to a page or ending chosen by answer or score | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Piping an earlier answer into later text | ✅ | ❌ | ❌ | ✅ | ✅ | ✅ | ✅ |
| Hidden fields and signed prefill links | ✅ | 🟡 | ❌ | ✅ | ✅ | ✅ | ✅ |
| Quizzes with scores and pass marks | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | 🟡 |
| NPS, rating, Likert, matrix and ranking | ✅ | 🟡 | ✅ | ✅ | ✅ | ✅ | ✅ |
| File uploads | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Calculated fields and running totals | ✅ | ❌ | ❌ | ✅ | ✅ | 🟡 | ✅ |
| Payment and signature questions | ✅ | ❌ | ❌ | ✅ | ✅ | 🟡 | ❌ |
| Public link, no sign-in | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Limit to signed-in people of your organisation | ✅ | ✅ | ✅ | 🟡 | 🟡 | 🟡 | 🟡 |
| Opening and closing times, response limit | ✅ | 🟡 | 🟡 | ✅ | ✅ | ✅ | ✅ |
| One response per person | ✅ | ✅ | ✅ | 🟡 | 🟡 | 🟡 | 🟡 |
| Anonymous responses | ✅ | ✅ | ✅ | 🟡 | ✅ | ✅ | ✅ |
| Spam protection | 🟡 ¹ | 🟡 | 🟡 | ✅ | ✅ | ✅ | ✅ |
| One question at a time layout | ✅ | ❌ | 🟡 | ✅ | ✅ | 🟡 | ✅ |
| Save and resume later | ✅ | 🟡 | 🟡 | ✅ | ✅ | ✅ | 🟡 |
| Respondent edits an answer after sending | ✅ | ✅ | ✅ | 🟡 | ✅ | 🟡 | 🟡 |
| Theme with fonts, images and custom styles | 🟡 ² | 🟡 | 🟡 | ✅ | ✅ | ✅ | ✅ |
| Embed on another website | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Forms in several languages for respondents | ✅ | ❌ | ❌ | ✅ | ✅ | ✅ | ✅ |
| Template gallery | 🟡 ³ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Charts per question, NPS and completion rate | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Cross-tabs and filtering results by an answer | ✅ | ❌ | ❌ | 🟡 | 🟡 | ✅ | ✅ |
| Export to CSV | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Export to a spreadsheet or Sheets directly | 🟡 | ✅ | ✅ | 🟡 | ✅ | ✅ | 🟡 |
| Notify the owner and email a receipt | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Answers create records in your business apps | ✅ | ❌ | 🟡 | 🟡 | 🟡 | 🟡 | 🟡 |
| Enter a response by hand or by an agent | ✅ | ❌ | ❌ | ❌ | 🟡 | ❌ | 🟡 |
| Outbound connectors (Slack, Sheets, Zapier) | 🟡 ⁴ | 🟡 | ✅ | ✅ | ✅ | ✅ | ✅ |
| Personal-data export and erase of responses | ✅ | 🟡 | 🟡 | 🟡 | 🟡 | 🟡 | ✅ |
| Self-hosted | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ✅ |
| Open source | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ✅ |
| No per-response or per-seat fee | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ✅ |

¹ Honeypot, a minimum fill time, a rate limit and an optional proof of work are built in. There is no captcha yet; the proof of work is the platform's own (`ferrum_kernel::guard`).
² One accent colour, a logo, the workspace's brand and the page or one-question layout.
³ Twelve ship: a contact form, an event registration, a customer feedback survey, NPS, CSAT and CES surveys, an anonymous engagement survey, a short quiz, and starting points for the surveys other apps send: IT support satisfaction, appointment feedback, a course evaluation and a site visit inspection.
⁴ Response events reach webhooks and automations through the platform's outbox; there is no built-in outbound HTTP step or connector library yet.

### 🏆 Where Forms stands out

- 🔗 Answers become records in any Ferrum app, with the mapping checked against the live schema and the record's own workflow applied.
- ✅ Validation and conditions are re-run on the server, so a response is always valid, and nobody can write one around the checks.
- 🕵️ Anonymous forms that truly keep no respondent data, and personal-data requests that reach responses.
- 🔍 A real CEL condition language, with rules for people who do not write code.
- 🧯 Spam is held rather than lost, and a person can enter a response on someone's behalf, such as from a phone call.
- 💳 A payment or signature question that holds the record and the notices until the money is taken or the document signed.
- 📬 Surveys other apps send about an event, with a score that goes back to the record, and anonymous surveys that show no small group.
- 🏠 Open source and self-hosted, with no limit on responses.

### 🚧 Where the leaders are still ahead

- 🌐 Custom domains and short links for public forms.
- 🎨 Deeper themes, cover images and custom styles.
- 📈 Sending results straight to Sheets (a spreadsheet file is made).
- 🔌 A library of outbound connectors.

> [!NOTE]
> Leader columns are from public product information as of November 2026 and may change.

## 📍 Roadmap

### ✅ Recently shipped

- [x] **0.11.0**: A payment question through Payments (package `forms_payments`), the respondent's way back to the form after signing or paying, the platform's own proof of work, survey invitations marked Sent in the same step that queues their mail, four more starting points for surveys, and two operations for a custom front end.
- [x] **0.10.0**: A signature question: the respondent signs their answers through Sign (package `forms_sign`), and nothing follows the response until they have.
- [x] **0.9.1**: Every action says what an agent's calls of it are; survey invitations are marked as mail that leaves the installation.
- [x] **0.9.0**: Calculated answers, forward jumps, endings and piping; drafts kept on the server and a link to finish; respondents change a response by its link; forms in several languages; filters, cross-tabs and spreadsheets with an anonymity minimum; surveys other apps send, with invitations and the answered event.
- [x] **0.8.1**: Answers and a link's unsigned values never set a link, an owner, a read-only or a grouped field of the record a form makes.
- [x] **0.8.0**: Form templates are records anyone building forms may list and use; four ship with every workspace.
- [x] **0.7.0**: A form wears the workspace's brand, and other sites may show it once allowed.
- [x] **0.6.3**: Every action a person can press says what it promises; Enter a Response declares its parameters.
- [x] **0.6.2**: Portal people are the public to Forms; the respondent's page sends the link's values and the proof of work.
- [x] **0.6.1**: An anonymous form keeps nothing that singles its respondent out: no session, time taken or link values, the day only.
- [x] **0.6.0**: Upkeep runs one workspace at a time, on whichever replica is free; needs Ferrum 0.4.0.
- [x] **0.5.3**: Only the route that takes a response reads a large body; every other route takes at most 256 KB.
- [x] **0.5.2**: A response without the robot check's answer is always refused; the package's SQL is one file.
- [x] **0.5.1**: When a form opens and closes is shown and set on the workspace's clock, not the browser's.
- [x] **0.5.0**: Sessions, result links and prefill links name the version of Forms' key, or are refused; the hourly response counts enforce row-level security.
- [x] **0.4.0**: Sessions, result links and prefill links are signed with keys from the platform's vault.
- [x] **0.3.0**: Hidden fields, signed prefill links, and abuse protection (a rate limit and an optional proof of work).
- [x] **0.2.18 and 0.2.17**: The upgraded design system and a lighter first page.
- [x] **0.2.16 to 0.2.9**: Names, words and reports in Arabic and Hindi, right to left, times on the workspace's and a person's own clock.
- [x] **0.2.0**: The respondent's page, the builder, settings in one place, results with a chart per question, and page-by-page or one-question-at-a-time layouts.
- [x] **0.1.0**: First release: one engine for forms, surveys and quizzes with 21 question types, CEL logic, quizzes, record creation and analytics.

### 🔜 Next up

**Sharing**
- [ ] A QR code for a form's link.
- [ ] Custom domains and short links for public forms (needs the platform).

**Questions**
- [ ] More kinds: address, website, slider, yes and no, picture choice and a consent block.

**Responses**
- [ ] A real captcha.

**Payments and signing**
- [ ] The payment question has run against Payments' manual account, where a person marks the money received; not yet against a live payment provider.
- [ ] Signing and payment have not yet been walked end to end in a browser with the real Sign and Payments apps.

**Custom front ends**
- [ ] The per-form interface has two operations (open a form, send answers); the rest of a form's operations are not yet open to a custom page.

**Records**
- [ ] Let a mapped value be an expression over answers (join a first and last name).
- [ ] Find or create a record by an answer, and create several records or lines from one response.

### 🔭 Later

- [ ] Randomised options and question order, and quotas by answer.
- [ ] A retention schedule for responses and consent text.
- [ ] Notifications routed by answer and richer autoresponses with the answers or a PDF copy.
- [ ] Results in Studio and a direct push to Sheets.
- [ ] Theme with fonts, cover images, button styles and a workspace brand kit.
- [ ] A larger gallery of templates.
- [ ] Kiosk mode and offline capture.
- [ ] Notifications by text message.
- [ ] An accessibility audit of the respondent page.
- [ ] Text analysis of open answers.

## 🚀 Install

Forms is a native app compiled into the official Ferrum server image. A workspace administrator installs it from **Apps** (`/store/`). Self-hosters who build their own image enable the `forms` feature of the server. It needs Ferrum platform `>=0.4.0, <0.5`.

**First steps**

1. Give people the **Forms User** role, and the people who oversee every form and the settings **Forms Manager**.
2. Open **Forms Settings** and check the spam retention (30 days), the responses per hour (30) and the proof-of-work bits (18).
3. For owner emails and autoresponses, install the Mail app, or rely on the server's own mailer.
4. Build a form from **Forms**, set who may answer and when, and **Publish**. Share the link at `/forms/f/{workspace}/{form}` or use the form's Share page.
5. To create records from responses, choose a record type in the form's settings and map the questions to its fields.

## 🔧 Develop

Clone it next to the platform:

```text
work/
├── ferrum/              https://github.com/CBFerrum/Ferrum (with Ferrum-Frontend cloned into ferrum/web)
└── ferrum-app-forms/
```

Point the platform dependencies at your checkout (this file is git-ignored):

```toml
# .cargo/config.toml
[patch."https://github.com/CBFerrum/Ferrum"]
ferrum-apps = { path = "../ferrum/crates/apps" }
ferrum-domain = { path = "../ferrum/crates/domain" }
ferrum-kernel = { path = "../ferrum/crates/kernel" }
ferrum-meta = { path = "../ferrum/crates/meta" }
```

The tests need PostgreSQL with an ordinary (non-superuser) role, so row-level security applies:

```bash
createuser ferrum --pwprompt && createdb -O ferrum ferrum_forms_test
export FERRUM_FORMS_TEST_DATABASE_URL=postgres://ferrum:ferrum@localhost:5432/ferrum_forms_test
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The interface lives in `ui/` and builds with Ferrum-Frontend's packages from the sibling checkout:

```bash
cd ui
npm run check       # UI lint and the size budget
npm run typecheck
npm test
npm run build       # writes ui/dist, which the crate embeds and which is committed
```

With a development server started with `FERRUM_DEV_UI=1`, `ferrum-app dev --ui` serves the pages from Vite behind the real bar and session, with hot reload. CI (`.github/workflows/ci.yml`) runs the Rust checks and the interface checks on every push and pull request.

## 📂 Project layout

```text
app.yaml              the manifest: id, version, launcher entry, respondent page, Create menu
packages/forms/       entities, roles, reports, templates, messages, SQL, README with the full API
packages/forms_sign/, packages/forms_payments/   the connectors with Sign and Payments
connectors/           the connector manifests for Sign and Payments
src/                  Rust: form and question model, answer checks, logic (CEL), responses, drafts and
                      revisions, record mapping, analytics, spreadsheet export, languages, surveys and
                      invitations, signature and payment questions, tokens, upkeep jobs
ui/src/               React interface: home, builder, logic, settings, share, results,
                      responses, invitations, translations and the respondent page
ui/src/locales/       Arabic and Hindi words
tests/                integration tests against PostgreSQL
docs/                 banner and screenshots
CHANGELOG.md          what changed in each version
```

## 📜 Changelog

Every release is described in [CHANGELOG.md](CHANGELOG.md). The latest is **0.11.0**.

## 🤝 Contributing

Issues and pull requests are welcome at [github.com/CBFerrum/ferrum-app-forms](https://github.com/CBFerrum/ferrum-app-forms/issues). Run the checks in [Develop](#-develop) before you open a pull request.

## 📄 License

[AGPL-3.0-only](LICENSE), like the platform.

<div align="center">

<sub>Part of <a href="https://github.com/CBFerrum/Ferrum">Ferrum</a>, the open business platform · Made with 🦀 Rust and 🐘 PostgreSQL</sub>

</div>
