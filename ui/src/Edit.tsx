// The page that changes a response its respondent sent: /forms/f/{workspace}/{form}/edit/{token}. The link in the thanks
// (and in the mail, when there is an address) is the right to change that one response, for as long as the form's window
// is open. The answers shown are the last ones kept; sending replaces them and the server keeps what they replaced.

import { useQuery } from "@tanstack/react-query";
import { Lock, SearchX } from "lucide-react";
import { useEffect, useRef } from "react";
import { useParams } from "react-router";
import { api, ApiError, bootstrap, shell, t as tr } from "@ferrum/client";
import { Button, FormSkeleton } from "@ferrum/kit";
import { Notice } from "./Done";
import type { Editable, Receipt } from "./model";
import { Frame, Runner } from "./Runner";
import { formPath, siteBase } from "./site";

async function load(tenant: string, slug: string, token: string, signal?: AbortSignal): Promise<Editable | { gone: string }> {
  try {
    return await api.get<Editable>(`${siteBase(tenant)}/f/${encodeURIComponent(slug)}/edit/${encodeURIComponent(token)}`, undefined, signal);
  } catch (e) {
    if (e instanceof ApiError && (e.status === 403 || e.status === 404)) return { gone: e.message };
    throw e;
  }
}

export function EditPage() {
  const { tenant = "", slug = "", token = "" } = useParams();
  const boot = bootstrap();
  const zone = boot?.locale.timezone ?? "UTC";
  useEffect(() => shell().ready(), []);
  const q = useQuery({ queryKey: ["edit", tenant, slug, token], queryFn: ({ signal }) => load(tenant, slug, token, signal), staleTime: Infinity, retry: false, refetchOnWindowFocus: false });
  const revision = useRef(0);
  useEffect(() => {
    if (q.data && "response" in q.data) revision.current = q.data.response.revision;
  }, [q.data]);
  if (q.error) {
    return (
      <Frame>
        <Notice icon={<SearchX size={26} />} title={tr("We could not open this response")} actions={<Button onClick={() => void q.refetch()}>{tr("Try again")}</Button>}>
          <p>{tr("Check your connection and try again.")}</p>
        </Notice>
      </Frame>
    );
  }
  if (q.isPending) {
    return (
      <Frame>
        <FormSkeleton />
      </Frame>
    );
  }
  const data = q.data;
  if (!data || "gone" in data) {
    return (
      <Frame>
        <Notice icon={<Lock size={26} />} title={tr("This response can no longer be changed")}>
          <p>{tr("The link has expired, or the form no longer takes changes.")}</p>
          <p>
            <a href={formPath(tenant, slug)}>{tr("Open the form")}</a>
          </p>
        </Notice>
      </Frame>
    );
  }
  const send = async (answers: Record<string, unknown>): Promise<Receipt> => {
    try {
      const saved = await api.put<{ revision: number; record_unchanged: boolean }>(`${siteBase(tenant)}/f/${encodeURIComponent(slug)}/edit/${encodeURIComponent(token)}`, { revision: revision.current, answers });
      revision.current = saved.revision;
      const note = saved.record_unchanged ? ` ${tr("The record already made from it is not changed.")}` : "";
      return { status: "received", message: `${tr("Your response was changed.")}${note}`, redirect_url: null, replayed: false };
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) throw new Error(tr("This response was changed somewhere else since you opened it. Reload this page to see the latest answers."));
      throw e;
    }
  };
  return <Runner form={data.form} prefill={data.response.answers} zone={zone} workspace={boot?.workspace.name} send={send} />;
}
