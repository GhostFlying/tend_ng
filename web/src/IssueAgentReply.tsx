import { AgentName } from "./AgentName";
import { memo, useState, type ReactNode } from "react";
import {
  issueLink,
  issueTitle,
  type Artifact,
  type IssueMessage,
  type Message,
} from "./api";
import { Markdown } from "./Markdown";
import { ChatLineTime, useTimeRow } from "./chatTime";
import { markdownPreview } from "./markdownPreview";

type NativeReply = NonNullable<IssueMessage["native_reply"]>;

const primaryLabels: Record<NativeReply["primary"], string> = {
  native: "",
  message: "",
  report: "交付报告",
  review: "评审结论",
};

const ChildReplyPreview = memo(function ChildReplyPreview({
  text,
}: {
  text: string;
}) {
  return <span className="child-agent-preview">{markdownPreview(text)}</span>;
});

function OriginalReply({
  text,
  artifacts,
}: {
  text: string;
  artifacts?: Artifact[];
}) {
  const [open, setOpen] = useState(false);
  return (
    <details
      className="original-agent-reply"
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>Agent 原答复</summary>
      {open && <Markdown text={text} variant="chat" artifacts={artifacts} />}
    </details>
  );
}

export function IssueAgentReply({
  message,
  nativeReply,
  artifacts,
  descendant,
  messagesById,
  onReply,
  receipts,
}: {
  message: IssueMessage;
  nativeReply: NativeReply;
  artifacts?: Artifact[];
  descendant: boolean;
  messagesById: ReadonlyMap<string, Message>;
  onReply?: () => void;
  receipts?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const timeRowId = `reply:${message.id}`;
  const timeRow = useTimeRow(timeRowId);
  const label = primaryLabels[nativeReply.primary];
  const questionIds = new Set(nativeReply.user_message_ids);
  if (message.reply_to) questionIds.add(message.reply_to);
  const issue = issueTitle(message.issue_title, message.short_number);
  const source = (
    <a
      className="issue-link"
      href={issueLink(message.issue_id, message.short_number)}
    >
      {issue}
    </a>
  );
  const body = (
    <>
      {Array.from(questionIds, (id, i) => (
        <a key={id} className="reference" href={`#message-${id}`}>
          {messagesById.get(id)?.text ||
            (questionIds.size > 1 ? `查看原问题 ${i + 1}` : "查看原问题")}
        </a>
      ))}
      <Markdown text={message.text} variant="chat" artifacts={artifacts} />
      {nativeReply.original_text && (
        <OriginalReply text={nativeReply.original_text} artifacts={artifacts} />
      )}
      {onReply && (
        <button type="button" className="text-button" onClick={onReply}>
          回复
        </button>
      )}
    </>
  );

  if (descendant && nativeReply.primary !== "message") {
    return (
      <li className="message" id={`message-${message.id}`} {...timeRow}>
        <div className="child-agent-reply">
          <div className="child-agent-heading">
            <button
              type="button"
              className="text-button child-agent-toggle"
              aria-expanded={open}
              aria-controls={`child-reply-${message.id}`}
              aria-label={open ? "收起子 Issue 答复" : "展开子 Issue 答复"}
              onClick={() => setOpen(!open)}
            >
              <span aria-hidden="true">{open ? "▾" : "▸"}</span>
            </button>
            <span className="child-agent-source" title={issue}>
              {message.short_number
                ? `#${message.short_number}`
                : message.issue_title}
            </span>
            <strong>
              <AgentName
                name={message.author}
                link={message.agent_link}
                preview={message.agent_preview}
              />
            </strong>
            <ChildReplyPreview text={message.text} />
            <ChatLineTime timestamp={message.created_at} row={timeRowId} />
          </div>
          <div id={`child-reply-${message.id}`} hidden={!open}>
            {open && (
              <div className="child-agent-body">
                {source}
                {body}
              </div>
            )}
          </div>
        </div>
        {receipts}
      </li>
    );
  }

  return (
    <li className="message" id={`message-${message.id}`} {...timeRow}>
      <div className="message-heading">
        <span className="author">
          <AgentName
            name={message.author}
            link={message.agent_link}
            preview={message.agent_preview}
          />
        </span>
        {label && <span className="message-state">{label}</span>}
        {descendant && source}
        <ChatLineTime timestamp={message.created_at} row={timeRowId} />
      </div>
      {body}
      {receipts}
    </li>
  );
}
