import { useEffect, useState } from "react";
import { pollChat } from "./chatPolling";

const validBuild = /^[a-f0-9]{64}$/;

function currentBuild() {
  const current = document.querySelector<HTMLMetaElement>(
    'meta[name="tend-web-build"][data-main-chat-draft="1"]',
  )?.content;
  return current && validBuild.test(current) ? current : undefined;
}

async function refreshedBuild(current: string, signal: AbortSignal) {
  const response = await fetch("/", {
    cache: "no-store",
    redirect: "error",
    signal,
  });
  if (
    !response.ok ||
    !response.headers.get("Content-Type")?.startsWith("text/html")
  )
    throw new Error("Web version unavailable");
  // The build writes this exact marker. Older shells cannot consume the draft.
  const next =
    /<meta name="tend-web-build" content="([a-f0-9]{64})" data-main-chat-draft="1">/.exec(
      await response.text(),
    )?.[1];
  return next === current ? undefined : next;
}

export function useWebUpdate(enabled: boolean) {
  const [offered, setOffered] = useState<string>();
  const [dismissed, setDismissed] = useState<string>();
  useEffect(() => {
    const current = enabled && currentBuild();
    if (!current) return;
    return pollChat(
      async (signal) => {
        try {
          const next = await refreshedBuild(current, signal);
          if (!signal.aborted) setOffered(next);
        } catch {
          // Keep the current page usable and retry on the normal cadence.
        }
      },
      60_000,
      true,
    );
  }, [enabled]);
  return {
    available: enabled && !!offered && offered !== dismissed,
    dismiss: () => setDismissed(offered),
    async confirm(signal: AbortSignal) {
      const current = currentBuild();
      const next = current ? await refreshedBuild(current, signal) : undefined;
      if (!signal.aborted) setOffered(next);
      return !!next && !signal.aborted;
    },
  };
}
