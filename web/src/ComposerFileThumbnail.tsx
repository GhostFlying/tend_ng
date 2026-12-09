import { useEffect, useRef } from "react";
import { readArtifactImage } from "./api";
import { isImageArtifactName } from "./ArtifactImage";
import type { MainChatFile } from "./mainChatRefreshDraft";

export function ComposerFileThumbnail({ file }: { file: MainChatFile }) {
  const image = useRef<HTMLImageElement>(null);
  useEffect(() => {
    const target = image.current;
    if (!target) return;
    const controller = new AbortController();
    let url: string | undefined;
    function show(next: string) {
      if (controller.signal.aborted) URL.revokeObjectURL(next);
      else {
        url = next;
        target!.src = next;
      }
    }
    if (file.file) show(URL.createObjectURL(file.file));
    else if (file.id && file.bytes !== undefined) {
      // Restored retry drafts have an immutable ID instead of the local File.
      void readArtifactImage(
        { id: file.id, bytes: file.bytes, name: file.name, available: true },
        controller.signal,
      ).then(show, () => {});
    }
    return () => {
      controller.abort();
      target.removeAttribute("src");
      if (url) URL.revokeObjectURL(url);
    };
  }, [file]);
  if (!isImageArtifactName(file.name)) return null;
  return <img ref={image} alt="" className="composer-file-thumb" />;
}
