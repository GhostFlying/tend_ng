import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { AgentName } from "./AgentName";
import {
  AgentPreviewRosterContext,
  indexAgentPreviewRoster,
} from "./agentPreviewRoster";
import type { AgentDefinitionLink, AgentNamePreview } from "./api";

const link = {
  kind: "runner",
  agent_id: "Aster",
  runner_id: "runner-old",
  assignment_id: "claim-old",
} satisfies AgentDefinitionLink;

const preview = {
  kind: "runner",
  agent_id: "Aster",
  runner_id: "runner-old",
  host_id: "fixture-host",
  source: { category: "investigation", model: "fixture-original" },
} satisfies AgentNamePreview;

it("keeps older responses linkable without inventing a description", () => {
  const html = renderToStaticMarkup(<AgentName name="Aster" link={link} />);
  expect(html).toContain(
    "selected=runner-old%3AAster&amp;assignment=claim-old",
  );
  expect(html).not.toContain("aria-describedby");
});

it("describes the original assignment on a focusable name without a link", () => {
  const html = renderToStaticMarkup(
    <AgentName name="Aster" preview={preview} />,
  );
  expect(html).toContain('tabindex="0"');
  expect(html).toContain("aria-describedby");
  expect(html).toContain("当时分配的配置");
  expect(html).toContain("fixture-original");
  expect(html).toContain("无可确认的现行定义");
  expect(html).not.toContain("href");
});

it("does not combine a link and preview for same-named agents on different Runners", () => {
  const html = renderToStaticMarkup(
    <AgentName
      name="Aster"
      link={link}
      preview={{ ...preview, runner_id: "runner-new" }}
    />,
  );
  expect(html).toContain("selected=runner-old%3AAster");
  expect(html).not.toContain("aria-describedby");
  expect(html).not.toContain("runner-new");
});

it("keeps assignment evidence but updates current fields from the exact roster entry", () => {
  const roster = indexAgentPreviewRoster({
    router: null,
    runners: [
      {
        runner_id: link.runner_id,
        host_id: preview.host_id,
        agents: { Aster: { category: "investigation", model: "new-model" } },
      },
    ],
  });
  const html = renderToStaticMarkup(
    <AgentPreviewRosterContext value={roster}>
      <AgentName name="Aster" link={link} preview={preview} />
      <AgentName name="Aster" preview={preview} />
    </AgentPreviewRosterContext>,
  );
  expect(html.match(/href=/g)).toHaveLength(1);
  expect(html.match(/fixture-original/g)).toHaveLength(2);
  expect(html.match(/new-model/g)).toHaveLength(1);
});

it("withdraws a stale link if even an identically named binding has the wrong host", () => {
  const roster = indexAgentPreviewRoster({
    router: null,
    runners: [
      {
        runner_id: link.runner_id,
        host_id: "other-host",
        agents: { Aster: { category: "review", model: "unrelated-model" } },
      },
    ],
  });
  const html = renderToStaticMarkup(
    <AgentPreviewRosterContext value={roster}>
      <AgentName name="Aster" link={link} preview={preview} />
    </AgentPreviewRosterContext>,
  );
  expect(html).toContain("fixture-original");
  expect(html).not.toContain("unrelated-model");
  expect(html).not.toContain("href");
});
