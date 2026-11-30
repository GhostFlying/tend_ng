import { createContext } from "react";
import type { AgentPreviewRoster } from "./api";

export function indexAgentPreviewRoster(
  roster: AgentPreviewRoster | undefined,
) {
  if (!roster) return undefined;
  return {
    router: roster.router,
    runners: new Map(
      roster.runners.map((runner) => [runner.runner_id, runner]),
    ),
  };
}

// Issue overview already polls independently of timeline pagination. Every
// signature under this Issue can use the same latest directory evidence.
export const AgentPreviewRosterContext =
  createContext<ReturnType<typeof indexAgentPreviewRoster>>(undefined);
