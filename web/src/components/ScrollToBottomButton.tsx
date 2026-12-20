import { useEffect, useState, type RefObject } from "react";
import { shouldShowScrollToBottom } from "../lib/chatStream";

export function ScrollToBottomButton({
  targetRef,
  watchKey = "",
  threshold = 120,
}: {
  targetRef: RefObject<HTMLElement | null>;
  watchKey?: string;
  threshold?: number;
}) {
  const [visible, setVisible] = useState(false);

  useEffect(() => {
    const el = targetRef.current;
    if (!el) return;

    const sync = () => {
      setVisible(
        shouldShowScrollToBottom(el.scrollHeight, el.scrollTop, el.clientHeight, threshold)
      );
    };
    sync();
    el.addEventListener("scroll", sync, { passive: true });
    window.addEventListener("resize", sync, { passive: true });
    return () => {
      el.removeEventListener("scroll", sync);
      window.removeEventListener("resize", sync);
    };
  }, [targetRef, watchKey, threshold]);

  if (!visible) return null;

  return (
    <button
      type="button"
      className="btn-scroll-bottom"
      aria-label="Scroll to latest message"
      title="Scroll to latest message"
      onClick={() => {
        const el = targetRef.current;
        if (!el) return;
        el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
      }}
    >
      ↓
    </button>
  );
}
