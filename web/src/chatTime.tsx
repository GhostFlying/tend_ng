import {
  createContext,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";

const weekdays = ["日", "一", "二", "三", "四", "五", "六"];

type ChatTimeState = {
  enabled: boolean;
  active: string | null;
  focused: string | null;
  hovered: string | null;
  now: number;
};

const ChatTimeContext = createContext<ChatTimeState>({
  enabled: false,
  active: null,
  focused: null,
  hovered: null,
  now: 0,
});

function pad(value: number) {
  return String(value).padStart(2, "0");
}

function localDay(date: Date) {
  return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
}

export function businessTimeLabel(
  seconds: number | null | undefined,
  now = Date.now(),
) {
  if (seconds == null || !Number.isFinite(seconds)) return null;
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return null;
  const current = new Date(now);
  if (Number.isNaN(current.getTime())) return null;
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(
    date.getSeconds(),
  )}`;
  const days = Math.round((localDay(current) - localDay(date)) / 86_400_000);
  if (days === 0) return time;
  if (days === 1) return `昨天 ${time}`;
  if (days > 1 && days <= 7) return `周${weekdays[date.getDay()]} ${time}`;
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(
    date.getDate(),
  )} ${time}`;
}

function interactive(target: Element) {
  return Boolean(
    target.closest(
      "a,button,summary,input,textarea,select,label,[role='button'],[contenteditable='true']",
    ),
  );
}

function textSelected() {
  const selection = window.getSelection();
  return Boolean(selection && !selection.isCollapsed);
}

export function ChatTimeScope({
  enabled,
  children,
}: {
  enabled: boolean;
  children: ReactNode;
}) {
  const [active, setActive] = useState<string | null>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const [hovered, setHovered] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!enabled) return;
    let timer = 0;
    function schedule() {
      window.clearTimeout(timer);
      const current = new Date(Date.now());
      const next = new Date(current);
      next.setDate(next.getDate() + 1);
      next.setHours(0, 0, 0, 50);
      timer = window.setTimeout(
        () => {
          setNow(Date.now());
          schedule();
        },
        Math.max(1_000, next.getTime() - current.getTime()),
      );
    }
    function refresh() {
      setNow(Date.now());
      schedule();
    }
    function visibility() {
      if (document.visibilityState === "visible") refresh();
    }
    refresh();
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [enabled]);

  useEffect(() => {
    if (!enabled) {
      setActive(null);
      setFocused(null);
      setHovered(null);
      return;
    }
    const keyboard = { current: false };
    let press:
      | {
          id: number;
          x: number;
          y: number;
          pointerType: string;
          moved: boolean;
        }
      | undefined;
    function down(event: PointerEvent) {
      keyboard.current = false;
      setFocused(null);
      press = {
        id: event.pointerId,
        x: event.clientX,
        y: event.clientY,
        pointerType: event.pointerType,
        moved: false,
      };
    }
    function move(event: PointerEvent) {
      if (!press || event.pointerId !== press.id) return;
      if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > 8) {
        press.moved = true;
      }
    }
    function up(event: PointerEvent) {
      const current = press;
      press = undefined;
      if (
        !current ||
        event.pointerId !== current.id ||
        current.pointerType === "mouse" ||
        current.moved ||
        textSelected()
      ) {
        return;
      }
      const target = event.target instanceof Element ? event.target : null;
      if (target && interactive(target)) {
        setActive(null);
        return;
      }
      const row = target?.closest<HTMLElement>("[data-time-row]");
      const id = row?.dataset.timeRow ?? null;
      setActive((value) => (id !== null && value === id ? null : id));
    }
    function cancel(event: PointerEvent) {
      if (press?.id === event.pointerId) press = undefined;
    }
    function keydown(event: KeyboardEvent) {
      if (event.key === "Tab") keyboard.current = true;
    }
    function focusin(event: FocusEvent) {
      if (!keyboard.current) return;
      const target = event.target instanceof Element ? event.target : null;
      const row = target?.closest<HTMLElement>("[data-time-row]");
      setFocused(row?.dataset.timeRow ?? null);
    }
    function focusout(event: FocusEvent) {
      const target = event.target instanceof Element ? event.target : null;
      const row = target?.closest<HTMLElement>("[data-time-row]");
      const next =
        event.relatedTarget instanceof Node ? event.relatedTarget : null;
      if (row && (!next || !row.contains(next))) {
        setFocused((value) => (value === row.dataset.timeRow ? null : value));
      }
    }
    function pointerover(event: PointerEvent) {
      if (
        event.pointerType !== "mouse" ||
        !window.matchMedia("(hover: hover) and (pointer: fine)").matches
      )
        return;
      const target = event.target instanceof Element ? event.target : null;
      const row = target?.closest<HTMLElement>("[data-time-row]");
      setHovered(row?.dataset.timeRow ?? null);
    }
    function pointerout(event: PointerEvent) {
      if (
        event.pointerType !== "mouse" ||
        !window.matchMedia("(hover: hover) and (pointer: fine)").matches
      )
        return;
      const target = event.target instanceof Element ? event.target : null;
      const row = target?.closest<HTMLElement>("[data-time-row]");
      const next =
        event.relatedTarget instanceof Element
          ? event.relatedTarget.closest<HTMLElement>("[data-time-row]")
          : null;
      if (row && next === row) return;
      setHovered(next?.dataset.timeRow ?? null);
    }
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("pointermove", move, true);
    document.addEventListener("pointerup", up, true);
    document.addEventListener("pointercancel", cancel, true);
    document.addEventListener("keydown", keydown, true);
    document.addEventListener("focusin", focusin, true);
    document.addEventListener("focusout", focusout, true);
    document.addEventListener("pointerover", pointerover, true);
    document.addEventListener("pointerout", pointerout, true);
    return () => {
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("pointermove", move, true);
      document.removeEventListener("pointerup", up, true);
      document.removeEventListener("pointercancel", cancel, true);
      document.removeEventListener("keydown", keydown, true);
      document.removeEventListener("focusin", focusin, true);
      document.removeEventListener("focusout", focusout, true);
      document.removeEventListener("pointerover", pointerover, true);
      document.removeEventListener("pointerout", pointerout, true);
    };
  }, [enabled]);

  return (
    <ChatTimeContext
      value={{
        enabled,
        active,
        focused,
        hovered,
        now,
      }}
    >
      {children}
    </ChatTimeContext>
  );
}

export function useTimeRow(rowId: string | undefined) {
  const { enabled, active } = useContext(ChatTimeContext);
  if (!enabled || !rowId) return {};
  return {
    "data-time-row": rowId,
    "data-time-visible": active === rowId ? "" : undefined,
  };
}

export function ChatLineTime({
  timestamp,
  row,
}: {
  timestamp: number | null | undefined;
  row?: string;
}) {
  const { enabled, active, focused, hovered, now } =
    useContext(ChatTimeContext);
  const ref = useRef<HTMLTimeElement>(null);
  const [mode, setMode] = useState<"hidden" | "flow" | "lifted">("hidden");
  const visible = row !== undefined && mode !== "hidden";
  const ownReveal =
    row !== undefined && (active === row || focused === row || hovered === row);
  const label =
    enabled && timestamp != null ? businessTimeLabel(timestamp, now) : null;
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    const slot = element.parentElement;
    if (!(slot instanceof HTMLElement)) return;
    const reset = () => {
      element.style.position = "";
      element.style.left = "";
      element.style.top = "";
      element.style.width = "";
      element.style.whiteSpace = "";
      element.style.lineHeight = "";
      element.style.fontSize = "";
      element.style.overflowWrap = "";
      element.style.zIndex = "";
    };
    if (!label) {
      reset();
      setMode("hidden");
      return;
    }
    if (!ownReveal) {
      reset();
      setMode("hidden");
      return;
    }
    const timeline = element.closest<HTMLElement>("main.timeline");
    const message = element.closest<HTMLElement>("[data-time-row]");
    if (!timeline || !message) return;
    const timeElement = element;
    const slotElement = slot;
    const timelineElement = timeline;
    const messageElement = message;
    function rowNeedsLift(rowId: string | null) {
      if (rowId === null) return false;
      const targetRow = Array.from(
        timelineElement.querySelectorAll<HTMLElement>("[data-time-row]"),
      ).find((candidate) => candidate.dataset.timeRow === rowId);
      const targetSlot =
        targetRow?.querySelector<HTMLElement>(".chat-time-slot");
      if (!targetRow || !targetSlot) return false;
      const view = timelineElement.getBoundingClientRect();
      const row = targetRow.getBoundingClientRect();
      if (row.top >= view.bottom || row.bottom <= view.top) return false;
      const time = targetSlot.getBoundingClientRect();
      return time.top < view.top || time.bottom > view.bottom;
    }
    function placeInHeader(width: number) {
      const header =
        timelineElement.parentElement?.querySelector(":scope > .header");
      if (!(header instanceof HTMLElement)) return false;
      const headerBox = header.getBoundingClientRect();
      const left = headerBox.left + 12;
      const right = headerBox.right - 12;
      if (right - left < 64) return false;
      const occupied = Array.from(
        header.querySelectorAll(
          ":scope > h1, :scope > .issue-crumb, :scope > .header-actions, :scope > .session-notice",
        ),
      )
        .filter((node) => node.getClientRects().length > 0)
        .map((node) => {
          if (node.matches(".issue-crumb, h1")) {
            const range = document.createRange();
            range.selectNodeContents(node);
            return range.getBoundingClientRect();
          }
          return node.getBoundingClientRect();
        })
        .map((box) => [Math.max(left, box.left), Math.min(right, box.right)])
        .filter(([start, end]) => start < end)
        .sort((a, b) => a[0] - b[0]);
      const gaps: [number, number][] = [];
      let cursor = left;
      for (const [start, end] of occupied) {
        if (start > cursor) gaps.push([cursor, start]);
        cursor = Math.max(cursor, end);
      }
      if (right > cursor) gaps.push([cursor, right]);
      gaps.sort((a, b) => b[1] - b[0] - (a[1] - a[0]));
      for (const [start, end] of gaps) {
        const gapWidth = end - start;
        if (gapWidth < 48) continue;
        const fittedWidth = Math.min(width, gapWidth);
        const wrap = gapWidth < width;
        let fallback: { fontSize: number; height: number } | undefined;
        for (const fontSize of [12, 10, 9]) {
          timeElement.style.position = "fixed";
          timeElement.style.zIndex = "20";
          timeElement.style.width = `${fittedWidth}px`;
          timeElement.style.whiteSpace = "nowrap";
          timeElement.style.overflowWrap = "normal";
          timeElement.style.fontSize = `${fontSize}px`;
          timeElement.style.lineHeight = `${fontSize + 4}px`;
          timeElement.style.left = `${end - fittedWidth}px`;
          timeElement.style.top = `${headerBox.top + 4}px`;
          if (
            !wrap &&
            Math.ceil(timeElement.scrollWidth) <=
              Math.ceil(timeElement.clientWidth) + 1
          ) {
            timeElement.style.top = `${
              headerBox.top +
              (headerBox.height - timeElement.getBoundingClientRect().height) /
                2
            }px`;
            return true;
          }
          timeElement.style.whiteSpace = "normal";
          const height = timeElement.getBoundingClientRect().height;
          if (
            fontSize >= 10 &&
            height <= 32 &&
            height <= headerBox.height - 8 &&
            !fallback
          )
            fallback = { fontSize, height };
        }
        if (fallback) {
          timeElement.style.width = `${fittedWidth}px`;
          timeElement.style.whiteSpace = "normal";
          timeElement.style.overflowWrap = "normal";
          timeElement.style.fontSize = `${fallback.fontSize}px`;
          timeElement.style.lineHeight = `${fallback.fontSize + 4}px`;
          timeElement.style.left = `${end - fittedWidth}px`;
          timeElement.style.top = `${
            headerBox.top + (headerBox.height - fallback.height) / 2
          }px`;
          return true;
        }
      }
      return false;
    }
    function placeInComposer(width: number) {
      const composer = document.querySelector(".dock .composer");
      if (!(composer instanceof HTMLElement)) return false;
      const actions = composer.querySelector(".compose-actions");
      const hint = actions?.querySelector(":scope > span");
      const send = actions?.querySelector("button.send");
      if (
        !(actions instanceof HTMLElement) ||
        !(hint instanceof HTMLElement) ||
        !(send instanceof HTMLElement)
      )
        return false;
      const actionsBox = actions.getBoundingClientRect();
      const hintBox = hint.getBoundingClientRect();
      const sendBox = send.getBoundingClientRect();
      const left = hintBox.right + 8;
      const right = sendBox.left - 8;
      if (right - left < 48) return false;
      const fittedWidth = Math.min(width, right - left);
      const wrap = fittedWidth < width;
      for (const fontSize of [12, 10, 9]) {
        timeElement.style.position = "fixed";
        timeElement.style.zIndex = "20";
        timeElement.style.width = `${fittedWidth}px`;
        timeElement.style.whiteSpace = wrap ? "normal" : "nowrap";
        timeElement.style.overflowWrap = "break-word";
        timeElement.style.fontSize = `${fontSize}px`;
        timeElement.style.lineHeight = `${fontSize + 4}px`;
        timeElement.style.left = `${right - fittedWidth}px`;
        timeElement.style.top = `${actionsBox.top}px`;
        const height = timeElement.getBoundingClientRect().height;
        if (height <= actionsBox.height + 8) {
          timeElement.style.top = `${
            actionsBox.top + (actionsBox.height - height) / 2
          }px`;
          return true;
        }
      }
      return false;
    }
    function placeInDock(width: number) {
      const docks = Array.from(document.querySelectorAll(".dock"));
      for (const dock of docks) {
        if (!(dock instanceof HTMLElement) || !dock.getClientRects().length)
          continue;
        const dockBox = dock.getBoundingClientRect();
        if (dockBox.height < 24) continue;
        const left = dockBox.left + 12;
        const right = dockBox.right - 12;
        const occupied = Array.from(dock.querySelectorAll(".lane"))
          .filter((node) => node.getClientRects().length > 0)
          .map((node) => {
            const range = document.createRange();
            range.selectNodeContents(node);
            return range.getBoundingClientRect();
          })
          .map((box) => [Math.max(left, box.left), Math.min(right, box.right)])
          .filter(([start, end]) => start < end)
          .sort((a, b) => a[0] - b[0]);
        const gaps: [number, number][] = [];
        let cursor = left;
        for (const [start, end] of occupied) {
          if (start > cursor) gaps.push([cursor, start]);
          cursor = Math.max(cursor, end);
        }
        if (right > cursor) gaps.push([cursor, right]);
        for (const [start, end] of gaps) {
          const gapWidth = end - start;
          if (gapWidth < 48) continue;
          const fittedWidth = Math.min(width, gapWidth);
          const wrap = fittedWidth < width;
          for (const fontSize of [12, 10, 9]) {
            timeElement.style.position = "fixed";
            timeElement.style.zIndex = "20";
            timeElement.style.width = `${fittedWidth}px`;
            timeElement.style.whiteSpace = wrap ? "normal" : "nowrap";
            timeElement.style.overflowWrap = "normal";
            timeElement.style.fontSize = `${fontSize}px`;
            timeElement.style.lineHeight = `${fontSize + 4}px`;
            timeElement.style.left = `${end - fittedWidth}px`;
            timeElement.style.top = `${dockBox.top + 4}px`;
            const height = timeElement.getBoundingClientRect().height;
            if (height <= dockBox.height - 8) {
              timeElement.style.top = `${
                dockBox.top + (dockBox.height - height) / 2
              }px`;
              return true;
            }
          }
        }
      }
      return false;
    }
    let frame = 0;
    function position() {
      const rect = slotElement.getBoundingClientRect();
      const baseTop = rect.top;
      const baseBottom = baseTop + rect.height;
      const view = timelineElement.getBoundingClientRect();
      const row = messageElement.getBoundingClientRect();
      const rowVisible = row.top < view.bottom && row.bottom > view.top;
      if (!ownReveal || !rowVisible) {
        reset();
        setMode("hidden");
        return;
      }
      if (baseTop >= view.top && baseBottom <= view.bottom) {
        reset();
        setMode("flow");
        return;
      }
      const rowId = messageElement.dataset.timeRow;
      const liftOwner = [focused, active, hovered].find(
        (candidate) => candidate !== null && rowNeedsLift(candidate),
      );
      if (liftOwner !== undefined && liftOwner !== rowId) {
        reset();
        setMode("hidden");
        return;
      }
      if (rowVisible && (baseTop < view.top || baseBottom > view.bottom)) {
        if (
          !placeInHeader(rect.width) &&
          !placeInComposer(rect.width) &&
          !placeInDock(rect.width)
        ) {
          reset();
          setMode("hidden");
        } else {
          setMode("lifted");
        }
      } else {
        reset();
        setMode("hidden");
      }
    }
    function schedule() {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(position);
    }
    schedule();
    const observer = new ResizeObserver(schedule);
    observer.observe(timelineElement);
    observer.observe(messageElement);
    const header =
      timelineElement.parentElement?.querySelector(":scope > .header");
    if (header instanceof HTMLElement) observer.observe(header);
    const headerMutations = new MutationObserver(schedule);
    if (header instanceof HTMLElement) {
      headerMutations.observe(header, {
        characterData: true,
        childList: true,
        subtree: true,
      });
    }
    timelineElement.addEventListener("scroll", schedule, { passive: true });
    window.addEventListener("resize", schedule);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      headerMutations.disconnect();
      timelineElement.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      reset();
    };
  }, [ownReveal, active, focused, hovered, row, timestamp, label]);
  if (!enabled || timestamp == null) return null;
  if (!label) return null;
  return (
    <span className="chat-time-slot">
      <time
        ref={ref}
        className="chat-line-time"
        dateTime={new Date(timestamp * 1000).toISOString()}
        tabIndex={0}
        data-time-visible={visible ? "" : undefined}
      >
        {label}
      </time>
    </span>
  );
}
