import type { AgentDefinitionLink } from "./api";

export function agentKey(runner: string, agent: string) {
  return `${runner}:${agent}`;
}

export function AgentName({
  name,
  link,
}: {
  name: string;
  link?: AgentDefinitionLink;
}) {
  let params: URLSearchParams;
  if (link?.kind === "runner" && link.agent_id === name) {
    params = new URLSearchParams({
      selected: agentKey(link.runner_id, link.agent_id),
      assignment: link.assignment_id,
    });
  } else if (link?.kind === "router" && link.name === name) {
    params = new URLSearchParams({ selected: "router", router: link.name });
  } else {
    return name;
  }

  return (
    <a className="agent-name-link" href={`/agents?${params}`}>
      {name}
    </a>
  );
}
