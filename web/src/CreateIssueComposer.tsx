import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
} from "react";
import { createIssue, issueLink, operationId } from "./api";
import { navigate, trackPageVisit } from "./navigation";

function submitOnShortcut(
  event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>,
) {
  if (
    (event.metaKey || event.ctrlKey) &&
    event.key === "Enter" &&
    !event.nativeEvent.isComposing
  ) {
    event.preventDefault();
    event.currentTarget.form?.requestSubmit();
  }
}

export function CreateIssueComposer({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef<Element>(null);
  const promptInput = useRef<HTMLTextAreaElement>(null);
  const attempt = useRef<{ key: string; id: string }>(null);
  const [prompt, setPrompt] = useState("");
  const [title, setTitle] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    const element = dialog.current;
    if (open && element && !element.open) {
      opener.current = element.ownerDocument.activeElement;
      element.showModal();
      promptInput.current?.focus();
    } else if (!open) {
      if (element?.open) element.close();
      opener.current = null;
    }
  }, [open]);

  function dismiss() {
    if (sending) return;
    const element = dialog.current;
    element?.close();
    // The native dialog restores focus unless its opener is no longer visible.
    if (element && opener.current?.getClientRects().length === 0) {
      for (const selector of [
        ".create-issue-entry",
        ".board-nav-row a",
        '.phone-nav a[href="/issues"]',
      ]) {
        const fallback =
          element.ownerDocument.querySelector<HTMLElement>(selector);
        if (fallback?.getClientRects().length) {
          fallback.focus();
          break;
        }
      }
    }
    onClose();
  }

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
        dismiss();
      }}
    >
      <form onSubmit={(event) => void submit(event)}>
        <header className="create-issue-heading">
          <h2 id="create-issue-title">新建 Issue</h2>
          <button
            type="button"
            className="text-button"
            aria-label="关闭新建 Issue"
            onClick={dismiss}
            disabled={sending}
          >
            关闭
          </button>
        </header>
        <div className="create-issue-surface">
          <input
            id="create-issue-name"
            aria-label="标题（可选）"
            placeholder="标题（可选，留空自动从消息提取）"
            value={title}
            readOnly={sending}
            onChange={(event) => setTitle(event.target.value)}
            onKeyDown={submitOnShortcut}
          />
          <textarea
            id="create-issue-prompt"
            ref={promptInput}
            aria-label="第一条消息"
            placeholder="直接描述问题、调研目标或希望推进的事项…"
            rows={4}
            value={prompt}
            readOnly={sending}
            onChange={(event) => setPrompt(event.target.value)}
            onKeyDown={submitOnShortcut}
          />
        </div>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <footer>
          <span className="create-issue-shortcut">⌘ / Ctrl + Enter 发送</span>
          <button
            type="button"
            className="text-button create-issue-cancel"
            onClick={dismiss}
            disabled={sending}
          >
            取消
          </button>
          <button
            className="create-issue-submit"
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
