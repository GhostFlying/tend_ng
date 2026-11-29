import { useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { artifactImageMime, download, readArtifactImage } from "./api";
import type { Artifact } from "./api";

type CachedImage = {
  controller: AbortController;
  promise: Promise<string>;
  refs: number;
};

const imageCache = new Map<string, CachedImage>();

function acquireImage(file: Artifact) {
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

function releaseImage(key: string, image: CachedImage) {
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

function DownloadIcon() {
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

function CloseIcon() {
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

function sizeLabel(bytes: number) {
  return bytes < 1024
    ? `${bytes} B`
    : bytes < 1024 * 1024
      ? `${(bytes / 1024).toFixed(1)} KiB`
      : `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

export function ArtifactImage({
  file,
  caption = true,
  inline = false,
}: {
  file: Artifact;
  caption?: boolean;
  inline?: boolean;
}) {
  const frame = useRef<HTMLSpanElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const dialogId = useId();
  const titleId = useId();
  const [open, setOpen] = useState(false);
  const [source, setSource] = useState<string>();
  const [previewError, setPreviewError] = useState("");
  const [downloading, setDownloading] = useState(false);
  const [downloadError, setDownloadError] = useState("");
  const [nearby, setNearby] = useState(false);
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
    if (dialog.current?.open) dialog.current.close();
    else setOpen(false);
  }

  function openViewer() {
    const node = dialog.current;
    if (!node) return;
    setOpen(true);
    if (!node.open) node.showModal();
  }

  function decodeFailed() {
    setOpen(false);
    setSource(undefined);
    setPreviewError("图片无法解码");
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
        onError={decodeFailed}
      />
    </button>
  ) : (
    <span
      className={
        previewError ? "artifact-image-status error" : "artifact-image-status"
      }
      role={previewError ? "alert" : undefined}
    >
      {!file.available
        ? "图片正在同步"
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
      {!inline && caption && (
        <span className="artifact-image-caption">
          <span className="artifact-image-name" title={file.name}>
            {name}
          </span>
          <button
            className="artifact-image-download"
            type="button"
            aria-label={`下载原图 ${name}`}
            disabled={!available || downloading}
            onClick={() => void saveFile()}
          >
            <DownloadIcon />
            <span>{downloading ? "下载中" : "下载"}</span>
          </button>
        </span>
      )}
      {downloadError && (
        <span className="artifact-image-error" role="alert">
          {downloadError}
        </span>
      )}
      {inline && previewError && available && (
        <button
          className="artifact-image-download artifact-image-inline-download"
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
            aria-labelledby={titleId}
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
            <header className="artifact-image-dialog-header">
              <button
                className="artifact-image-dialog-action"
                type="button"
                aria-label="关闭图片预览"
                onClick={close}
              >
                <CloseIcon />
              </button>
              <strong id={titleId} title={name}>
                {name}
              </strong>
              <button
                className="artifact-image-dialog-action"
                type="button"
                aria-label={`下载原图 ${name}`}
                disabled={!available || downloading}
                onClick={() => void saveFile()}
              >
                <DownloadIcon />
              </button>
            </header>
            <div className="artifact-image-dialog-stage">
              {source ? (
                <img
                  src={source}
                  alt={name}
                  decoding="async"
                  onError={decodeFailed}
                />
              ) : (
                <span
                  className={previewError ? "error" : undefined}
                  role={previewError ? "alert" : "status"}
                >
                  {previewError || "图片正在同步"}
                </span>
              )}
            </div>
            <footer className="artifact-image-dialog-footer">
              <span>{sizeLabel(bytes)}</span>
              {downloadError && (
                <span className="error" role="alert">
                  {downloadError}
                </span>
              )}
              <span>1 / 1</span>
            </footer>
          </dialog>,
          document.body,
        );

  return inline ? (
    <span className="artifact-image artifact-image-inline">
      {content}
      {dialogNode}
    </span>
  ) : (
    <figure className="artifact-image">
      {content}
      {dialogNode}
    </figure>
  );
}
