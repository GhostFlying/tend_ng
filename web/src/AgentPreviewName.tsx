import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type {
  FocusEvent,
  KeyboardEvent as ReactKeyboardEvent,
  PointerEvent,
} from "react";
import { createPortal } from "react-dom";
import { runtimeName } from "./api";
import type { AgentNamePreview, AgentPreviewConfig } from "./api";
import "./agent-name-preview.css";

function configFacts(config: AgentPreviewConfig, historical: boolean) {
  const missing = historical ? "未记录" : "未指定";
  return [
    ["Category", config.category || missing],
    ["CLI / harness", runtimeName(config)],
    ["模型", config.model || missing],
    ["Thinking effort", config.reasoning_effort || missing],
  ];
}

type Preview =
  AgentNamePreview | { kind: "router_turn"; source: AgentPreviewConfig };

function previewFacts(preview: Preview) {
  if (preview.kind === "router_turn")
    return {
      location: [["运行位置", "Server 本机"]],
      sections: [["本轮配置", configFacts(preview.source, true)]] as const,
      note: "",
    };
  if (preview.kind === "router") {
    return {
      location: [["运行位置", "Server 本机"]],
      sections: [["现行定义", configFacts(preview.current, false)]] as const,
      note: "历史派发配置未记录",
    };
  }
  const { source, current } = preview;
  const location = [
    ["主机", preview.host_id],
    ["Runner", preview.runner_id],
  ];
  const historical = configFacts(source, true);
  if (!current) {
    return {
      location,
      sections: [["当时分配的配置", historical]] as const,
      note: "无可确认的现行定义",
    };
  }
  if (
    source.category === current.category &&
    source.app_server === current.app_server &&
    source.model === current.model &&
    source.reasoning_effort === current.reasoning_effort
  ) {
    return {
      location,
      sections: [["当时分配的配置", historical]] as const,
      note: "所示字段与现行定义一致",
    };
  }
  return {
    location,
    sections: [
      ["当时分配的配置", historical],
      ["现行定义", configFacts(current, false)],
    ] as const,
    note: "",
  };
}

function Facts({ rows }: { rows: string[][] }) {
  return (
    <dl>
      {rows.map(([label, value]) => (
        <div key={label}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

let dismissActivePreview: (() => void) | undefined;

export function AgentPreviewName({
  name,
  href,
  preview,
}: {
  name: string;
  href?: string;
  preview: Preview;
}) {
  const descriptionId = useId();
  const [anchor, setAnchor] = useState<HTMLElement>();
  const card = useRef<HTMLDivElement>(null);
  const pointerInside = useRef(false);
  const keyboardFocused = useRef(false);
  const closeTimer = useRef<number>(undefined);
  const hide = useCallback(() => {
    if (dismissActivePreview === hide) dismissActivePreview = undefined;
    window.clearTimeout(closeTimer.current);
    pointerInside.current = false;
    setAnchor(undefined);
  }, []);

  useEffect(
    () => () => {
      if (dismissActivePreview === hide) dismissActivePreview = undefined;
      window.clearTimeout(closeTimer.current);
    },
    [hide],
  );

  useLayoutEffect(() => {
    const popup = card.current;
    if (!anchor || !popup) return;
    const gap = 5;
    const margin = 8;
    function place() {
      if (!popup || !anchor) return;
      const rect = anchor.getBoundingClientRect();
      const { clientWidth: width, clientHeight: height } =
        document.documentElement;
      const { offsetWidth } = popup;
      const below = rect.bottom + gap;
      const aboveSpace = rect.top - gap - margin;
      const belowSpace = height - margin - below;
      const contentHeight =
        popup.scrollHeight + popup.offsetHeight - popup.clientHeight;
      const above = belowSpace < contentHeight && aboveSpace > belowSpace;
      // Even in a short viewport, never cover the original link.
      popup.style.maxHeight = `${Math.max(0, above ? aboveSpace : belowSpace)}px`;
      popup.style.left = `${Math.max(margin, Math.min(rect.left, width - offsetWidth - margin))}px`;
      popup.style.top = `${above ? rect.top - gap - popup.offsetHeight : below}px`;
      popup.toggleAttribute(
        "data-scrollable",
        popup.scrollHeight > popup.clientHeight,
      );
    }
    function dismissOnEscape(event: KeyboardEvent) {
      if (event.key === "Escape") hide();
    }
    place();
    const resize = new ResizeObserver(place);
    resize.observe(popup);
    resize.observe(anchor);
    const visibility = new IntersectionObserver(([entry]) => {
      if (!entry?.isIntersecting) hide();
    });
    visibility.observe(anchor);
    document.addEventListener("keydown", dismissOnEscape, true);
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, { capture: true, passive: true });
    return () => {
      resize.disconnect();
      visibility.disconnect();
      document.removeEventListener("keydown", dismissOnEscape, true);
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [anchor, hide]);

  function show(trigger: HTMLElement) {
    if (dismissActivePreview !== hide) dismissActivePreview?.();
    dismissActivePreview = hide;
    window.clearTimeout(closeTimer.current);
    setAnchor(trigger);
  }

  function closeAfterLeaving() {
    window.clearTimeout(closeTimer.current);
    // Give the pointer time to cross the gap to the preview.
    if (!keyboardFocused.current && !pointerInside.current)
      closeTimer.current = window.setTimeout(hide, 140);
  }

  const props = {
    "aria-describedby": descriptionId,
    onPointerEnter(event: PointerEvent<HTMLElement>) {
      if (event.pointerType !== "mouse") return;
      pointerInside.current = true;
      show(event.currentTarget);
    },
    onPointerLeave(event: PointerEvent<HTMLElement>) {
      if (event.pointerType !== "mouse") return;
      pointerInside.current = false;
      closeAfterLeaving();
    },
    onFocus(event: FocusEvent<HTMLElement>) {
      if (!event.currentTarget.matches(":focus-visible")) return;
      keyboardFocused.current = true;
      show(event.currentTarget);
    },
    onBlur() {
      keyboardFocused.current = false;
      closeAfterLeaving();
    },
    onKeyDown(event: ReactKeyboardEvent<HTMLElement>) {
      const popup = card.current;
      if (
        !popup ||
        popup.scrollHeight <= popup.clientHeight ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey
      )
        return;
      const page = Math.max(32, popup.clientHeight - 24);
      switch (event.key) {
        case "ArrowDown":
          popup.scrollTop += 32;
          break;
        case "ArrowUp":
          popup.scrollTop -= 32;
          break;
        case "PageDown":
          popup.scrollTop += page;
          break;
        case "PageUp":
          popup.scrollTop -= page;
          break;
        case "Home":
          popup.scrollTop = 0;
          break;
        case "End":
          popup.scrollTop = popup.scrollHeight;
          break;
        default:
          return;
      }
      event.preventDefault();
    },
  };
  const { location, sections, note } = previewFacts(preview);
  return (
    <>
      <a
        className={href ? "agent-name-link" : "agent-name-history"}
        href={href}
        tabIndex={href ? undefined : 0}
        {...props}
      >
        {name}
      </a>
      <span id={descriptionId} hidden>
        {[
          ...location.map(([label, value]) => `${label} ${value}`),
          ...sections.flatMap(([label, rows]) => [
            label,
            ...rows.map(([key, value]) => `${key} ${value}`),
          ]),
          note,
        ]
          .filter(Boolean)
          .join("。")}
      </span>
      {anchor &&
        createPortal(
          <div
            ref={card}
            className="agent-name-preview"
            aria-hidden="true"
            onPointerEnter={(event) => {
              if (event.pointerType !== "mouse") return;
              pointerInside.current = true;
              window.clearTimeout(closeTimer.current);
            }}
            onPointerLeave={props.onPointerLeave}
          >
            <div className="agent-name-preview-title">
              <span>{name}</span>
              <span className="agent-name-preview-scroll-hint">方向键滚动</span>
            </div>
            <Facts rows={location} />
            {sections.map(([label, rows]) => (
              <section key={label}>
                <div className="agent-name-preview-section">{label}</div>
                <Facts rows={rows} />
              </section>
            ))}
            {note && <p>{note}</p>}
          </div>,
          document.body,
        )}
    </>
  );
}
