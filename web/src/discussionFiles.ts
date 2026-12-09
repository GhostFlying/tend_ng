import type { MainChatFile } from "./mainChatRefreshDraft";

const MiB = 1024 * 1024;
export const maxFileBytes = 16 * MiB;
export const maxMessageBytes = 32 * MiB;
export const maxMessageFiles = 8;
const extensions = [
  ".png",
  ".jpg",
  ".jpeg",
  ".gif",
  ".webp",
  ".avif",
  ".pdf",
  ".zip",
  ".txt",
  ".log",
  ".md",
  ".csv",
  ".json",
  ".rtf",
  ".doc",
  ".docx",
  ".xls",
  ".xlsx",
  ".ppt",
  ".pptx",
  ".odt",
  ".ods",
  ".odp",
];
export const issueFileAccept = extensions.join(",");

export function issueFileError(existing: MainChatFile[], selected: File[]) {
  if (existing.length + selected.length > maxMessageFiles)
    return "每条讨论消息最多添加 8 个附件。";
  let total = existing.reduce((bytes, file) => bytes + (file.bytes ?? 0), 0);
  for (const file of selected) {
    if (
      !extensions.some((extension) =>
        file.name.toLowerCase().trimEnd().endsWith(extension),
      )
    )
      return `不支持的附件类型：${file.name}`;
    if (file.size > maxFileBytes) return `附件不能超过 16 MiB：${file.name}`;
    total += file.size;
  }
  return total > maxMessageBytes ? "每条消息的附件合计不能超过 32 MiB。" : "";
}

export function fileSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < MiB) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / MiB).toFixed(1)} MiB`;
}
