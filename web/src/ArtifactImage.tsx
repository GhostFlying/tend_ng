import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  artifactImageMime,
  artifactUnavailableText,
  download,
  readArtifactImage,
} from "./api";
import type { Artifact } from "./api";

export type CachedImage = {
  controller: AbortController;
  promise: Promise<string>;
  refs: number;
};

type ImageSize = {
  width: number;
  height: number;
};

type Viewport = {
  width: number;
  height: number;
};

const MOBILE_BREAKPOINT = 760;
const MAX_ZOOM = 4;

const imageCache = new Map<string, CachedImage>();

export function acquireImage(file: Artifact) {
  const key = `${file.id}\0${file.name}\0${file.bytes}`;
  const existing = imageCache.get(key);
  if (existing) {
    existing.refs += 1;
    return { key, image: existing };
  }
  const controller = new AbortController();
  const image: CachedImage = {
    controller,
    promise: readArtifactImage(file, controller.signal),
    refs: 1,
  };
  imageCache.set(key, image);
  return { key, image };
}

export function releaseImage(key: string, image: CachedImage) {
  image.refs -= 1;
  if (image.refs > 0) return;
  imageCache.delete(key);
  image.controller.abort();
  void image.promise.then(
    (url) => URL.revokeObjectURL(url),
    () => undefined,
  );
}

export function isImageArtifactName(name: string) {
  return artifactImageMime(name) !== undefined;
}

export function DownloadIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M10 3.5v9m-3.5-3L10 13l3.5-3.5M4 15.5h12" />
    </svg>
  );
}

export function CloseIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
    >
      <path d="m5 5 10 10M15 5 5 15" />
    </svg>
  );
}

function MagnifierIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
    >
      <circle cx="8.5" cy="8.5" r="4.75" />
      <path d="m12 12 4 4M8.5 6.5v4M6.5 8.5h4" />
    </svg>
  );
}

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
  const maxDialogWidth = viewport.width;
  const maxDialogHeight = viewport.height;
  const horizontalChrome = mobile ? 24 : 48;
  const verticalChrome = mobile ? 112 : 48;
  return Math.min(
    1,
    Math.max(0.05, (maxDialogWidth - horizontalChrome) / image.width),
    Math.max(0.05, (maxDialogHeight - verticalChrome) / image.height),
  );
}

export function ArtifactImage({
  file,
  inline = false,
}: {
  file: Artifact;
  inline?: boolean;
}) {
  const frame = useRef<HTMLSpanElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const dialogId = useId();
  const [open, setOpen] = useState(false);
  const [source, setSource] = useState<string>();
  const [previewError, setPreviewError] = useState("");
  const [downloading, setDownloading] = useState(false);
  const [downloadError, setDownloadError] = useState("");
  const [nearby, setNearby] = useState(false);
  const [imageSize, setImageSize] = useState<ImageSize>();
  const [viewport, setViewport] = useState(currentViewport);
  const [manualScale, setManualScale] = useState<number>();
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

  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    if (open && !node.open) {
      node.showModal();
    } else if (!open && node.open) {
      node.close();
    }
  }, [open]);

  useEffect(() => {
    function resize() {
      setViewport(currentViewport());
    }
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);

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

  function close() {
    setDownloadError("");
    if (dialog.current?.open) dialog.current.close();
    else setOpen(false);
  }

  function openViewer() {
    const node = dialog.current;
    if (!node) return;
    setManualScale(undefined);
    setOpen(true);
    if (!node.open) node.showModal();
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
    setOpen(false);
    setSource(undefined);
    setPreviewError("图片无法解码");
  }

  const fitScale = imageSize ? fitScaleFor(imageSize, viewport) : 1;
  const scale = manualScale ?? fitScale;
  const atMinimum = scale <= fitScale + 0.001;
  const atMaximum = scale >= MAX_ZOOM - 0.001;

  function zoomBy(factor: number) {
    const next = Math.min(
      MAX_ZOOM,
      Math.max(fitScale, (manualScale ?? fitScale) * factor),
    );
    setManualScale(Math.abs(next - fitScale) < 0.001 ? undefined : next);
  }

  const image = source ? (
    <button
      ref={trigger}
      className="artifact-image-trigger"
      type="button"
      aria-label={`放大查看 ${name}`}
      aria-haspopup="dialog"
      aria-controls={dialogId}
      aria-expanded={open}
      onClick={openViewer}
    >
      <img
        src={source}
        alt=""
        loading="lazy"
        decoding="async"
        onLoad={(event) => rememberSize(event.currentTarget)}
        onError={decodeFailed}
      />
      <span className="artifact-image-zoom-cue" aria-hidden="true">
        <MagnifierIcon />
      </span>
    </button>
  ) : (
    <span
      className={
        previewError ? "artifact-image-status error" : "artifact-image-status"
      }
      role={previewError ? "alert" : undefined}
    >
      {!file.available || previewError === artifactUnavailableText
        ? artifactUnavailableText
        : previewError
          ? `${previewError}，可下载原图`
          : "正在加载图片…"}
    </span>
  );

  const content = (
    <>
      <span ref={frame} className="artifact-image-frame">
        {image}
      </span>
      {downloadError && (
        <span className="artifact-image-error" role="alert">
          {downloadError}
        </span>
      )}
      {previewError && available && (
        <button
          className="artifact-image-download artifact-image-error-download"
          type="button"
          aria-label={`下载原图 ${name}`}
          disabled={downloading}
          onClick={() => void saveFile()}
        >
          <DownloadIcon />
          <span>{downloading ? "下载中" : "下载原图"}</span>
        </button>
      )}
    </>
  );

  const dialogNode =
    typeof document === "undefined"
      ? null
      : createPortal(
          <dialog
            ref={dialog}
            id={dialogId}
            className="artifact-image-dialog"
            aria-label={name}
            onCancel={(event) => {
              event.preventDefault();
              close();
            }}
            onClose={() => {
              setOpen(false);
              requestAnimationFrame(() =>
                trigger.current?.focus({ preventScroll: true }),
              );
            }}
            onClick={(event) => {
              if (event.target === event.currentTarget) close();
            }}
          >
            <div
              className="artifact-image-dialog-stage"
              onClick={(event) => {
                if (event.target === event.currentTarget) close();
              }}
            >
              {source ? (
                <img
                  src={source}
                  alt={name}
                  decoding="async"
                  style={
                    imageSize
                      ? { width: `${imageSize.width * scale}px` }
                      : undefined
                  }
                  onLoad={(event) => rememberSize(event.currentTarget)}
                  onError={decodeFailed}
                />
              ) : (
                <span
                  className={previewError ? "error" : undefined}
                  role={previewError ? "alert" : "status"}
                >
                  {!available
                    ? artifactUnavailableText
                    : previewError || "正在加载图片…"}
                </span>
              )}
            </div>
            <div className="artifact-image-viewer-actions">
              <button
                className="artifact-image-dialog-action"
                type="button"
                aria-label={`下载原图 ${name}`}
                title="下载原图"
                disabled={!available || downloading}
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
            <div
              className="artifact-image-zoom artifact-image-viewer-zoom"
              role="group"
              aria-label="图片缩放"
            >
              <button
                type="button"
                aria-label="缩小图片"
                title="缩小"
                disabled={atMinimum}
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
                disabled={atMaximum}
                onClick={() => zoomBy(1.5)}
              >
                +
              </button>
              <button
                className="artifact-image-fit"
                type="button"
                aria-label="适合视口"
                aria-pressed={manualScale === undefined}
                onClick={() => setManualScale(undefined)}
              >
                适合
              </button>
            </div>
          </dialog>,
          document.body,
        );

  return inline ? (
    <span
      className="artifact-image artifact-image-inline"
      data-artifact-id={id}
    >
      {content}
      {dialogNode}
    </span>
  ) : (
    <figure className="artifact-image" data-artifact-id={id}>
      {content}
      {dialogNode}
    </figure>
  );
}
