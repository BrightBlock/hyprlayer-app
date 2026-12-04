import { useRef, useState } from "react";

import { BrandMark, harnessBrand } from "@/components/BrandMark";
import { Icon } from "@/components/Icon";
import { MenuPanel, OptionMenuList } from "@/components/OptionMenuList";
import { ErrorNote, MenuSeparator, Popover, Spinner, cx } from "@/components/ui";
import type { Harness } from "@/lib/bindings";
import { HARNESS_SHORT_LABEL } from "@/lib/domain/harnessing";
import { LEAD_HARNESSES, LEAD_HARNESS_SWITCH_NOTE } from "@/lib/domain/leadHarness";
import { useSetLeadHarness } from "@/lib/queries";

const TRIGGER_STYLE: Record<"composer" | "bar", string> = {
  composer:
    "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-control px-2 text-ui font-medium text-ink-2 enabled:hover:bg-panel-2 enabled:hover:text-ink disabled:cursor-not-allowed disabled:opacity-50",
  bar:
    "inline-flex h-6 min-w-0 shrink items-center gap-1.5 rounded-control px-1.5 text-meta font-medium text-ink enabled:hover:bg-panel-2 disabled:cursor-not-allowed disabled:opacity-50",
};

export function LeadHarnessSwitch({
  projectPath,
  harness,
  variant,
  onError,
  onSelectStart,
}: {
  projectPath: string;
  harness: Harness;
  variant: "composer" | "bar";
  onError?: (error: unknown) => void;
  onSelectStart?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [inlineError, setInlineError] = useState<unknown>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const set = useSetLeadHarness();
  const label = HARNESS_SHORT_LABEL[harness];

  const items = LEAD_HARNESSES.map((option) => ({
    key: option.value,
    label: option.label,
    icon: <BrandMark brand={harnessBrand(option.value)} size="sm" />,
  }));

  const pick = (key: string) => {
    const chosen = LEAD_HARNESSES.find((o) => o.value === key)?.value;
    if (!chosen || chosen === harness) {
      setOpen(false);
      return;
    }
    setInlineError(null);
    onSelectStart?.();
    if (onError) setOpen(false);
    set.mutate(
      { projectPath, harness: chosen },
      {
        onSuccess: () => setOpen(false),
        onError: (e) => {
          if (onError) {
            onError(e);
          } else {
            setInlineError(e);
            setOpen(true);
          }
        },
      },
    );
  };

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        disabled={set.isPending}
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`Lead engine: ${label}`}
        title={`Lead engine: ${label}. ${LEAD_HARNESS_SWITCH_NOTE}`}
        className={cx(TRIGGER_STYLE[variant])}
      >
        {set.isPending ? (
          <Spinner size="xs" />
        ) : (
          <BrandMark brand={harnessBrand(harness)} size="xs" className="text-ink-dim" />
        )}
        <span className="truncate">{label}</span>
        <Icon name="chevronDown" size="xs" className="text-ink-4" />
      </button>
      <Popover
        open={open}
        onClose={() => setOpen(false)}
        anchorRef={triggerRef}
        side="top"
        align={variant === "composer" ? "start" : "end"}
        className="w-64"
      >
        <MenuPanel aria-label="Lead engine">
          <OptionMenuList items={items} activeKey={harness} onSelect={pick} />
          <MenuSeparator />
          <p className="px-2.5 py-1.5 text-ui text-ink-dim">{LEAD_HARNESS_SWITCH_NOTE}</p>
          {inlineError != null && (
            <div className="px-1.5 pb-1.5">
              <ErrorNote error={inlineError} onDismiss={() => setInlineError(null)} />
            </div>
          )}
        </MenuPanel>
      </Popover>
    </>
  );
}
