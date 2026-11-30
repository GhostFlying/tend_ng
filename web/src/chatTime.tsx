import {
  createContext,
  useContext,
  useEffect,
  useState,
  type ReactNode,
} from "react";

const weekdays = ["日", "一", "二", "三", "四", "五", "六"];

type ChatTimeState = {
  enabled: boolean;
  active: string | null;
  focused: string | null;
  now: number;
};

const ChatTimeContext = createContext<ChatTimeState>({
  enabled: false,
  active: null,
  focused: null,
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

  useEffect(() => {
    if (!enabled) {
      setActive(null);
      setFocused(null);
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
    document.addEventListener("pointerdown", down, true);
    document.addEventListener("pointermove", move, true);
    document.addEventListener("pointerup", up, true);
    document.addEventListener("pointercancel", cancel, true);
    document.addEventListener("keydown", keydown, true);
    document.addEventListener("focusin", focusin, true);
    document.addEventListener("focusout", focusout, true);
    return () => {
      document.removeEventListener("pointerdown", down, true);
      document.removeEventListener("pointermove", move, true);
      document.removeEventListener("pointerup", up, true);
      document.removeEventListener("pointercancel", cancel, true);
      document.removeEventListener("keydown", keydown, true);
      document.removeEventListener("focusin", focusin, true);
      document.removeEventListener("focusout", focusout, true);
    };
  }, [enabled]);

  return (
    <ChatTimeContext value={{ enabled, active, focused, now: Date.now() }}>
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
  const { enabled, active, focused, now } = useContext(ChatTimeContext);
  if (!enabled || timestamp == null) return null;
  const label = businessTimeLabel(timestamp, now);
  if (!label) return null;
  return (
    <time
      className="chat-line-time"
      dateTime={new Date(timestamp * 1000).toISOString()}
      tabIndex={0}
      data-time-visible={
        row !== undefined && (active === row || focused === row)
          ? ""
          : undefined
      }
    >
      {label}
    </time>
  );
}
