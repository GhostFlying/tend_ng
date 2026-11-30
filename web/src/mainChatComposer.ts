import { useCallback, useLayoutEffect, useRef } from "react";
import type { RefObject } from "react";

const phone = "(max-width: 760px)";
// Keep the direction threshold and short gesture window aligned with Discussion.
const threshold = 24;
const gestureWindow = 350;
const collapsedAttribute = "data-main-composer-collapsed";
const readingInset = "--main-chat-reading-inset";

export function useMainChatComposer(
  enabled: boolean,
  timelineRef: RefObject<HTMLElement | null>,
  dockRef: RefObject<HTMLElement | null>,
  editorRef: RefObject<HTMLTextAreaElement | null>,
) {
  const reset = useRef<(clearInset?: boolean) => void>(undefined);
  const reveal = useRef<() => void>(undefined);
  const beforePosition = useCallback(
    (clearInset?: boolean) => reset.current?.(clearInset),
    [],
  );
  const focusEditor = useCallback(() => {
    reveal.current?.();
    editorRef.current?.focus({ preventScroll: true });
  }, [editorRef]);

  useLayoutEffect(() => {
    if (
      !enabled ||
      !timelineRef.current ||
      !dockRef.current ||
      !editorRef.current
    )
      return;
    const timeline = timelineRef.current;
    const dock = dockRef.current;
    const editor = editorRef.current;

    const media = window.matchMedia(phone);
    let collapsed = false;
    let composing = false;
    let travel = 0;
    let gesture = 0;
    let gestureAt = -Infinity;
    let touch: { x: number; y: number } | undefined;
    let [top, height, range] = position();

    function position() {
      return [
        Math.max(0, timeline.scrollTop),
        timeline.clientHeight,
        timeline.scrollHeight,
      ] as const;
    }

    function clearIntent(clearInset = false) {
      gestureAt = -Infinity;
      travel = 0;
      if (clearInset) timeline.style.removeProperty(readingInset);
      [top, height, range] = position();
    }

    function setCollapsed(next: boolean) {
      if (next === collapsed) return;
      const { scrollTop, clientHeight } = timeline;
      const selection = [
        editor.selectionStart,
        editor.selectionEnd,
        editor.selectionDirection,
      ] as const;
      dock.toggleAttribute(collapsedAttribute, next);
      collapsed = next;
      timeline.style.removeProperty(readingInset);
      const available = timeline.scrollHeight - timeline.clientHeight;
      // If the viewport grows near the newest row, avoid the browser
      // clamping scrollTop and jumping away from what was on screen.
      if (next && timeline.clientHeight > clientHeight && scrollTop > available)
        timeline.style.setProperty(readingInset, `${scrollTop - available}px`);
      timeline.scrollTop = scrollTop;
      editor.setSelectionRange(...selection);
      clearIntent();
    }

    function mark(direction: number) {
      if (!media.matches || !direction) return;
      if (timeline.clientHeight !== height || timeline.scrollHeight !== range)
        clearIntent();
      if (performance.now() - gestureAt > gestureWindow) travel = 0;
      gesture = Math.sign(direction);
      gestureAt = performance.now();
    }

    function onScroll() {
      const [next, newHeight, newRange] = position();
      const delta = next - top;
      top = next;
      if (newHeight !== height || newRange !== range) {
        clearIntent();
        return;
      }
      if (!media.matches || !delta) return;
      if (
        composing ||
        (!collapsed && dock.matches(":focus-within")) ||
        performance.now() - gestureAt > gestureWindow
      ) {
        travel = 0;
        return;
      }
      if (Math.sign(delta) !== gesture) {
        travel = 0;
        return;
      }
      travel = Math.max(0, travel + delta * (collapsed ? -1 : 1));
      if (travel >= threshold || (collapsed && delta < 0 && next <= 1))
        setCollapsed(!collapsed);
    }

    function wheel(event: WheelEvent) {
      if (!event.ctrlKey && Math.abs(event.deltaY) > Math.abs(event.deltaX))
        mark(event.deltaY);
    }

    function trackTouch(event: TouchEvent, moving = true) {
      const finger = event.touches.length === 1 ? event.touches[0] : undefined;
      const next = finger && { x: finger.clientX, y: finger.clientY };
      if (touch && next && moving) {
        const delta = touch.y - next.y;
        if (Math.abs(delta) > Math.abs(touch.x - next.x)) mark(delta);
      }
      touch = next;
    }

    function startTouch(event: TouchEvent) {
      clearIntent();
      trackTouch(event, false);
    }

    function moveTouch(event: TouchEvent) {
      trackTouch(event);
    }

    function key(event: KeyboardEvent) {
      if (event.key === "Tab") {
        // Let the browser reveal the next focused control without carrying
        // an earlier wheel or touch gesture into its automatic scroll.
        clearIntent();
        return;
      }
      if (
        event.target !== timeline ||
        event.altKey ||
        event.ctrlKey ||
        event.metaKey
      )
        return;
      if (["ArrowDown", "PageDown", "End"].includes(event.key)) mark(1);
      if (["ArrowUp", "PageUp", "Home"].includes(event.key)) mark(-1);
      if (event.key === " ") mark(event.shiftKey ? -1 : 1);
    }

    function onMedia() {
      if (media.matches) timeline.tabIndex = 0;
      else {
        timeline.removeAttribute("tabindex");
        setCollapsed(false);
      }
      clearIntent();
    }

    function compositionStart() {
      composing = true;
      clearIntent();
    }

    function compositionEnd() {
      composing = false;
      clearIntent();
    }

    function clear() {
      clearIntent();
    }

    reset.current = clearIntent;
    reveal.current = () => setCollapsed(false);
    timeline.addEventListener("scroll", onScroll, { passive: true });
    timeline.addEventListener("wheel", wheel, { passive: true });
    timeline.addEventListener("touchstart", startTouch, { passive: true });
    timeline.addEventListener("touchmove", moveTouch, { passive: true });
    timeline.addEventListener("keydown", key);
    timeline.addEventListener("click", clear, true);
    timeline.addEventListener("focusin", clear, true);
    dock.addEventListener("focusin", clear);
    editor.addEventListener("compositionstart", compositionStart);
    editor.addEventListener("compositionend", compositionEnd);
    media.addEventListener("change", onMedia);
    window.addEventListener("hashchange", clear);
    onMedia();

    return () => {
      reset.current = undefined;
      reveal.current = undefined;
      timeline.removeEventListener("scroll", onScroll);
      timeline.removeEventListener("wheel", wheel);
      timeline.removeEventListener("touchstart", startTouch);
      timeline.removeEventListener("touchmove", moveTouch);
      timeline.removeEventListener("keydown", key);
      timeline.removeEventListener("click", clear, true);
      timeline.removeEventListener("focusin", clear, true);
      dock.removeEventListener("focusin", clear);
      editor.removeEventListener("compositionstart", compositionStart);
      editor.removeEventListener("compositionend", compositionEnd);
      media.removeEventListener("change", onMedia);
      window.removeEventListener("hashchange", clear);
      timeline.removeAttribute("tabindex");
      timeline.style.removeProperty(readingInset);
      dock.removeAttribute(collapsedAttribute);
    };
  }, [enabled, timelineRef, dockRef, editorRef]);

  return { beforePosition, focusEditor };
}
