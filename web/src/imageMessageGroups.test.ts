import { describe, expect, it } from "vitest";
import type { Message } from "./api";
import {
  groupImageMessages,
  imageMessageSource,
  isImageOnlyDelivery,
} from "./imageMessageGroups";

const image = {
  id: "image-1",
  name: "preview.png",
  bytes: 128,
  available: true,
};

function message(overrides: Partial<Message> = {}): Message {
  return {
    id: "message-1",
    text: "",
    author: "router",
    reply_to: null,
    router_state: null,
    router_error: null,
    artifacts: [image],
    ...overrides,
  };
}

describe("image-only message grouping", () => {
  it("groups consecutive same-source deliveries and keeps each quote", () => {
    const questionOne = message({
      id: "question-one",
      author: "user",
      text: "第一组",
      router_state: "completed",
      artifacts: undefined,
    });
    const questionTwo = message({
      id: "question-two",
      author: "user",
      text: "第二组",
      router_state: "completed",
      artifacts: undefined,
    });
    const first = message({
      id: "image-one",
      reply_to: questionOne.id,
      artifacts: [{ ...image, id: "image-one" }],
    });
    const second = message({
      id: "image-two",
      reply_to: questionTwo.id,
      artifacts: [{ ...image, id: "image-two" }],
    });
    const byId = new Map(
      [questionOne, questionTwo, first, second].map((item) => [item.id, item]),
    );

    const result = groupImageMessages([questionOne, first, second], byId);

    expect(result.groups).toHaveLength(1);
    expect(result.groups[0]?.images.map(({ file }) => file.id)).toEqual([
      "image-one",
      "image-two",
    ]);
    expect(
      result.groups[0]?.references.map(({ source }) => source?.id),
    ).toEqual(["question-one", "question-two"]);
    expect([...result.groupedIds]).toEqual(["image-one", "image-two"]);
  });

  it("breaks on explanatory text and a different source", () => {
    const one = message({
      id: "image-one",
      artifacts: [{ ...image, id: "image-one" }],
    });
    const note = message({
      id: "note",
      text: "先看横图，下面还有手机截图。",
      artifacts: undefined,
    });
    const two = message({
      id: "image-two",
      artifacts: [{ ...image, id: "image-two" }],
    });
    const otherAuthor = message({
      id: "image-three",
      author: "maintenance",
      artifacts: [{ ...image, id: "image-three" }],
    });
    const three = message({
      id: "image-four",
      artifacts: [{ ...image, id: "image-four" }],
    });
    const byId = new Map(
      [one, note, two, otherAuthor, three].map((item) => [item.id, item]),
    );

    const result = groupImageMessages(
      [one, note, two, otherAuthor, three],
      byId,
    );

    expect(result.groups).toHaveLength(0);
    expect(result.groupedIds.size).toBe(0);
  });

  it("keeps Markdown bodies, mixed attachments and pending messages out", () => {
    expect(
      isImageOnlyDelivery(
        message({ text: "![预览](/api/v1/artifacts/image-1)" }),
      ),
    ).toBe(false);
    expect(
      isImageOnlyDelivery(
        message({
          artifacts: [image, { ...image, id: "notes", name: "notes.txt" }],
        }),
      ),
    ).toBe(false);
    expect(
      isImageOnlyDelivery(message({ router_state: "awaiting_turn" })),
    ).toBe(false);
    expect(isImageOnlyDelivery(message())).toBe(true);
    expect(imageMessageSource(message({ author: "maintenance" }))).not.toBe(
      imageMessageSource(message({ author: "router" })),
    );
  });
});
