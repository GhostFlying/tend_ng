// Cancel hidden-tab reads and revalidate immediately when the tab returns.
// Each request owns its cancellation and its successor timer, including when
// a browser lets an aborted fetch settle after the next request has started.
export function pollChat(
  update: (signal: AbortSignal) => Promise<void | false>,
  delay: number,
  foregroundOnly: boolean,
) {
  let timer: number | undefined;
  let active: AbortController | undefined;
  let stopped = false;

  async function run() {
    if (stopped || active || (foregroundOnly && document.hidden)) return;
    const request = new AbortController();
    active = request;
    let again: void | false = undefined;
    try {
      again = await update(request.signal);
    } finally {
      if (active === request) {
        active = undefined;
        if (again !== false && !stopped) timer = window.setTimeout(run, delay);
      }
    }
  }

  function cancel() {
    window.clearTimeout(timer);
    const request = active;
    active = undefined;
    request?.abort();
  }

  function onVisibility() {
    cancel();
    if (!document.hidden) void run();
  }

  if (foregroundOnly)
    document.addEventListener("visibilitychange", onVisibility);
  void run();
  return () => {
    stopped = true;
    cancel();
    if (foregroundOnly)
      document.removeEventListener("visibilitychange", onVisibility);
  };
}
