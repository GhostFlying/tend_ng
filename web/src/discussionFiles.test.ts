import { describe, expect, it } from "vitest";
import { fileSize, issueFileError, maxFileBytes } from "./discussionFiles";

function file(name: string, size = 0): File {
  return { name, size } as File;
}

describe("Issue composer files", () => {
  it("accepts a mixed batch at the size limit", () => {
    const existing = [{ key: "old", name: "notes.txt", bytes: maxFileBytes }];
    expect(issueFileError(existing, [file("截图.PNG", maxFileBytes)])).toBe("");
    expect(
      issueFileError(existing, [
        file("截图.PNG", maxFileBytes),
        file("add.md", 1),
      ]),
    ).toContain("32 MiB");
  });

  it("accepts common office formats as download-only files", () => {
    expect(
      issueFileError(
        [],
        [
          file("acceptance.docx"),
          file("checklist.xlsx"),
          file("slides.pptx"),
          file("design.odt"),
          file("legacy.doc"),
        ],
      ),
    ).toBe("");
  });

  it("rejects unsupported extensions, oversized files, and more than eight files", () => {
    expect(issueFileError([], [file("page.html")])).toContain("不支持");
    expect(issueFileError([], [file("art.svg")])).toContain("不支持");
    expect(issueFileError([], [file("large.zip", maxFileBytes + 1)])).toContain(
      "16 MiB",
    );
    expect(
      issueFileError(
        [],
        Array.from({ length: 9 }, (_, index) => file(`${index}.md`)),
      ),
    ).toContain("8 个");
  });

  it("shows human-readable sizes without confusing units", () => {
    expect(fileSize(3)).toBe("3 B");
    expect(fileSize(1536)).toBe("1.5 KiB");
    expect(fileSize(maxFileBytes)).toBe("16.0 MiB");
  });
});
