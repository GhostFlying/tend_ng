import { describe, expect, it } from "vitest";
import {
  artifactImageMime,
  issueLink,
  issueTitle,
  mergeMainChatMessages,
  mainReceipt,
  mergeMessages,
} from "./api";
import type { Message } from "./api";

function message(id: string): Message {
  return {
    id,
    text: id,
    author: "router",
    reply_to: null,
    router_state: null,
    router_error: null,
  };
}

describe("chat pages", () => {
  it("updates a cached off-page receipt when the ordinary queue advances", () => {
    const old = { ...message("a"), main_queue_seq: 18 };
    const next = { ...message("b"), main_queue_seq: 21 };
    const active = { first_pending: 18, activity: "processing" as const };
    expect(mainReceipt(old, active)).toBe("处理中");
    expect(mainReceipt(next, active)).toBe("已收到");
    expect(mainReceipt(old, { ...active, activity: "accepted" })).toBeNull();
    expect(mainReceipt(old, { ...active, first_pending: 21 })).toBeNull();
    expect(
      mainReceipt(next, { first_pending: null, activity: null }),
    ).toBeNull();
  });

  it("reuses unchanged main Chat rows but updates old receipts and appends a reply", () => {
    const older = message("older");
    const settled = {
      ...message("settled"),
      author: "user" as const,
      router_state: "queued" as const,
    };
    const current = [older, settled];
    expect(mergeMainChatMessages(current, [{ ...settled }])).toBe(current);
    const changed = { ...settled, router_state: "completed" as const };
    const added = { ...message("reply"), reply_to: settled.id };
    const next = mergeMainChatMessages(current, [changed, added]);
    expect(next).toEqual([older, changed, added]);
    expect(next[0]).toBe(older);
    expect(next[1]).toBe(changed);
  });

  it("updates repeated messages without moving or dropping other messages", () => {
    const prior = [message("first"), message("second")];
    const update = { ...message("second"), text: "updated" };
    expect(mergeMessages(prior, [update, message("third")])).toEqual([
      message("first"),
      update,
      message("third"),
    ]);
  });

  it("preserves an explicit answer and other comments when a late receipt groups the final", () => {
    const base = {
      issue_id: "issue",
      issue_title: "Guide",
      kind: "agent" as const,
      author: "Laurel",
      text: "",
      reply_to: null,
      run_id: "run",
      source_message_id: null,
    };
    const comment = {
      ...message("progress"),
      issue: { ...base, id: "progress" },
    };
    const standalone = {
      ...message("final"),
      issue: {
        ...base,
        id: "final",
        native_reply: {
          primary: "native" as const,
          user_message_ids: ["question"],
        },
      },
    };
    const answer = {
      ...message("answer"),
      issue: {
        ...base,
        id: "answer",
        reply_to: "question",
        native_reply: {
          primary: "message" as const,
          user_message_ids: ["question"],
          original_text: "final",
        },
      },
    };
    expect(mergeMessages([comment, standalone], [answer])).toEqual([
      comment,
      answer,
    ]);
    expect(mergeMessages([answer], [comment, standalone], true)).toEqual([
      comment,
      answer,
    ]);
    const pending = {
      ...answer,
      issue: { ...answer.issue, native_reply: undefined },
    };
    expect(mergeMessages([pending, standalone], [answer], true)).toEqual([
      answer,
    ]);
  });

  it("inserts an older page in order and retains the later observation of duplicates", () => {
    const latest = { ...message("second"), text: "updated" };
    expect(
      mergeMessages([latest], [message("first"), message("second")], true),
    ).toEqual([message("first"), latest]);
  });
});

describe("Issue references", () => {
  it("prefers the permanent short number for links and labels", () => {
    expect(issueLink("original-id", 42)).toBe("/issues/42");
    expect(issueTitle("Example", 42)).toBe("#42 Example");
  });

  it("uses the original link and title when an older response has no number", () => {
    expect(issueLink("original-id")).toBe("/issues/original-id");
    expect(issueTitle("Example")).toBe("Example");
  });
});

describe("artifact image names", () => {
  it("recognizes supported raster extensions case-insensitively", () => {
    expect(artifactImageMime("preview.PNG")).toBe("image/png");
    expect(artifactImageMime("photo.jpeg")).toBe("image/jpeg");
    expect(artifactImageMime("animation.gif")).toBe("image/gif");
    expect(artifactImageMime("wide.webp")).toBe("image/webp");
    expect(artifactImageMime("still.avif")).toBe("image/avif");
  });

  it("leaves documents and active formats on the download path", () => {
    expect(artifactImageMime("report.md")).toBeUndefined();
    expect(artifactImageMime("preview.html")).toBeUndefined();
    expect(artifactImageMime("vector.svg")).toBeUndefined();
  });
});
