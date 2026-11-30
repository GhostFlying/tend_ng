import { AgentName } from "./AgentName";
import { issueLink, issueTitle } from "./api";
import type { IssueMessage } from "./api";
import { ChatLineTime, useTimeRow } from "./chatTime";

export function DispatchAuthor({
  provenance,
  link,
  preview,
}: {
  provenance: IssueMessage["dispatch_provenance"];
  link?: IssueMessage["agent_link"];
  preview?: IssueMessage["agent_preview"];
}) {
  if (provenance?.origin === "main_chat") {
    return provenance.agent_name ? (
      <>
        <span className="author">
          <AgentName
            name={provenance.agent_name}
            link={link}
            preview={preview}
          />
        </span>
        <span className="message-state">来自主会话</span>
      </>
    ) : (
      <span className="author">来自主会话</span>
    );
  }
  if (provenance?.origin === "other_chat") {
    return <span className="author">来自其他会话</span>;
  }
  return (
    <span className="author">
      <AgentName
        name={provenance?.agent_name ?? "Issue 委派"}
        link={link}
        preview={preview}
      />
    </span>
  );
}

export function IssueTakeoverEvent({
  message,
  descendant,
}: {
  message: IssueMessage;
  descendant: boolean;
}) {
  const timeRow = useTimeRow(`takeover:${message.id}`);
  return (
    <li
      className="takeover-row message-heading"
      id={`message-${message.id}`}
      {...timeRow}
    >
      <span>
        <strong>
          <AgentName
            name={message.author}
            link={message.agent_link}
            preview={message.agent_preview}
          />
        </strong>{" "}
        已接手
      </span>
      {descendant && (
        <a
          className="issue-link"
          href={issueLink(message.issue_id, message.short_number)}
        >
          {issueTitle(message.issue_title, message.short_number)}
        </a>
      )}
      <ChatLineTime
        timestamp={message.created_at}
        row={`takeover:${message.id}`}
      />
    </li>
  );
}
