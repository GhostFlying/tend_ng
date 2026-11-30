import { useContext } from "react";
import type { AgentDefinitionLink, AgentNamePreview } from "./api";
import { AgentPreviewName } from "./AgentPreviewName";
import { AgentPreviewRosterContext } from "./agentPreviewRoster";

export function agentKey(runner: string, agent: string) {
  return `${runner}:${agent}`;
}

export function AgentName({
  name,
  link,
  preview,
}: {
  name: string;
  link?: AgentDefinitionLink;
  preview?: AgentNamePreview;
}) {
  const roster = useContext(AgentPreviewRosterContext);
  let href: string | undefined;
  let facts: AgentNamePreview | undefined;
  if (link?.kind === "runner" && link.agent_id === name) {
    href = `/agents?${new URLSearchParams({
      selected: agentKey(link.runner_id, link.agent_id),
      assignment: link.assignment_id,
    })}`;
    if (
      preview?.kind === "runner" &&
      preview.agent_id === name &&
      preview.runner_id === link.runner_id
    ) {
      facts = preview;
      if (roster) {
        const runner = roster.runners.get(link.runner_id);
        const current =
          runner?.host_id === preview.host_id &&
          Object.hasOwn(runner.agents, name)
            ? runner.agents[name]
            : undefined;
        facts = { ...preview, current };
        if (!current) href = undefined;
      }
    }
  } else if (link?.kind === "router" && link.name === name) {
    if (!roster || roster.router?.name === name) {
      href = `/agents?${new URLSearchParams({ selected: "router", router: name })}`;
      if (preview?.kind === "router" && preview.name === name)
        facts = roster?.router ?? preview;
    }
  } else if (!link && preview?.kind === "runner" && preview.agent_id === name) {
    // A live directory cannot create a new link for an unlinked signature.
    facts = { ...preview, current: undefined };
  }

  if (facts)
    return <AgentPreviewName name={name} href={href} preview={facts} />;
  return href ? (
    <a className="agent-name-link" href={href}>
      {name}
    </a>
  ) : (
    name
  );
}
