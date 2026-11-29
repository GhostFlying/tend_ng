import { Children, createContext, isValidElement, useContext } from "react";
import type { ReactNode } from "react";
import ReactMarkdown from "react-markdown";
import type { Components } from "react-markdown";
import remarkBreaks from "remark-breaks";
import remarkGfm from "remark-gfm";
import { artifactImageMime } from "./api";
import type { Artifact } from "./api";
import { ArtifactImage } from "./ArtifactImage";

export function markdownLink(value: string) {
  if (/^#[a-z\d_-]+$/i.test(value)) return value;
  if (!/^https?:\/\//i.test(value)) return undefined;
  try {
    const url = new URL(value);
    return url.username || url.password ? undefined : url.href;
  } catch {
    return undefined;
  }
}

export function artifactReferenceId(value: string) {
  const path = /^\/api\/v1\/artifacts\/([A-Za-z0-9_-]{1,128})$/;
  const relative = path.exec(value);
  if (relative) return relative[1];
  if (typeof window === "undefined") return undefined;
  const origin = window.location.origin;
  if (!value.startsWith(`${origin}/api/v1/artifacts/`)) return undefined;
  return path.exec(value.slice(origin.length))?.[1];
}

type ImageResolver = (value?: string) => Artifact | undefined;

const ImageResolverContext = createContext<ImageResolver>(() => undefined);

function MarkdownAnchor({
  href,
  children,
}: {
  href?: string;
  children?: ReactNode;
}) {
  const resolve = useContext(ImageResolverContext);
  const image = resolve(href);
  if (image) return <ArtifactImage file={image} inline />;
  if (containsImage(children, resolve))
    return (
      <span className="artifact-linked-image">
        {children}
        {href && (
          <a href={href} rel="noreferrer">
            打开链接
          </a>
        )}
      </span>
    );
  return href ? (
    <a href={href} rel="noreferrer">
      {children}
    </a>
  ) : (
    <span>{children}</span>
  );
}

function MarkdownImage({ src, alt }: { src?: string; alt?: string }) {
  const image = useContext(ImageResolverContext)(src);
  if (image) return <ArtifactImage file={image} inline />;
  return alt ? <span>{alt}</span> : null;
}

function containsImage(children: ReactNode, resolve: ImageResolver): boolean {
  let found = false;
  Children.forEach(children, (child) => {
    if (found || !isValidElement(child)) return;
    if (child.type === MarkdownImage) {
      found = Boolean(resolve((child.props as { src?: string }).src));
      return;
    }
    const nested = (child.props as { children?: ReactNode }).children;
    if (nested) found = containsImage(nested, resolve);
  });
  return found;
}

function MarkdownTable({ children }: { children?: ReactNode }) {
  return (
    <div
      className="markdown-scroll"
      role="region"
      aria-label="表格"
      tabIndex={0}
    >
      <table>{children}</table>
    </div>
  );
}

function MarkdownPre({ children }: { children?: ReactNode }) {
  return (
    <pre className="markdown-scroll" aria-label="代码块" tabIndex={0}>
      {children}
    </pre>
  );
}

const markdownComponents: Components = {
  a: MarkdownAnchor,
  img: MarkdownImage,
  table: MarkdownTable,
  pre: MarkdownPre,
};

const plainPlugins = [remarkGfm];
const chatPlugins = [remarkGfm, remarkBreaks];

export function Markdown({
  text,
  variant,
  maintenanceLinks = false,
  artifacts,
}: {
  text: string;
  variant?: "chat";
  maintenanceLinks?: boolean;
  artifacts?: readonly Artifact[];
}) {
  const chat = variant === "chat";
  const images = new Map(
    (artifacts ?? [])
      .filter(
        (artifact) => artifact.available && artifactImageMime(artifact.name),
      )
      .map((artifact) => [artifact.id, artifact]),
  );
  const referencedImage = (value?: string) => {
    if (!value) return undefined;
    const id = artifactReferenceId(value);
    return id ? images.get(id) : undefined;
  };
  return (
    <div className={chat ? "markdown chat-message-body" : "markdown"}>
      <ImageResolverContext.Provider value={referencedImage}>
        <ReactMarkdown
          skipHtml
          remarkPlugins={chat ? chatPlugins : plainPlugins}
          urlTransform={(url, key) => {
            if (key === "src") return referencedImage(url) ? url : undefined;
            if (key !== "href") return undefined;
            if (referencedImage(url)) return url;
            if (
              maintenanceLinks &&
              /^\/(?:feishu-suggestions#scan-status|maintenance-suggestions\?id=[\w-]+|(?:issues\/[1-9]\d*)?(?:#message-[\w-]+)|issues\/[1-9]\d*)$/.test(
                url,
              )
            )
              return url;
            return markdownLink(url);
          }}
          components={markdownComponents}
        >
          {text}
        </ReactMarkdown>
      </ImageResolverContext.Provider>
    </div>
  );
}
