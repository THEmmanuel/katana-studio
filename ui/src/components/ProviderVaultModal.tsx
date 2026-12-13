import { useEffect, useState } from "react";
import Modal from "./Modal";
import {
  getProviders,
  saveProvider,
  deleteProvider,
  discoverModels,
  getRoster,
  saveRoster,
  getMcps,
  saveMcp,
  deleteMcp,
  getMcpTools,
  getMcpTemplates,
  importSkill,
} from "../bridge";
import type { McpTemplateRow } from "../bridge";
import type { ProviderRow, RosterModel, McpServerRow } from "../types";

const ROLES = ["orchestrator", "architect", "swarm", "reviewer", "image"];

export default function ProviderVaultModal({ onClose }: { onClose: () => void }) {
  const [tab, setTab] = useState<"providers" | "mcp">("providers");
  const [providers, setProviders] = useState<ProviderRow[]>([]);
  const [roster, setRoster] = useState<RosterModel[]>([]);
  const [mcps, setMcps] = useState<McpServerRow[]>([]);
  const [templates, setTemplates] = useState<McpTemplateRow[]>([]);
  const [skillSrc, setSkillSrc] = useState("");
  const [discovered, setDiscovered] = useState<Record<string, string[]>>({});
  const [selectedModel, setSelectedModel] = useState<Record<string, string>>({});
  const [selectedRole, setSelectedRole] = useState<Record<string, string>>({});

  // add-provider form
  const [np, setNp] = useState({ name: "", base_url: "", api_key: "", enabled: true });
  // add-mcp form
  const [nm, setNm] = useState({ name: "", transport: "stdio", command_or_url: "", args: "", allowed_roles: "" });
  const [mcpTools, setMcpTools] = useState<Record<number, { name: string; description: string }[]>>({});
  const [toast, setToast] = useState<{ msg: string; kind: "error" | "ok" } | null>(null);

  const showToast = (msg: string, kind: "error" | "ok") => {
    setToast({ msg, kind });
    window.setTimeout(() => setToast(null), 4000);
  };

  const refresh = () => {
    getProviders().then(setProviders);
    getRoster().then(setRoster);
    getMcps().then(setMcps);
    getMcpTemplates().then(setTemplates);
  };
  useEffect(refresh, []);

  const providerId = (name: string) => providers.find((p) => p.name === name)?.id ?? 0;

  const testConnection = async (name: string) => {
    const models = await discoverModels(name);
    setDiscovered((d) => ({ ...d, [name]: models }));
    if (models.length === 0) {
      showToast(`Could not reach "${name}" — check base URL / API key`, "error");
    } else {
      showToast(`${models.length} models discovered from ${name}`, "ok");
    }
  };

  const addToRoster = async (name: string) => {
    const slug = selectedModel[name];
    const role = selectedRole[name] || "swarm";
    if (!slug) return;
    await saveRoster({ provider_id: providerId(name), model_slug: slug, role_tag: role });
    refresh();
  };

  const addProvider = async () => {
    if (!np.name || !np.base_url) return;
    await saveProvider(np);
    setNp({ name: "", base_url: "", api_key: "", enabled: true });
    refresh();
  };

  const addMcp = async () => {
    if (!nm.name || !nm.command_or_url) return;
    await saveMcp({
      name: nm.name,
      transport: nm.transport,
      command_or_url: nm.command_or_url,
      args: nm.args ? nm.args.split(/\s+/) : [],
      allowed_roles: nm.allowed_roles ? nm.allowed_roles.split(",").map((s) => s.trim()) : [],
      enabled: true,
    });
    setNm({ name: "", transport: "stdio", command_or_url: "", args: "", allowed_roles: "" });
    refresh();
  };

  const addTemplate = async (t: McpTemplateRow) => {
    if (mcps.some((m) => m.name === t.name)) {
      showToast(`"${t.name}" is already registered — use Enable/Disable below`, "error");
      return;
    }
    await saveMcp({
      name: t.name,
      transport: "stdio",
      command_or_url: t.command,
      args: t.args.split(/\s+/).filter(Boolean),
      allowed_roles: t.roles.split(",").map((s) => s.trim()).filter(Boolean),
      enabled: true,
    });
    refresh();
    showToast(`${t.name} added (one-click) — ${t.desc}`, "ok");
  };

  const doImportSkill = async () => {
    const src = skillSrc.trim();
    if (!src) {
      showToast("Enter a local .md path or a raw GitHub URL", "error");
      return;
    }
    const res = await importSkill({ source: src });
    if (res.ok) {
      showToast(`Skill "${res.name ?? src}" imported -> ${res.path ?? ".katana/skills"}`, "ok");
      setSkillSrc("");
    } else {
      showToast("Skill import failed — needs frontmatter with name + triggers", "error");
    }
  };

  const viewTools = async (id: number) => {
    const tools = await getMcpTools(id);
    setMcpTools((t) => ({ ...t, [id]: tools }));
    if (tools.length === 0) {
      showToast("No tools discovered — MCP server may be offline or misconfigured", "error");
    } else {
      showToast(`${tools.length} MCP tools discovered`, "ok");
    }
  };

  const inputCls =
    "w-full px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface placeholder:text-on-surface-muted focus:outline-none focus:border-outline-strong";

  return (
    <Modal title="Provider & MCP Vault" icon="vault" onClose={onClose} wide>
      {/* Tabs */}
      <div className="grid grid-cols-2 p-gutter-xs rounded-DEFAULT bg-obsidian-bg border border-panel-border mb-gutter-lg">
        {(["providers", "mcp"] as const).map((t) => (
          <button
            key={t}
            onClick={() => setTab(t)}
            className={`px-gutter-sm py-1.5 rounded-sm font-label text-label-md text-center transition-colors duration-state-change ${
              tab === t ? "bg-surface-elevated text-on-surface" : "text-on-surface-variant hover:text-on-surface"
            }`}
          >
            {t === "providers" ? "LLM Providers & Roster" : "MCP Servers"}
          </button>
        ))}
      </div>

      {tab === "providers" ? (
        <div className="flex flex-col gap-gutter-lg">
          {/* Provider list */}
          <section>
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Connected Providers
            </h3>
            <ul className="flex flex-col gap-gutter-sm">
              {providers.map((p) => (
                <li key={p.id} className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
                  <div className="flex items-center justify-between gap-gutter-md mb-gutter-xs">
                    <div className="flex items-center gap-gutter-sm">
                      <span className={`w-2 h-2 rounded-full ${p.enabled ? "bg-swarm-emerald" : "bg-error"}`} />
                      <span className="font-headline text-title-sm text-on-surface">{p.name}</span>
                      <span className="font-mono text-mono-xs text-on-surface-muted truncate max-w-[240px]">{p.base_url}</span>
                    </div>
                    <div className="flex items-center gap-gutter-xs shrink-0">
                      <button
                        onClick={() => testConnection(p.name)}
                        className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant hover:text-on-surface"
                      >
                        Test
                      </button>
                      <button
                        onClick={() => saveProvider({ ...p, enabled: !p.enabled })}
                        className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant hover:text-on-surface"
                      >
                        {p.enabled ? "Disable" : "Enable"}
                      </button>
                      <button
                        onClick={async () => { await deleteProvider(p.id); refresh(); }}
                        className="material-symbols-outlined text-body-md text-on-surface-muted hover:text-error"
                      >
                        delete
                      </button>
                    </div>
                  </div>
                  {/* API key edit */}
                  <div className="flex items-center gap-gutter-sm">
                    <input
                      defaultValue={p.api_key}
                      placeholder="API key"
                      onBlur={(e) => saveProvider({ ...p, api_key: e.target.value })}
                      className={inputCls}
                      type="password"
                    />
                  </div>
                  {/* Discovered models */}
                  {discovered[p.name] && (
                    <div className="mt-gutter-sm pt-gutter-sm border-t border-panel-border">
                      <div className="flex items-center gap-gutter-sm mb-gutter-xs">
                        <select
                          value={selectedModel[p.name] || ""}
                          onChange={(e) => setSelectedModel((s) => ({ ...s, [p.name]: e.target.value }))}
                          className={`${inputCls} flex-1`}
                        >
                          <option value="">— select discovered model —</option>
                          {discovered[p.name].map((m) => (
                            <option key={m} value={m}>{m}</option>
                          ))}
                        </select>
                        <select
                          value={selectedRole[p.name] || "swarm"}
                          onChange={(e) => setSelectedRole((s) => ({ ...s, [p.name]: e.target.value }))}
                          className={`${inputCls} w-32`}
                        >
                          {ROLES.map((r) => <option key={r} value={r}>{r}</option>)}
                        </select>
                        <button
                          onClick={() => addToRoster(p.name)}
                          className="px-gutter-md py-1 rounded-sm bg-architect-cyan text-on-architect-cyan font-label text-label-sm hover:opacity-90 shrink-0"
                        >
                          + Roster
                        </button>
                      </div>
                      <p className="font-mono text-mono-xs text-on-surface-muted">
                        {discovered[p.name].length} models discovered
                      </p>
                    </div>
                  )}
                </li>
              ))}
            </ul>
          </section>

          {/* Add provider */}
          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              + Add Provider
            </h3>
            <div className="grid grid-cols-2 gap-gutter-sm">
              <input placeholder="name (e.g. groq)" value={np.name} onChange={(e) => setNp({ ...np, name: e.target.value })} className={inputCls} />
              <input placeholder="base URL" value={np.base_url} onChange={(e) => setNp({ ...np, base_url: e.target.value })} className={inputCls} />
              <input placeholder="API key" value={np.api_key} onChange={(e) => setNp({ ...np, api_key: e.target.value })} className={`${inputCls} col-span-2`} type="password" />
            </div>
            <button onClick={addProvider} className="mt-gutter-sm px-gutter-md py-1 rounded-sm bg-architect-cyan text-on-architect-cyan font-label text-label-sm hover:opacity-90">
              Save Provider
            </button>
          </section>

          {/* Roster */}
          <section>
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Active Session Roster ({roster.length})
            </h3>
            <ul className="flex flex-col gap-gutter-xs">
              {roster.map((r) => (
                <li key={r.id} className="flex items-center justify-between px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border">
                  <div className="flex items-center gap-gutter-sm min-w-0">
                    <span className={`w-1.5 h-1.5 rounded-full ${r.enabled ? "bg-swarm-emerald" : "bg-outline-strong"}`} />
                    <span className="font-mono text-mono-xs text-on-surface-elevated truncate">{r.model_slug}</span>
                    <span className="font-label text-label-sm text-architect-cyan">{r.role_tag}</span>
                  </div>
                  <div className="flex items-center gap-gutter-xs shrink-0">
                    <button onClick={async () => { await saveRoster({ id: r.id, enabled: !r.enabled }); refresh(); }} className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant">
                      {r.enabled ? "Off" : "On"}
                    </button>
                    <select value={r.role_tag} onChange={async (e) => { await saveRoster({ id: r.id, role_tag: e.target.value }); refresh(); }} className="px-gutter-xs py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-variant">
                      {ROLES.map((role) => <option key={role} value={role}>{role}</option>)}
                    </select>
                  </div>
                </li>
              ))}
            </ul>
          </section>
        </div>
      ) : (
        <div className="flex flex-col gap-gutter-lg">
          <section>
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Registered MCP Servers
            </h3>
            <ul className="flex flex-col gap-gutter-sm">
              {mcps.map((m) => (
                <li key={m.id} className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
                  <div className="flex items-center justify-between gap-gutter-md">
                    <div className="flex items-center gap-gutter-sm min-w-0">
                      <span className={`w-2 h-2 rounded-full ${m.enabled ? "bg-swarm-emerald" : "bg-error"}`} />
                      <span className="font-headline text-title-sm text-on-surface">{m.name}</span>
                      <span className="font-mono text-mono-xs text-on-surface-muted">{m.transport}</span>
                      <span className="font-mono text-mono-xs text-on-surface-variant truncate max-w-[220px]">{m.command_or_url}</span>
                    </div>
                    <div className="flex items-center gap-gutter-xs shrink-0">
                      <button onClick={() => viewTools(m.id)} className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant hover:text-on-surface">
                        Tools
                      </button>
                      <button onClick={async () => { await saveMcp({ ...m, enabled: !m.enabled }); refresh(); }} className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant">
                        {m.enabled ? "Disable" : "Enable"}
                      </button>
                      <button onClick={async () => { await deleteMcp(m.id); refresh(); }} className="material-symbols-outlined text-body-md text-on-surface-muted hover:text-error">
                        delete
                      </button>
                    </div>
                  </div>
                  {mcpTools[m.id] && (
                    <div className="mt-gutter-sm pt-gutter-sm border-t border-panel-border">
                      {mcpTools[m.id].length === 0 ? (
                        <p className="font-mono text-mono-xs text-on-surface-muted">no tools discovered (server may be offline)</p>
                      ) : (
                        mcpTools[m.id].map((t) => (
                          <div key={t.name} className="flex items-center gap-gutter-sm">
                            <span className="material-symbols-outlined text-body-sm text-orchestrator-violet">build</span>
                            <span className="font-mono text-mono-xs text-on-surface-elevated">{t.name}</span>
                            <span className="font-body text-body-sm text-on-surface-muted truncate">{t.description}</span>
                          </div>
                        ))
                      )}
                    </div>
                  )}
                </li>
              ))}
              {mcps.length === 0 && (
                <li className="font-body text-body-sm text-on-surface-muted">No MCP servers registered yet.</li>
              )}
            </ul>
          </section>

          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Recommended MCP Templates
            </h3>
            <div className="flex flex-wrap items-center gap-gutter-sm">
              {templates.map((t) => (
                <button
                  key={t.name}
                  onClick={() => addTemplate(t)}
                  title={t.desc}
                  className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border hover:border-architect-cyan font-label text-label-sm text-on-surface-variant hover:text-on-surface"
                >
                  <span className="material-symbols-outlined text-body-sm">add</span>
                  {t.name}
                </button>
              ))}
              {templates.length === 0 && (
                <span className="font-body text-body-sm text-on-surface-muted">no templates available</span>
              )}
            </div>
            <p className="font-body text-body-sm text-on-surface-muted mt-gutter-xs">
              One-click add of top community MCP servers (Serena, ast-grep, Context7, Desktop Commander,
              Playwright). Toggle Enable/Disable per registered server below.
            </p>
          </section>

          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Import Skill (.md / GitHub URL)
            </h3>
            <div className="flex items-center gap-gutter-sm">
              <input
                placeholder="local .md path or raw GitHub .md URL"
                value={skillSrc}
                onChange={(e) => setSkillSrc(e.target.value)}
                className={inputCls}
              />
              <button
                onClick={doImportSkill}
                className="px-gutter-md py-1 rounded-sm bg-architect-cyan text-on-architect-cyan font-label text-label-sm hover:opacity-90 shrink-0"
              >
                Import
              </button>
            </div>
            <p className="font-body text-body-sm text-on-surface-muted mt-gutter-xs">
              Validates frontmatter (name + triggers, roles optional) and saves into
              &lt;workspace&gt;/.katana/skills/ with a SkillsUpdated broadcast.
            </p>
          </section>

          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              + Add MCP Server
            </h3>
            <div className="grid grid-cols-2 gap-gutter-sm">
              <input placeholder="name" value={nm.name} onChange={(e) => setNm({ ...nm, name: e.target.value })} className={inputCls} />
              <select value={nm.transport} onChange={(e) => setNm({ ...nm, transport: e.target.value })} className={inputCls}>
                <option value="stdio">stdio</option>
                <option value="sse">sse</option>
              </select>
              <input placeholder={nm.transport === "stdio" ? "command (e.g. npx)" : "SSE URL"} value={nm.command_or_url} onChange={(e) => setNm({ ...nm, command_or_url: e.target.value })} className={`${inputCls} col-span-2`} />
              <input placeholder="args (space-separated)" value={nm.args} onChange={(e) => setNm({ ...nm, args: e.target.value })} className={inputCls} />
              <input placeholder="allowed roles (comma-sep)" value={nm.allowed_roles} onChange={(e) => setNm({ ...nm, allowed_roles: e.target.value })} className={inputCls} />
            </div>
            <button onClick={addMcp} className="mt-gutter-sm px-gutter-md py-1 rounded-sm bg-architect-cyan text-on-architect-cyan font-label text-label-sm hover:opacity-90">
              Save MCP Server
            </button>
          </section>
        </div>
      )}

      {toast && (
        <div
          className={`fixed bottom-gutter-xl right-gutter-xl z-[60] inline-flex items-center gap-gutter-sm px-gutter-md py-gutter-sm rounded-sm border font-body text-body-sm node-shadow ${
            toast.kind === "error"
              ? "bg-crimson-container border-error text-on-crimson-container"
              : "bg-emerald-container border-swarm-emerald text-on-emerald-container"
          }`}
        >
          <span className="material-symbols-outlined text-body-sm">
            {toast.kind === "error" ? "error" : "check_circle"}
          </span>
          {toast.msg}
        </div>
      )}
    </Modal>
  );
}
