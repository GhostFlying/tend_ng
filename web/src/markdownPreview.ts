import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";
import { EXIT, visit } from "unist-util-visit";

const parser = unified().use(remarkParse).use(remarkGfm);

export function markdownPreview(markdown: string): string {
  let line: number | undefined;
  let preview = "";
  visit(parser.parse(markdown), (node) => {
    if (line !== undefined && node.position?.start.line !== line) return EXIT;
    if (node.type === "tableCell" && preview) preview += " ";

    let value: string;
    if (node.type === "image" || node.type === "imageReference")
      value = node.alt ?? "";
    else if (
      node.type === "text" ||
      node.type === "inlineCode" ||
      node.type === "code"
    )
      value = node.value;
    else return;

    // Preserve spaces between inline nodes after the first visible word.
    const content = preview ? value : value.trimStart();
    if (!content) return;
    line ??= node.position?.start.line;
    const end = content.search(/[\r\n]/);
    if (end < 0) preview += content;
    else {
      preview += content.slice(0, end);
      return EXIT;
    }
  });
  return preview.trim();
}
