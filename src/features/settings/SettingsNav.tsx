import { Link } from "@tanstack/react-router";

import { Icon, type IconName } from "@/components/Icon";
import { cx, RowSpine } from "@/components/ui";

import type { SettingsSection } from "./sections";

type NavEntry =
  | { id: SettingsSection; label: string; icon: IconName }
  | { href: "/workshop"; label: string; icon: IconName };

type NavGroup = { id: string; label: string; entries: NavEntry[] };

export const SETTINGS_NAV_GROUPS: NavGroup[] = [
  {
    id: "app",
    label: "App",
    entries: [
      { id: "general", label: "General", icon: "sliders" },
      { id: "appearance", label: "Appearance", icon: "appearance" },
      { id: "keyboard", label: "Keyboard", icon: "keyboard" },
      { id: "notifications", label: "Notifications", icon: "notifications" },
    ],
  },
  {
    id: "agents",
    label: "Agents",
    entries: [
      { id: "harnesses", label: "Harnesses", icon: "agents" },
      { id: "lead", label: "Lead Engineer", icon: "lead" },
      { id: "agentControl", label: "Agent access", icon: "permissions" },
      { id: "goals", label: "Goals", icon: "goal" },
      { id: "cliAgents", label: "CLI agents", icon: "terminal" },
      { href: "/workshop", label: "Workshop", icon: "workshop" },
    ],
  },
  {
    id: "projects",
    label: "Projects",
    entries: [
      { id: "git", label: "Git", icon: "branch" },
      { id: "storage", label: "Storage", icon: "folder" },
    ],
  },
  {
    id: "connection",
    label: "Connection",
    entries: [
      { id: "servers", label: "Servers", icon: "server" },
      { id: "binaries", label: "Tools", icon: "tool" },
      { id: "about", label: "About", icon: "info" },
    ],
  },
];

const ROW =
  "relative flex h-[34px] w-full items-center gap-2.5 overflow-hidden rounded-control pl-4 pr-3 text-left text-body " +
  "focus:outline-none";
const IDLE = "text-ink-2 hover:bg-edge/50 hover:text-ink focus-visible:bg-edge/50 focus-visible:text-ink";
const GROUP_HEADING = "px-2.5 pb-1.5 text-label font-bold uppercase text-ink";

export function SettingsNav({
  section,
  onSection,
  serverCount,
}: {
  section: SettingsSection;
  onSection: (section: SettingsSection) => void;
  serverCount: number;
}) {
  return (
    <nav
      aria-label="Settings sections"
      className="w-[246px] shrink-0 overflow-y-auto border-r border-edge bg-panel p-2"
    >
      {SETTINGS_NAV_GROUPS.map((group, index) => {
        const headingId = `settings-nav-group-${group.id}`;
        return (
          <div key={group.id} className={cx(index > 0 && "mt-2.5 border-t border-edge")}>
            <h2
              id={headingId}
              data-testid={`settings-nav-group:${group.id}`}
              className={cx(GROUP_HEADING, index > 0 ? "pt-4" : "pt-3.5")}
            >
              {group.label}
            </h2>
            <ul aria-labelledby={headingId} className="space-y-0.5">
              {group.entries.map((item) => (
                <NavItem
                  key={"href" in item ? item.href : item.id}
                  item={item}
                  section={section}
                  onSection={onSection}
                  serverCount={serverCount}
                />
              ))}
            </ul>
          </div>
        );
      })}
    </nav>
  );
}

function NavItem({
  item,
  section,
  onSection,
  serverCount,
}: {
  item: NavEntry;
  section: SettingsSection;
  onSection: (section: SettingsSection) => void;
  serverCount: number;
}) {
  if ("href" in item) {
    return (
      <li>
        <Link to={item.href} className={cx(ROW, IDLE)}>
          <Icon name={item.icon} />
          <span className="flex-1 truncate">{item.label}</span>
          <Icon name="external" size="xs" className="text-ink-4" />
        </Link>
      </li>
    );
  }
  const selected = section === item.id;
  return (
    <li>
      <button
        type="button"
        onClick={() => onSection(item.id)}
        aria-current={selected ? "page" : undefined}
        className={cx(ROW, selected ? "bg-accent-soft font-semibold text-ink" : IDLE)}
      >
        {selected && <RowSpine />}
        <Icon name={item.icon} />
        <span className="flex-1 truncate">{item.label}</span>
        {item.id === "servers" && <span className="text-meta text-ink-dim">{serverCount}</span>}
      </button>
    </li>
  );
}
