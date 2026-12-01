import { useEffect, useState } from "react";
import { pollChat } from "./chatPolling";

const validBuild = /^[a-f0-9]{64}$/;

export function htmlBuild(html: string) {
  // The build writes this exact marker. Do not parse or execute fetched HTML.
  return /<meta name="tend-web-build" content="([a-f0-9]{64})">/.exec(
    html,
  )?.[1];
}

export function useWebUpdate(enabled: boolean) {
  const [offered, setOffered] = useState<string>();
  const [dismissed, setDismissed] = useState<string>();
  useEffect(() => {
    if (!enabled) return;
    const current = document.querySelector<HTMLMetaElement>(
      'meta[name="tend-web-build"]',
    )?.content;
    if (!current || !validBuild.test(current)) return;
    return pollChat(
      async (signal) => {
        try {
          const response = await fetch("/", {
            cache: "no-store",
            redirect: "error",
            signal,
          });
          if (
            !response.ok ||
            !response.headers.get("Content-Type")?.startsWith("text/html")
          )
            return;
          const next = htmlBuild(await response.text());
          if (!signal.aborted) setOffered(next === current ? undefined : next);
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
  };
}
