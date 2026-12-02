import { useRef, useState } from "react";
import {
  createIssueGroup,
  operationId,
  type IssueGroupStatus,
  type IssueGroupView,
} from "./api";

export function IssueGroupEntry({
  issue,
  group,
  onAccepted,
}: {
  issue: string;
  group: IssueGroupView;
  onAccepted: (receipt: IssueGroupStatus) => void;
}) {
  const operation = useRef<string | null>(null);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  async function create() {
    setSending(true);
    setError("");
    operation.current ??= operationId();
    try {
      const result = await createIssueGroup(issue, operation.current);
      operation.current = null;
      onAccepted(result);
    } catch (failure) {
      setError(
        failure instanceof Error ? failure.message : "暂时无法提交建群请求",
      );
    } finally {
      setSending(false);
    }
  }

  if (group.group_url)
    return (
      <span>
        <a href={group.group_url} target="_blank" rel="noreferrer">
          打开飞书工作群
        </a>
        {group.state === "stopped" && <> · 已停止同步</>}
      </span>
    );
  if (group.state === "stopped") return <span>建群已停止</span>;
  if (group.state === "pending")
    return (
      <span role="status">
        正在建群…{group.last_error && `（${group.last_error}）`}
      </span>
    );
  return (
    <>
      <button
        className="group-create"
        type="button"
        disabled={sending || !group.creation_enabled}
        onClick={() => void create()}
      >
        {sending ? "正在提交…" : "创建飞书工作群"}
      </button>
      {!group.creation_enabled && <span>未配置飞书群同步</span>}
      {error && <span role="alert">{error}</span>}
    </>
  );
}
