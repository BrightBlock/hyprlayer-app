import type { ReactNode } from "react";

import { SETTINGS_CARD_DESCRIPTION } from "@/components/SettingsCard";
import { cx } from "@/components/ui";

export function SettingsPageHeading({
  title,
  description,
  actions,
}: {
  title: ReactNode;
  description?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <header className="flex items-start justify-between gap-4">
      <div className="min-w-0">
        <h1 className="text-h3 text-ink">{title}</h1>
        {description != null && <p className={cx("mt-1", SETTINGS_CARD_DESCRIPTION)}>{description}</p>}
      </div>
      {actions != null && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
    </header>
  );
}
