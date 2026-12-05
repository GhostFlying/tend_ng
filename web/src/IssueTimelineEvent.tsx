import { AgentName } from "./AgentName";
import type { ReactNode } from "react";
import { issueLink, issueTitle } from "./api";
import type { IssueDeliveryIssue, IssueMessage, IssueTitleChange } from "./api";
import { ChatLineTime, useTimeRow } from "./chatTime";
import { titleChangeId, titleChangeKey } from "./titleTimeline";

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
        <span className="message-state">来自主对话</span>
      </>
    ) : (
      <span className="author">来自主对话</span>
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
  children,
}: {
  message: IssueMessage;
  descendant: boolean;
  children?: ReactNode;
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
      {children}
    </li>
  );
}

export function IssueTitleChangeEvent({
  change,
  source,
  current,
  children,
}: {
  change: IssueTitleChange;
  source?: IssueDeliveryIssue;
  current?: string;
  children?: ReactNode;
}) {
  const timeRowId = `title-change:${titleChangeKey(change)}`;
  const timeRow = useTimeRow(timeRowId);
  return (
    <li
      className="title-change-row message-heading"
      data-title-change={titleChangeKey(change)}
      data-title-operation={change.operation_id}
      data-title-change-actor={
        change.actor.kind === "owner" ? change.actor.agent_id : "user"
      }
      id={`message-${titleChangeId(change)}`}
      {...timeRow}
    >
      <span>
        <strong>
          {change.actor.kind === "owner" ? (
            <AgentName
              name={change.actor.agent_id}
              link={change.agent_link}
              preview={change.agent_preview}
            />
          ) : (
            "用户"
          )}
        </strong>{" "}
        把标题从
        <span className="title-change-old">「{change.old_title}」</span>
        改成
        <span className="title-change-new">「{change.new_title}」</span>
      </span>
      {source && source.id !== current && (
        <a href={issueLink(source.id, source.number)}>
          子 Issue #{source.number}
        </a>
      )}
      <ChatLineTime timestamp={change.changed_at} row={timeRowId} />
      {children}
    </li>
  );
}
