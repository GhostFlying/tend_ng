import { useCallback, useLayoutEffect, useRef } from "react";
import type { RefObject } from "react";

const phone = "(max-width: 760px)";
// Keep the latest-row threshold and short gesture window aligned with Discussion.
const latestZone = 24;
const bottomZone = 2;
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
    let leftLatest = false;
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
      leftLatest = next && range - height - top > bottomZone;
    }

    function mark() {
      if (!media.matches) return;
      if (timeline.clientHeight !== height || timeline.scrollHeight !== range)
        clearIntent();
      gestureAt = performance.now();
    }

    function onScroll() {
      const [next, newHeight, newRange] = position();
      top = next;
      if (newHeight !== height || newRange !== range) {
        clearIntent();
        return;
      }
      if (!media.matches || performance.now() - gestureAt > gestureWindow)
        return;
      if (composing) return;
      const latest = newRange - newHeight - next <= latestZone;
      if (collapsed) {
        if (!latest) {
          leftLatest = true;
          return;
        }
        if (leftLatest && newRange - newHeight - next <= bottomZone)
          setCollapsed(false);
        return;
      }
      if (!latest && !dock.matches(":focus-within")) setCollapsed(true);
    }

    function wheel(event: WheelEvent) {
      if (!event.ctrlKey && Math.abs(event.deltaY) > Math.abs(event.deltaX))
        mark();
    }

    function trackTouch(event: TouchEvent, moving = true) {
      const finger = event.touches.length === 1 ? event.touches[0] : undefined;
      const next = finger && { x: finger.clientX, y: finger.clientY };
      if (touch && next && moving) {
        const delta = touch.y - next.y;
        if (Math.abs(delta) > Math.abs(touch.x - next.x)) mark();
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
      if (
        ["ArrowDown", "PageDown", "End", "ArrowUp", "PageUp", "Home"].includes(
          event.key,
        ) ||
        event.key === " "
      )
        mark();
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
