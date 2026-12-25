import { invoke } from "@tauri-apps/api/core";

import type { ScaleBounds } from "./types.ts";

type GripOptions = {
  scale: () => number;
  bounds: () => ScaleBounds;
  /** Window size at 100%. */
  baseSize: () => { width: number; height: number };
  onEnd: (scale: number) => void;
};

/**
 * Adds a corner grip that zooms the widget. It lives outside of the rendered
 * page, so that a refresh in the middle of a drag does not remove it.
 */
export function bindResizeGrip(options: GripOptions): void {
  const grip = document.createElement("div");
  grip.className = "resize-grip";
  grip.title = "Drag to zoom";
  grip.setAttribute("aria-hidden", "true");
  document.body.append(grip);

  let start: { x: number; y: number; scale: number } | null = null;
  let pending: number | null = null;
  let frame: number | null = null;

  const clamp = (scale: number): number => {
    const { minScale, maxScale } = options.bounds();
    const base = options.baseSize();
    // Stop where the window would no longer fit on the screen, so that its
    // corner stays under the pointer.
    const fitting = Math.min(
      maxScale,
      window.screen.availWidth / base.width,
      window.screen.availHeight / base.height,
    );
    return Math.round(Math.max(minScale, Math.min(fitting, scale)) * 100) / 100;
  };

  const preview = (): void => {
    frame = null;
    if (pending !== null) {
      // Best effort: the scale is saved when the drag ends.
      void invoke("preview_widget_scale", { scale: pending }).catch(() => undefined);
    }
  };

  const finish = (): void => {
    window.removeEventListener("pointerup", finish);
    window.removeEventListener("pointercancel", finish);
    if (frame !== null) {
      window.cancelAnimationFrame(frame);
      frame = null;
    }
    if (start !== null && pending !== null) {
      options.onEnd(pending);
      void invoke("commit_widget_scale", { scale: pending }).catch(() => undefined);
    }
    start = null;
    pending = null;
  };

  grip.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) {
      return;
    }
    event.preventDefault();
    // Screen coordinates stay stable while the window changes its size.
    start = { x: event.screenX, y: event.screenY, scale: options.scale() };
    // WebKitGTK can drop the capture while the window resizes, so the end of
    // the drag is watched on the window as well.
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", finish);
    grip.setPointerCapture(event.pointerId);
  });

  grip.addEventListener("pointermove", (event) => {
    if (start === null) {
      return;
    }
    const base = options.baseSize();
    const pull =
      ((event.screenX - start.x) / base.width + (event.screenY - start.y) / base.height) / 2;
    pending = clamp(start.scale + pull);
    frame ??= window.requestAnimationFrame(preview);
  });
}
