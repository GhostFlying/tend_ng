import { useEffect, useRef, useState, type FormEvent } from "react";
import { createIssue, issueLink, operationId } from "./api";
import { navigate, trackPageVisit } from "./navigation";

export function CreateIssueComposer({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const promptInput = useRef<HTMLTextAreaElement>(null);
  const attempt = useRef<{ key: string; id: string }>(null);
  const [prompt, setPrompt] = useState("");
  const [title, setTitle] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    const element = dialog.current;
    if (open && element && !element.open) {
      element.showModal();
      promptInput.current?.focus();
    } else if (!open && element?.open) {
      element.close();
    }
  }, [open]);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const text = prompt.trim();
    if (!text || sending) return;
    const name = title.trim();
    const key = JSON.stringify([text, name]);
    if (attempt.current?.key !== key)
      attempt.current = { key, id: operationId() };
    setSending(true);
    setError("");
    const stillVisiting = trackPageVisit();
    let destination: string | undefined;
    try {
      const receipt = await createIssue({
        operation_id: attempt.current.id,
        prompt: text,
        title: name || undefined,
      });
      attempt.current = null;
      setPrompt("");
      setTitle("");
      onClose();
      destination = issueLink(receipt.issue_id, receipt.short_number);
    } catch (reason) {
      setError(
        reason instanceof TypeError
          ? "暂时无法确认是否创建成功。再次发送原文会重试同一次提交。"
          : reason instanceof Error
            ? reason.message
            : "暂时无法创建 Issue。",
      );
    } finally {
      if (stillVisiting() && destination) navigate(destination);
      setSending(false);
    }
  }

  return (
    <dialog
      ref={dialog}
      className="create-issue-dialog"
      aria-labelledby="create-issue-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!sending) onClose();
      }}
    >
      <form onSubmit={(event) => void submit(event)}>
        <header className="create-issue-heading">
          <h2 id="create-issue-title">新建 Issue</h2>
          <button
            type="button"
            className="text-button"
            aria-label="关闭新建 Issue"
            onClick={onClose}
            disabled={sending}
          >
            关闭
          </button>
        </header>
        <p>从一个问题或想法开始，负责人会在新的 Issue 里回复。</p>
        <label htmlFor="create-issue-prompt">第一条消息</label>
        <textarea
          id="create-issue-prompt"
          ref={promptInput}
          rows={5}
          placeholder="想先聊什么，或者希望推进什么？"
          value={prompt}
          readOnly={sending}
          onChange={(event) => setPrompt(event.target.value)}
        />
        <details>
          <summary>自定义标题（可选）</summary>
          <label htmlFor="create-issue-name">标题</label>
          <input
            id="create-issue-name"
            value={title}
            readOnly={sending}
            onChange={(event) => setTitle(event.target.value)}
          />
        </details>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <footer>
          <button
            className="primary"
            type="submit"
            disabled={!prompt.trim() || sending}
          >
            {sending ? "正在打开…" : "开始对话"}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
