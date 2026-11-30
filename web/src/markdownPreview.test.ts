import { describe, expect, it } from "vitest";
import { markdownPreview } from "./markdownPreview";

describe("folded Markdown preview", () => {
  it("preserves visible words, code literals and link labels on the first line", () => {
    const text = [
      "",
      "## **复核** [变更][change] · `a_b*c` · ~~旧~~ ![截图](image.png)",
      "后续说明",
      "",
      "[change]: https://example.test",
    ].join("\n");
    expect(markdownPreview(text)).toBe("复核 变更 · a_b*c · 旧 截图");
  });

  it("reads the first visible line of nested blocks, fenced code and tables", () => {
    expect(markdownPreview("> - **提交**\n> - 其他说明")).toBe("提交");
    expect(markdownPreview("---\n\n```js\n\nconst a = 1;\nnext();\n```")).toBe(
      "const a = 1;",
    );
    expect(
      markdownPreview("| 结果 | 提交 |\n| --- | --- |\n| 通过 | abc |"),
    ).toBe("结果 提交");
  });

  it("stops at a soft or hard break and keeps escaped punctuation", () => {
    expect(markdownPreview("a  \n**b**")).toBe("a");
    expect(markdownPreview("a\nb")).toBe("a");
    expect(markdownPreview("\\*字面量\\*")).toBe("*字面量*");
    expect(markdownPreview("<!-- hidden -->\n\n---")).toBe("");
  });
});
