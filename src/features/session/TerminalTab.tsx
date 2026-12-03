import { useEffect, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { TakeSizeButton } from "@/components/TakeSizeButton";
import { DropOverlay } from "@/components/ui";
import { monoFontStack } from "@/lib/appearance";
import { commands } from "@/lib/bindings";
import { onServerReconnected } from "@/lib/events";
import { errorMessage, unwrap } from "@/lib/ipc";
import { log } from "@/lib/log";
import { TerminalFeed } from "@/lib/terminal/terminalFeed";
import { claimIfFocused, claimOnPress, writeTerminal } from "@/lib/terminal/terminalInput";
import {
  attachTerminalClipboard,
  useTerminalThemeSync,
  useTerminalZoom,
} from "@/lib/terminal/terminalChrome";
import { useTerminalDrop } from "@/lib/terminal/terminalDrop";
import { createTerminalEngine, type TerminalEngine } from "@/lib/terminal/terminalEngine";
import { xtermThemeFromCss } from "@/lib/terminal/terminalTheme";
import { noteActivity } from "@/features/hosts/serverAutoUpdate";

export function TerminalTab({
  workstreamId,
  shellId,
  terminalId,
  autoFocus,
  onTerminalId,
}: {
  workstreamId: string;
  shellId: number;
  terminalId?: string;
  autoFocus?: boolean;
  onTerminalId: (id: string) => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const engineRef = useRef<TerminalEngine | null>(null);
  const idRef = useRef<string | undefined>(terminalId);
  const [sizeOwner, setSizeOwner] = useState<boolean | null>(null);

  const fontSize = useTerminalZoom(engineRef, idRef);
  useTerminalThemeSync(engineRef);
  const dropRef = useRef<HTMLDivElement>(null);
  const dragOver = useTerminalDrop(dropRef, engineRef, workstreamId);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    const engine = createTerminalEngine({
      fontSize,
      fontFamily: monoFontStack(),
      theme: xtermThemeFromCss(),
    });
    engine.mount(host);
    attachTerminalClipboard(engine);
    engineRef.current = engine;
    let lastGrid = engine.fit();

    if (autoFocus) engine.focus();

    // A reconnect resumes only a stream this mount opened, and not once its process ended.
    let streaming = false;
    let ended = false;
    const exited = () => {
      ended = true;
      engine.write("\r\n\x1b[2m[process exited]\x1b[0m\r\n");
    };
    // Tauri Channels are single-use, including failed attach attempts.
    const feed = new TerminalFeed(engine, exited, noteActivity, setSizeOwner);

    let disposed = false;
    let startFailed = false;
    let id = terminalId;
    idRef.current = id;
    const start = async () => {
      if (id) {
        engine.bind(id);
        const ok = await unwrap(commands.terminalAttach(id, null, feed.channel()));
        if (!ok) {
          id = undefined;
          idRef.current = undefined;
        }
      }
      if (!id && !disposed) {
        await new Promise<void>((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
        );
        if (disposed) return;
        lastGrid = engine.fit();
        const opened = await unwrap(
          commands.terminalOpen(workstreamId, lastGrid.cols, lastGrid.rows, feed.channel()),
        );
        if (disposed) {
          void commands.terminalClose(opened);
          return;
        }
        id = opened;
        idRef.current = id;
        onTerminalId(id);
        engine.bind(id);
      }
      if (id && !disposed) {
        streaming = true;
        lastGrid = engine.fit();
        void commands.terminalResize(id, lastGrid.cols, lastGrid.rows);
        claimIfFocused(id);
      }
    };
    const startOrReport = () =>
      start().catch((e) => {
        startFailed = true;
        // Otherwise the pane stays blank with no reason anywhere.
        log.error("terminal", "opening the terminal failed", e);
        if (!disposed) engine.write(`\r\n\x1b[31m${errorMessage(e)}\x1b[0m\r\n`);
      });
    void startOrReport();

    const offPress = claimOnPress(host, () => id);
    const unsubInput = engine.onInput((data) => {
      if (id) writeTerminal(id, data);
    });

    // The stream died with the old connection; the new one picks up after the last byte shown.
    const offReconnect = onServerReconnected(() => {
      if (!disposed && startFailed) {
        startFailed = false;
        void startOrReport();
        return;
      }
      if (disposed || !streaming || ended || !id) return;
      const { from, channel } = feed.resume();
      void unwrap(commands.terminalAttach(id, from, channel))
        .then((ok) => {
          if (disposed || ended || !id) return;
          if (!ok) return exited();
          // A new connection is a new viewer with no fit. No claim: a reconnect isn't the user acting.
          void commands.terminalResize(id, lastGrid.cols, lastGrid.rows);
        })
        .catch((e) => log.warn("terminal", "reattaching after a reconnect failed", e));
    });

    let raf = 0;
    const doFit = () => {
      raf = 0;
      if (disposed || host.clientWidth === 0 || host.clientHeight === 0) return;
      const next = engine.fit();
      if (next.cols === lastGrid.cols && next.rows === lastGrid.rows) return;
      lastGrid = next;
      if (id) void commands.terminalResize(id, next.cols, next.rows);
    };
    const scheduleFit = () => {
      if (!raf) raf = requestAnimationFrame(doFit);
    };
    const ro = new ResizeObserver(scheduleFit);
    ro.observe(host);

    let unlistenFocus: (() => void) | undefined;
    let focusCancelled = false;
    void getCurrentWindow()
      .onFocusChanged(({ payload: focused }) => {
        if (!focused || disposed) return;
        scheduleFit();
        engine.refresh();
        if (id) void commands.terminalFocus(id);
      })
      .then((fn) => {
        if (focusCancelled) fn();
        else unlistenFocus = fn;
      });

    return () => {
      disposed = true;
      focusCancelled = true;
      unlistenFocus?.();
      if (raf) cancelAnimationFrame(raf);
      offPress();
      unsubInput();
      offReconnect();
      ro.disconnect();
      engine.dispose();
      engineRef.current = null;
      feed.release();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workstreamId, shellId]);

  return (
    <div ref={dropRef} className="relative min-h-0 min-w-0 flex-1 bg-surface">
      <div ref={hostRef} className="absolute inset-2 overflow-hidden" />
      {sizeOwner === false && <TakeSizeButton terminalId={() => idRef.current} />}
      {dragOver && <DropOverlay icon="doc" label="Drop to paste path" />}
    </div>
  );
}
