import { useEffect, useId, useRef, useState } from "react";
import type { PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { artifactUnavailableText, download } from "./api";
import type { Artifact } from "./api";
import {
  acquireImage,
  CloseIcon,
  DownloadIcon,
  releaseImage,
} from "./ArtifactImage";

export type ArtifactGalleryItem = {
  file: Artifact;
  messageId?: string;
};

type ImageSize = {
  width: number;
  height: number;
};

type Viewport = {
  width: number;
  height: number;
};

type Swipe = {
  x: number;
  y: number;
  pointerId: number;
};

const MOBILE_BREAKPOINT = 760;
const MAX_ZOOM = 4;

function currentViewport(): Viewport {
  return typeof window === "undefined"
    ? { width: 0, height: 0 }
    : { width: window.innerWidth, height: window.innerHeight };
}

function fitScaleFor(image: ImageSize, viewport: Viewport) {
  if (
    image.width <= 0 ||
    image.height <= 0 ||
    viewport.width <= 0 ||
    viewport.height <= 0
  ) {
    return 1;
  }
  const mobile = viewport.width <= MOBILE_BREAKPOINT;
  const horizontalChrome = mobile ? 24 : 48;
  const verticalChrome = mobile ? 112 : 48;
  return Math.min(
    1,
    Math.max(0.05, (viewport.width - horizontalChrome) / image.width),
    Math.max(0.05, (viewport.height - verticalChrome) / image.height),
  );
}

function Thumbnail({
  index,
  item,
  anchorId,
  dialogId,
  opened,
  setTrigger,
  onOpen,
}: {
  index: number;
  item: ArtifactGalleryItem;
  anchorId?: string;
  dialogId: string;
  opened: boolean;
  setTrigger: (index: number, node: HTMLButtonElement | null) => void;
  onOpen: (index: number) => void;
}) {
  const frame = useRef<HTMLSpanElement>(null);
  const [nearby, setNearby] = useState(false);
  const [source, setSource] = useState<string>();
  const [previewError, setPreviewError] = useState("");
  const [downloading, setDownloading] = useState(false);
  const [downloadError, setDownloadError] = useState("");
  const { file, messageId } = item;
  const { id, name, bytes, available } = file;

  useEffect(() => {
    const node = frame.current;
    if (!available || !node) {
      setNearby(false);
      return;
    }
    if (typeof IntersectionObserver === "undefined") {
      setNearby(true);
      return;
    }
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (!entry?.isIntersecting) return;
        setNearby(true);
        observer.disconnect();
      },
      { rootMargin: "240px 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [available]);

  useEffect(() => {
    if (!available || !nearby) {
      setSource(undefined);
      setPreviewError("");
      return;
    }
    let active = true;
    const cached = acquireImage({ id, name, bytes, available });
    setSource(undefined);
    setPreviewError("");
    void cached.image.promise.then(
      (url) => {
        if (active) setSource(url);
      },
      (error: unknown) => {
        if (active)
          setPreviewError(
            error instanceof Error ? error.message : "暂时无法预览图片",
          );
      },
    );
    return () => {
      active = false;
      releaseImage(cached.key, cached.image);
    };
  }, [available, bytes, id, name, nearby]);

  async function saveFile() {
    setDownloadError("");
    setDownloading(true);
    try {
      await download(file);
    } catch (error) {
      setDownloadError(
        error instanceof Error ? error.message : "暂时无法下载原图",
      );
    } finally {
      setDownloading(false);
    }
  }

  const state = source
    ? "loaded"
    : previewError
      ? "error"
      : available
        ? "loading"
        : "unavailable";

  return (
    <span
      ref={frame}
      id={anchorId}
      className="artifact-gallery-item"
      data-artifact-id={id}
      data-message-id={messageId}
      data-state={state}
      aria-busy={state === "loading"}
    >
      {source ? (
        <button
          ref={(node) => setTrigger(index, node)}
          className="artifact-gallery-trigger"
          type="button"
          aria-label={`查看第 ${index + 1} 张图片 ${name}`}
          aria-haspopup="dialog"
          aria-controls={dialogId}
          aria-expanded={opened}
          onClick={() => onOpen(index)}
        >
          <img src={source} alt="" loading="lazy" decoding="async" />
          <span className="artifact-image-zoom-cue" aria-hidden="true">
            <svg
              viewBox="0 0 20 20"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.7"
              strokeLinecap="round"
            >
              <circle cx="8.5" cy="8.5" r="4.75" />
              <path d="m12 12 4 4M8.5 6.5v4M6.5 8.5h4" />
            </svg>
          </span>
        </button>
      ) : (
        <span className="artifact-gallery-placeholder" aria-hidden="true" />
      )}
      {!source && state !== "loading" && (
        <span
          className={
            previewError
              ? "artifact-gallery-status error"
              : "artifact-gallery-status"
          }
          role={previewError ? "alert" : "status"}
        >
          {state === "unavailable" || previewError === artifactUnavailableText
            ? artifactUnavailableText
            : "无法预览"}
        </span>
      )}
      {previewError && available && (
        <button
          className="artifact-gallery-download"
          type="button"
          aria-label={`下载原图 ${name}`}
          disabled={downloading}
          onClick={() => void saveFile()}
        >
          <DownloadIcon />
        </button>
      )}
      {downloadError && (
        <span className="artifact-gallery-download-error" role="alert">
          {downloadError}
        </span>
      )}
    </span>
  );
}

function GalleryViewer({
  id,
  files,
  index,
  onIndexChange,
  onClose,
}: {
  id: string;
  files: readonly Artifact[];
  index: number | null;
  onIndexChange: (index: number) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const swipe = useRef<Swipe | null>(null);
  const suppressClick = useRef(false);
  const backdropClick = useRef(false);
  const open = index !== null;
  const file = index === null ? undefined : files[index];
  const currentFile = useRef(file);
  currentFile.current = file;
  const [source, setSource] = useState<string>();
  const [previewError, setPreviewError] = useState("");
  const [imageSize, setImageSize] = useState<ImageSize>();
  const [viewport, setViewport] = useState(currentViewport);
  const [manualScale, setManualScale] = useState<number>();
  const [downloading, setDownloading] = useState(false);
  const [downloadError, setDownloadError] = useState("");

  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    if (open && !node.open) node.showModal();
    else if (!open && node.open) node.close();
  }, [open]);

  useEffect(() => {
    function resize() {
      setViewport(currentViewport());
    }
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);

  useEffect(() => {
    const selected = currentFile.current;
    if (!selected?.available) {
      setSource(undefined);
      setPreviewError("");
      return;
    }
    let active = true;
    const cached = acquireImage(selected);
    setSource(undefined);
    setPreviewError("");
    void cached.image.promise.then(
      (url) => {
        if (active) setSource(url);
      },
      (error: unknown) => {
        if (active)
          setPreviewError(
            error instanceof Error ? error.message : "暂时无法预览图片",
          );
      },
    );
    return () => {
      active = false;
      releaseImage(cached.key, cached.image);
    };
  }, [file?.available, file?.bytes, file?.id, file?.name]);

  useEffect(() => {
    setImageSize(undefined);
    setManualScale(undefined);
    setDownloadError("");
  }, [file?.id]);

  useEffect(() => {
    if (!open) return;
    function navigate(event: KeyboardEvent) {
      if (event.key === "ArrowLeft" && index !== null && index > 0) {
        event.preventDefault();
        onIndexChange(index - 1);
      } else if (
        event.key === "ArrowRight" &&
        index !== null &&
        index + 1 < files.length
      ) {
        event.preventDefault();
        onIndexChange(index + 1);
      }
    }
    window.addEventListener("keydown", navigate);
    return () => window.removeEventListener("keydown", navigate);
  }, [files.length, index, onIndexChange, open]);

  if (typeof document === "undefined") return null;

  async function saveFile() {
    if (!file) return;
    setDownloadError("");
    setDownloading(true);
    try {
      await download(file);
    } catch (error) {
      setDownloadError(
        error instanceof Error ? error.message : "暂时无法下载原图",
      );
    } finally {
      setDownloading(false);
    }
  }

  function close() {
    const node = dialog.current;
    if (node?.open) node.close();
    else onClose();
  }

  function navigateTo(next: number) {
    if (next < 0 || next >= files.length) return;
    setManualScale(undefined);
    onIndexChange(next);
  }

  function rememberSize(image: HTMLImageElement) {
    if (image.naturalWidth <= 0 || image.naturalHeight <= 0) return;
    setImageSize((previous) =>
      previous?.width === image.naturalWidth &&
      previous.height === image.naturalHeight
        ? previous
        : { width: image.naturalWidth, height: image.naturalHeight },
    );
  }

  function decodeFailed() {
    setSource(undefined);
    setPreviewError("图片无法解码");
  }

  function pointerDown(event: ReactPointerEvent<HTMLDivElement>) {
    if (manualScale !== undefined) return;
    if (event.pointerType === "mouse" && event.button !== 0) return;
    backdropClick.current = event.target === event.currentTarget;
    swipe.current = {
      x: event.clientX,
      y: event.clientY,
      pointerId: event.pointerId,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  }

  function pointerUp(event: ReactPointerEvent<HTMLDivElement>) {
    const start = swipe.current;
    swipe.current = null;
    if (!start || start.pointerId !== event.pointerId || index === null) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    if (Math.abs(dx) < 44 || Math.abs(dx) <= Math.abs(dy) * 1.2) return;
    suppressClick.current = true;
    backdropClick.current = false;
    window.setTimeout(() => {
      suppressClick.current = false;
    }, 400);
    navigateTo(index + (dx < 0 ? 1 : -1));
  }

  const fitScale = imageSize ? fitScaleFor(imageSize, viewport) : 1;
  const scale = manualScale ?? fitScale;
  const atMinimum = scale <= fitScale + 0.001;
  const atMaximum = scale >= MAX_ZOOM - 0.001;
  const currentNumber = index === null ? 0 : index + 1;
  const total = files.length;
  const showNavigation = total > 1;

  function zoomBy(factor: number) {
    const next = Math.min(
      MAX_ZOOM,
      Math.max(fitScale, (manualScale ?? fitScale) * factor),
    );
    setManualScale(Math.abs(next - fitScale) < 0.001 ? undefined : next);
  }

  return createPortal(
    <dialog
      ref={dialog}
      id={id}
      className="artifact-image-dialog"
      aria-label={
        file
          ? `${file.name}，第 ${currentNumber} 张，共 ${total} 张`
          : "图片预览"
      }
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
      onClose={onClose}
      onClick={(event) => {
        if (event.target === event.currentTarget) close();
      }}
    >
      <div
        className="artifact-image-dialog-stage"
        style={{ touchAction: manualScale === undefined ? "pan-y" : "auto" }}
        onPointerDown={pointerDown}
        onPointerUp={pointerUp}
        onPointerCancel={() => {
          swipe.current = null;
        }}
        onDragStart={(event) => event.preventDefault()}
        onClick={(event) => {
          if (suppressClick.current) {
            suppressClick.current = false;
            return;
          }
          if (backdropClick.current && event.target === event.currentTarget)
            close();
          backdropClick.current = false;
        }}
      >
        {source ? (
          <img
            src={source}
            alt={file?.name ?? ""}
            draggable={false}
            decoding="async"
            style={
              imageSize ? { width: `${imageSize.width * scale}px` } : undefined
            }
            onLoad={(event) => rememberSize(event.currentTarget)}
            onError={decodeFailed}
          />
        ) : (
          <span
            className={previewError ? "error" : undefined}
            role={previewError ? "alert" : "status"}
          >
            {!file?.available
              ? artifactUnavailableText
              : previewError || "正在加载图片…"}
          </span>
        )}
      </div>
      {showNavigation && (
        <>
          <button
            className="artifact-image-dialog-action artifact-image-nav artifact-image-nav-prev"
            type="button"
            aria-label="上一张图片"
            title="上一张"
            disabled={index === null || index <= 0}
            onClick={() => navigateTo((index ?? 0) - 1)}
          >
            ‹
          </button>
          <button
            className="artifact-image-dialog-action artifact-image-nav artifact-image-nav-next"
            type="button"
            aria-label="下一张图片"
            title="下一张"
            disabled={index === null || index + 1 >= total}
            onClick={() => navigateTo((index ?? 0) + 1)}
          >
            ›
          </button>
        </>
      )}
      <div className="artifact-image-viewer-actions">
        <button
          className="artifact-image-dialog-action"
          type="button"
          aria-label={file ? `下载原图 ${file.name}` : "下载原图"}
          title="下载原图"
          disabled={!file?.available || downloading}
          onClick={() => void saveFile()}
        >
          <DownloadIcon />
        </button>
        <button
          className="artifact-image-dialog-action"
          type="button"
          aria-label="关闭图片预览"
          title="关闭"
          onClick={close}
        >
          <CloseIcon />
        </button>
      </div>
      {downloadError && (
        <span className="artifact-image-viewer-error" role="alert">
          {downloadError}
        </span>
      )}
      <div className="artifact-image-viewer-zoom">
        {showNavigation && (
          <span className="artifact-image-counter" aria-live="polite">
            {currentNumber} / {total}
          </span>
        )}
        <div className="artifact-image-zoom" role="group" aria-label="图片缩放">
          <button
            type="button"
            aria-label="缩小图片"
            title="缩小"
            disabled={!imageSize || atMinimum}
            onClick={() => zoomBy(1 / 1.5)}
          >
            −
          </button>
          <div className="artifact-image-zoom-value" aria-live="polite">
            {Math.round(scale * 100)}%
          </div>
          <button
            type="button"
            aria-label="放大图片"
            title="放大"
            disabled={!imageSize || atMaximum}
            onClick={() => zoomBy(1.5)}
          >
            +
          </button>
          <button
            className="artifact-image-fit"
            type="button"
            aria-label="适合视口"
            aria-pressed={manualScale === undefined}
            disabled={!imageSize}
            onClick={() => setManualScale(undefined)}
          >
            适合
          </button>
        </div>
      </div>
    </dialog>,
    document.body,
  );
}

export function ArtifactGallery({
  items,
  anchors = true,
  label = "图片附件",
}: {
  items: readonly ArtifactGalleryItem[];
  anchors?: boolean;
  label?: string;
}) {
  const dialogId = useId();
  const triggers = useRef<(HTMLButtonElement | null)[]>([]);
  const opener = useRef<number | null>(null);
  const [activeIndex, setActiveIndex] = useState<number | null>(null);
  const anchored = new Set<string>();
  const anchorIds = items.map((item) => {
    if (!anchors || !item.messageId || anchored.has(item.messageId))
      return undefined;
    anchored.add(item.messageId);
    return `message-${item.messageId}`;
  });

  function setTrigger(index: number, node: HTMLButtonElement | null) {
    triggers.current[index] = node;
  }

  function open(index: number) {
    opener.current = index;
    setActiveIndex(index);
  }

  function close() {
    const target = opener.current ?? activeIndex;
    setActiveIndex(null);
    requestAnimationFrame(() => {
      if (target !== null)
        triggers.current[target]?.focus({ preventScroll: true });
    });
  }

  if (!items.length) return null;

  return (
    <div
      className="artifact-gallery"
      role="group"
      aria-label={`${label}，共 ${items.length} 张`}
    >
      <div className="artifact-gallery-strip">
        {items.map((item, index) => (
          <Thumbnail
            key={`${item.messageId ?? "image"}-${item.file.id}`}
            index={index}
            item={item}
            anchorId={anchorIds[index]}
            dialogId={dialogId}
            opened={activeIndex === index}
            setTrigger={setTrigger}
            onOpen={open}
          />
        ))}
      </div>
      <GalleryViewer
        id={dialogId}
        files={items.map(({ file }) => file)}
        index={activeIndex}
        onIndexChange={setActiveIndex}
        onClose={close}
      />
    </div>
  );
}
