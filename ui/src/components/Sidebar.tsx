import type { Accent, NodeKind } from "../types";

interface DraggableCard {
  kind: NodeKind;
  label: string;
  accent?: Accent;
  icon?: string;
}

const ROLES: DraggableCard[] = [
  { kind: "orchestrator", label: "Orchestrator", accent: "violet" },
  { kind: "architect", label: "Architect", accent: "cyan" },
  { kind: "swarm", label: "Dev Swarm Worker", accent: "emerald" },
  { kind: "reviewer", label: "Reviewer", accent: "amber" },
  { kind: "image", label: "Image Studio", accent: "magenta" },
];

const TOOLS: DraggableCard[] = [
  { kind: "exa", label: "Exa Web Search", icon: "travel_explore" },
  { kind: "tool", label: "Skills Injector (.md)", icon: "description" },
  { kind: "tool", label: "Strata Context Compressor", icon: "compress" },
  { kind: "tool", label: "Human Approval Gate", icon: "verified_user" },
  { kind: "tool", label: "Project Output Folder", icon: "folder_open" },
  { kind: "tool", label: "DesktopOperator", accent: "cyan", icon: "touch_app" },
];

const PROVIDERS = [
  { name: "Strata Local", meta: "(localhost:8080)", tag: "", ok: true },
  { name: "OpenRouter", meta: "", tag: "API", ok: true },
  { name: "Venice AI", meta: "", tag: "API", ok: true },
  { name: "Exa Search", meta: "", tag: "MCP", ok: true },
];

const roleHover: Record<string, string> = {
  violet: "hover:border-orchestrator-violet",
  cyan: "hover:border-architect-cyan",
  emerald: "hover:border-swarm-emerald",
  amber: "hover:border-reviewer-amber",
  magenta: "hover:border-studio-magenta",
};

const toolIconColor: Record<string, string> = {
  travel_explore: "text-architect-cyan",
  description: "text-orchestrator-violet",
  compress: "text-swarm-emerald",
  verified_user: "text-reviewer-amber",
  folder_open: "text-on-surface-variant",
  touch_app: "text-reviewer-amber",
};

function DragCard({ card, elevated }: { card: DraggableCard; elevated?: boolean }) {
  return (
    <div
      role="button"
      tabIndex={0}
      draggable
      onDragStart={(e) => {
        e.dataTransfer.setData("application/katana-node", JSON.stringify(card));
        e.dataTransfer.effectAllowed = "move";
      }}
      className={`flex items-center justify-between px-gutter-sm py-gutter-xs rounded-sm border border-panel-border ${
        elevated ? "bg-surface-elevated" : "bg-obsidian-bg"
      } ${card.accent ? roleHover[card.accent] : "hover:border-outline-strong"} transition-colors duration-state-change cursor-grab active:cursor-grabbing`}
    >
      <div className="flex items-center gap-gutter-sm min-w-0">
        {card.icon && (
          <span className={`material-symbols-outlined text-body-md shrink-0 ${toolIconColor[card.icon] ?? "text-on-surface-variant"}`}>
            {card.icon}
          </span>
        )}
        {card.accent ? (
          <span className={`w-2 h-2 rounded-full shrink-0 ${roleDot(card.accent)}`} />
        ) : (
          !card.icon && <span className="w-2 h-2 rounded-full shrink-0 bg-outline-strong" />
        )}
        <span className="font-body text-body-sm text-on-surface truncate">{card.label}</span>
      </div>
      <span className="material-symbols-outlined text-body-md text-on-surface-muted">drag_indicator</span>
    </div>
  );
}

function roleDot(accent: Accent) {
  switch (accent) {
    case "violet":
      return "bg-orchestrator-violet";
    case "cyan":
      return "bg-architect-cyan";
    case "emerald":
      return "bg-swarm-emerald";
    case "amber":
      return "bg-reviewer-amber";
    case "magenta":
      return "bg-studio-magenta";
    default:
      return "bg-outline-strong";
  }
}

export default function Sidebar({ engine, onOpenVault }: { engine: string; onOpenVault: () => void }) {
  return (
    <aside className="w-sidebar-left shrink-0 bg-matte-slate border-r border-panel-border flex flex-col justify-between p-gutter-md gap-gutter-lg overflow-y-auto">
      <div className="flex flex-col gap-gutter-lg">
        <section>
          <div className="flex items-center justify-between mb-gutter-sm">
            <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Providers</h2>
            <button
              type="button"
              onClick={onOpenVault}
              className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border hover:border-outline-strong text-on-surface-variant hover:text-on-surface font-label text-label-sm transition-colors duration-state-change"
            >
              <span className="material-symbols-outlined text-body-sm">add</span>
              <span>Add</span>
            </button>
          </div>
          <ul className="flex flex-col gap-gutter-xs">
            {PROVIDERS.map((p) => (
              <li
                key={p.name}
                className="flex items-center justify-between px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border"
              >
                <div className="flex items-center gap-gutter-sm min-w-0">
                  <span className={`w-2 h-2 rounded-full shrink-0 ${p.ok ? "bg-swarm-emerald" : "bg-error"}`} />
                  <span className="font-body text-body-sm text-on-surface-elevated truncate">
                    {p.name}{" "}
                    {p.meta && <span className="font-mono text-mono-xs text-on-surface-muted">{p.meta}</span>}
                  </span>
                </div>
                {p.tag && <span className="font-mono text-mono-xs text-on-surface-muted">{p.tag}</span>}
              </li>
            ))}
          </ul>
        </section>

        <section>
          <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
            Agent Roles
          </h2>
          <div className="flex flex-col gap-gutter-xs">
            {ROLES.map((r) => (
              <DragCard key={r.label} card={r} elevated />
            ))}
          </div>
        </section>

        <section>
          <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
            Tools &amp; Gates
          </h2>
          <div className="flex flex-col gap-gutter-xs">
            {TOOLS.map((t) => (
              <DragCard key={t.label} card={t} />
            ))}
          </div>
        </section>
      </div>

      <div className="pt-gutter-sm border-t border-panel-border flex items-center justify-between text-on-surface-muted">
        <span className="font-mono text-mono-xs">{engine}</span>
        <span className="font-mono text-mono-xs">100%</span>
      </div>
    </aside>
  );
}
