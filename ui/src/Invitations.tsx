// The invitations of one form: who was asked about which event, and where each stands. On an anonymous survey an
// invitation never shows Answered (it is not changed when answered), so the page counts what was sent and says so.

import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft } from "lucide-react";
import { Link, useParams } from "react-router";
import { api, docPath, errorMessage, formatMoment, isolate, t } from "@ferrum/client";
import { Badge, Button, StatePanel, TableSkeleton, toast, type Tone } from "@ferrum/kit";

interface Inv {
  id: string;
  event_key: string;
  recipient_email?: string | null;
  recipient_name?: string | null;
  status: "Scheduled" | "Sent" | "Answered" | "Cancelled" | "Expired";
  expires_at?: string | null;
  delivery: "Email" | "Link";
}

const TONE: Record<Inv["status"], Tone> = { Scheduled: "neutral", Sent: "blue", Answered: "green", Cancelled: "amber", Expired: "neutral" };
const FIELDS = "event_key,recipient_email,recipient_name,status,expires_at,delivery";
const label = (s: Inv["status"]) => ({ Scheduled: t("Waiting to be sent"), Sent: t("Sent"), Answered: t("Answered"), Cancelled: t("Cancelled"), Expired: t("Expired") })[s];

/** /b/{id}/invitations */
export function InvitationsRoute() {
  const { id = "" } = useParams();
  const qc = useQueryClient();
  const q = useInfiniteQuery({
    queryKey: ["forms", "invitations", id],
    initialPageParam: "",
    queryFn: ({ pageParam, signal }) =>
      api.get<{ rows: Inv[]; next_cursor?: string | null }>("/api/v1/FormInvitation", { filters: JSON.stringify([["form", "=", id]]), fields: FIELDS, sort: "created_at desc", limit: 50, cursor: pageParam || undefined }, signal),
    getNextPageParam: (p) => p.next_cursor || undefined,
  });
  const rows = q.data?.pages.flatMap((p) => p.rows) ?? [];
  const cancel = async (inv: Inv) => {
    try {
      await api.post(docPath("FormInvitation", inv.id, "actions", "withdraw"), {});
      await qc.invalidateQueries({ queryKey: ["forms", "invitations", id] });
    } catch (e) {
      toast(errorMessage(e), "error");
    }
  };
  return (
    <div className="fm-page">
      <header className="fm-head">
        <div className="fm-head-top">
          <Link className="fm-back" to={`/b/${id}/results`}>
            <ArrowLeft size={16} aria-hidden="true" /> {t("Results")}
          </Link>
        </div>
        <h1 className="page-title">{t("Survey invitations")}</h1>
        <p className="page-sub">{t("People other apps asked to answer this survey. An anonymous survey does not show who answered.")}</p>
      </header>
      {q.error ? (
        <StatePanel kind="failed" error={q.error} onRetry={() => void q.refetch()} />
      ) : q.isPending ? (
        <TableSkeleton columns={4} rows={3} />
      ) : !rows.length ? (
        <StatePanel kind="empty" title={t("No invitations yet")}>
          {t("Another app, or an agent, sends this survey with the Send a Survey operation.")}
        </StatePanel>
      ) : (
        <>
          <table className="table">
            <thead>
              <tr>
                <th scope="col">{t("Who")}</th>
                <th scope="col">{t("About")}</th>
                <th scope="col">{t("State")}</th>
                <th scope="col">{t("Works until")}</th>
                <td />
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <tr key={r.id}>
                  <td>{isolate(r.recipient_name || r.recipient_email || (r.delivery === "Link" ? t("A link") : "-"))}</td>
                  <td>{isolate(r.event_key)}</td>
                  <td>
                    <Badge tone={TONE[r.status]}>{label(r.status)}</Badge>
                  </td>
                  <td>{r.expires_at ? isolate(formatMoment(r.expires_at, { dateStyle: "medium", timeStyle: "short" })) : ""}</td>
                  <td>
                    {(r.status === "Scheduled" || r.status === "Sent") && (
                      <Button onClick={() => void cancel(r)}>{t("Cancel")}</Button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {q.hasNextPage && (
            <Button onClick={() => void q.fetchNextPage()} disabled={q.isFetchingNextPage}>
              {t("Show more")}
            </Button>
          )}
        </>
      )}
    </div>
  );
}
