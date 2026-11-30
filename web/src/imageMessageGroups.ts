import { artifactImageMime } from "./api";
import type { Artifact, Message } from "./api";
import type { ArtifactGalleryItem } from "./ArtifactGallery";

export type ImageMessageGroup = {
  key: string;
  messages: Message[];
  images: ArtifactGalleryItem[];
  references: {
    source?: Message;
    showReference: boolean;
  }[];
};

export type ImageMessageGrouping = {
  groups: ImageMessageGroup[];
  groupedIds: ReadonlySet<string>;
};

function imageFiles(message: Message): Artifact[] {
  return (
    message.artifacts?.filter(
      (artifact) => artifactImageMime(artifact.name) !== undefined,
    ) ?? []
  );
}

export function isImageOnlyDelivery(message: Message) {
  if (message.text.trim() || message.router_state !== null) return false;
  if (message.router_error || message.attention || message.approval)
    return false;
  if (message.issue_ids?.length || message.discussion_progress?.length)
    return false;
  const artifacts = message.artifacts ?? [];
  if (!artifacts.length || imageFiles(message).length !== artifacts.length)
    return false;
  const issue = message.issue;
  if (!issue) return true;
  if (issue.native_reply) return false;
  return issue.kind === "agent" || issue.kind === "relay";
}

export function imageMessageSource(message: Message) {
  const issue = message.issue;
  if (!issue) return [message.author, message.discussion_id ?? ""].join("\0");
  return [
    issue.issue_id,
    issue.kind,
    issue.author,
    JSON.stringify(issue.agent_link ?? null),
    issue.source_message_id ?? "",
    issue.forwarded_from ?? "",
    message.discussion_id ?? "",
  ].join("\0");
}

export function groupImageMessages(
  messages: readonly Message[],
  byId: ReadonlyMap<string, Message>,
): ImageMessageGrouping {
  const groups: ImageMessageGroup[] = [];
  const groupedIds = new Set<string>();
  let current: ImageMessageGroup | undefined;

  function flush() {
    if (current && current.messages.length > 1) {
      groups.push(current);
      for (const message of current.messages) groupedIds.add(message.id);
    }
    current = undefined;
  }

  for (const message of messages) {
    if (isImageOnlyDelivery(message)) {
      const key = imageMessageSource(message);
      if (!current || current.key !== key) {
        flush();
        current = { key, messages: [], images: [], references: [] };
      }
      current.messages.push(message);
      current.images.push(
        ...imageFiles(message).map((file) => ({
          file,
          messageId: message.id,
        })),
      );
      current.references.push({
        source: message.reply_to ? byId.get(message.reply_to) : undefined,
        showReference: Boolean(message.reply_to),
      });
    } else {
      flush();
    }
  }
  flush();
  return { groups, groupedIds };
}
